//! 内嵌 ACP (Agent Client Protocol) 运行时：行分隔 JSON-RPC 2.0 over stdio、进程组回收、权限审批、会话复用与按能力恢复。

use crate::{agents, core, permissions};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_TURN_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const STDERR_TAIL_BYTES: usize = 4000;
const STARTUP_TIMEOUT_S: f64 = 60.0;

#[derive(Debug, Clone)]
pub struct AcpError {
    pub message: String,
    pub code: &'static str,
}

impl AcpError {
    pub fn new(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
}

impl std::fmt::Display for AcpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

pub fn start_process(
    argv: &[String],
    cwd: Option<&str>,
    env_map: Option<&HashMap<String, String>>,
) -> Result<Child, AcpError> {
    if argv.is_empty() || argv[0].trim().is_empty() {
        return Err(AcpError::new("ACP command is empty", "bad_agent"));
    }
    let mut cmd = Command::new(&argv[0]);
    if argv.len() > 1 {
        cmd.args(&argv[1..]);
    }
    if let Some(dir) = cwd.filter(|s| !s.is_empty()) {
        cmd.current_dir(dir);
    }
    if let Some(envs) = env_map {
        cmd.env_clear();
        cmd.envs(envs);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()
        .map_err(|e| AcpError::new(format!("failed to start ACP provider: {e}"), "spawn_failed"))
}

fn signal_group(pgid: i32, sig: i32) -> bool {
    unsafe { libc::killpg(pgid, sig) == 0 }
}

fn wait_for_group(child: &mut Child, pgid: i32, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    loop {
        let _ = child.try_wait();
        if !signal_group(pgid, 0) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        thread::sleep((deadline - now).min(Duration::from_millis(30)));
    }
}

pub fn stop_process(child: &mut Child, stdin_slot: &Mutex<Option<ChildStdin>>, grace_s: f64) {
    if let Ok(mut guard) = stdin_slot.lock() {
        let _ = guard.take(); // 关闭 stdin
    }
    let pgid = child.id() as i32;
    let grace = Duration::from_secs_f64(grace_s.max(0.05));
    if !wait_for_group(child, pgid, grace) {
        signal_group(pgid, libc::SIGTERM);
        if !wait_for_group(child, pgid, grace) {
            signal_group(pgid, libc::SIGKILL);
            let _ = wait_for_group(child, pgid, Duration::from_millis(300));
        }
    }
    let _ = child.try_wait();
}

type RpcSender = mpsc::Sender<Result<Value, AcpError>>;
type MessageHandler = Arc<dyn Fn(&str, &Map<String, Value>, Option<&Value>) + Send + Sync>;
pub type UpdateSink = Arc<dyn Fn(&Map<String, Value>) + Send + Sync>;
const MAX_ATTACHMENTS: usize = 50;

struct PendingEntry {
    method: String,
    tx: RpcSender,
}

pub struct JsonRpcTransport {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pending: Arc<Mutex<HashMap<i64, PendingEntry>>>,
    next_id: AtomicI64,
    closed: Arc<AtomicBool>,
    stderr_buf: Arc<Mutex<Vec<u8>>>,
}

impl JsonRpcTransport {
    pub fn new(child: &mut Child, on_message: MessageHandler) -> Self {
        let stdin = Arc::new(Mutex::new(child.stdin.take()));
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let pending: Arc<Mutex<HashMap<i64, PendingEntry>>> = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));

        let transport_stdin = stdin.clone();
        let transport_closed = closed.clone();
        let pending_reader = pending.clone();

        thread::Builder::new()
            .name("okron-acp-rpc".to_string())
            .spawn(move || {
                let Some(out) = stdout else {
                    Self::fail_all(
                        &pending_reader,
                        AcpError::new("ACP stdout is unavailable", "process_exit"),
                    );
                    return;
                };
                let mut reader = BufReader::new(out);
                let mut line_buf = Vec::with_capacity(4096);
                loop {
                    line_buf.clear();
                    let read_res = (&mut reader)
                        .take((MAX_LINE_BYTES + 1) as u64)
                        .read_until(b'\n', &mut line_buf);
                    let n = match read_res {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    if n > MAX_LINE_BYTES && !line_buf.ends_with(b"\n") {
                        Self::fail_all(
                            &pending_reader,
                            AcpError::new("ACP message exceeds 1 MiB", "line_too_large"),
                        );
                        break;
                    }
                    let line = String::from_utf8_lossy(&line_buf);
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };

                    // 带 method 的消息优先按反向请求/通知分发，避免与客户端 pending id 撞车。
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        let empty = Map::new();
                        let params = msg
                            .get("params")
                            .and_then(Value::as_object)
                            .unwrap_or(&empty);
                        let req_id = msg.get("id").filter(|v| v.is_i64() || v.is_string());
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            on_message(method, params, req_id);
                        }));
                        if result.is_err() {
                            if let Some(id_val) = req_id {
                                let _ = Self::write_raw(
                                    &transport_stdin,
                                    &transport_closed,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": id_val,
                                        "error": {"code": -32603, "message": "client handler failed"}
                                    }),
                                );
                            }
                        }
                        continue;
                    }

                    let Some(id_num) = msg.get("id").and_then(Value::as_i64) else {
                        continue;
                    };
                    let entry = pending_reader
                        .lock()
                        .ok()
                        .and_then(|mut map| map.remove(&id_num));
                    let Some(pending_item) = entry else {
                        continue;
                    };
                    if let Some(err_obj) = msg.get("error").and_then(Value::as_object) {
                        let code = err_obj.get("code").cloned().unwrap_or(Value::Null);
                        let text = err_obj
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("ACP error");
                        let _ = pending_item.tx.send(Err(AcpError::new(
                            format!("ACP {} failed: {text} (code={code})", pending_item.method),
                            "protocol_error",
                        )));
                    } else if let Some(res) = msg.get("result") {
                        let _ = pending_item.tx.send(Ok(res.clone()));
                    } else {
                        let _ = pending_item.tx.send(Err(AcpError::new(
                            format!(
                                "ACP {} returned neither result nor error",
                                pending_item.method
                            ),
                            "protocol_error",
                        )));
                    }
                }
                Self::fail_all(
                    &pending_reader,
                    AcpError::new("ACP process exited", "process_exit"),
                );
            })
            .ok();

        let err_store = stderr_buf.clone();
        thread::Builder::new()
            .name("okron-acp-stderr".to_string())
            .spawn(move || {
                let Some(mut err_pipe) = stderr else { return };
                let mut chunk = [0u8; 4096];
                while let Ok(n) = err_pipe.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut guard) = err_store.lock() {
                        guard.extend_from_slice(&chunk[..n]);
                        if guard.len() > STDERR_TAIL_BYTES {
                            let drop_n = guard.len() - STDERR_TAIL_BYTES;
                            guard.drain(..drop_n);
                        }
                    }
                }
            })
            .ok();

        Self {
            stdin,
            pending,
            next_id: AtomicI64::new(1),
            closed,
            stderr_buf,
        }
    }

    fn fail_all(pending: &Arc<Mutex<HashMap<i64, PendingEntry>>>, err: AcpError) {
        if let Ok(mut map) = pending.lock() {
            for (_, item) in map.drain() {
                let _ = item.tx.send(Err(err.clone()));
            }
        }
    }

    fn write_raw(
        stdin: &Arc<Mutex<Option<ChildStdin>>>,
        closed: &Arc<AtomicBool>,
        msg: &Value,
    ) -> Result<(), AcpError> {
        if closed.load(Ordering::SeqCst) {
            return Err(AcpError::new("transport closed", "closed"));
        }
        let mut line = serde_json::to_vec(msg)
            .map_err(|e| AcpError::new(format!("serialize failed: {e}"), "write_failed"))?;
        line.push(b'\n');
        let mut guard = stdin
            .lock()
            .map_err(|_| AcpError::new("ACP stdin lock poisoned", "write_failed"))?;
        if closed.load(Ordering::SeqCst) {
            return Err(AcpError::new("transport closed", "closed"));
        }
        let Some(ref mut pipe) = *guard else {
            return Err(AcpError::new("ACP stdin is closed", "write_failed"));
        };
        pipe.write_all(&line)
            .and_then(|_| pipe.flush())
            .map_err(|e| AcpError::new(format!("ACP process stdin is closed: {e}"), "write_failed"))
    }

    pub fn request_async(
        &self,
        method: &str,
        params: Value,
    ) -> mpsc::Receiver<Result<Value, AcpError>> {
        let (tx, rx) = mpsc::channel();
        if self.closed.load(Ordering::SeqCst) {
            let _ = tx.send(Err(AcpError::new("transport closed", "closed")));
            return rx;
        }
        let req_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut map) = self.pending.lock() {
            if self.closed.load(Ordering::SeqCst) {
                let _ = tx.send(Err(AcpError::new("transport closed", "closed")));
                return rx;
            }
            map.insert(
                req_id,
                PendingEntry {
                    method: method.to_string(),
                    tx: tx.clone(),
                },
            );
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        });
        if let Err(err) = Self::write_raw(&self.stdin, &self.closed, &payload) {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&req_id);
            }
            let _ = tx.send(Err(err));
        }
        rx
    }

    pub fn request(&self, method: &str, params: Value, timeout_s: f64) -> Result<Value, AcpError> {
        let rx = self.request_async(method, params);
        match rx.recv_timeout(Duration::from_secs_f64(timeout_s)) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(AcpError::new(
                format!("ACP request {method} timed out"),
                "timeout",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(AcpError::new("ACP process exited", "process_exit"))
            }
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), AcpError> {
        Self::write_raw(
            &self.stdin,
            &self.closed,
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
        )
    }

    pub fn respond(&self, request_id: &Value, result: Value) -> Result<(), AcpError> {
        Self::write_raw(
            &self.stdin,
            &self.closed,
            &json!({"jsonrpc": "2.0", "id": request_id, "result": result}),
        )
    }

    pub fn respond_error(
        &self,
        request_id: &Value,
        code: i64,
        message: &str,
    ) -> Result<(), AcpError> {
        Self::write_raw(
            &self.stdin,
            &self.closed,
            &json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": code, "message": message}
            }),
        )
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr_buf
            .lock()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }

    pub fn close_and_stop(&self, child: &mut Child, grace_s: f64) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            Self::fail_all(&self.pending, AcpError::new("transport closed", "closed"));
        }
        stop_process(child, &self.stdin, grace_s);
    }
}

#[derive(Default)]
struct TurnState {
    done: bool,
    message: Vec<String>,
    message_bytes: usize,
    thought: Vec<String>,
    thought_bytes: usize,
    output_truncated: bool,
    tools: HashMap<String, Map<String, Value>>,
    tool_order: Vec<String>,
    permissions: Vec<Map<String, Value>>,
    attachments: Vec<Map<String, Value>>,
    attachment_keys: HashSet<String>,
    stop_reason: Option<String>,
    error: Option<AcpError>,
    cancel_requested: bool,
}

pub struct Turn {
    pub session_id: String,
    state: Mutex<TurnState>,
    cvar: Condvar,
    transport: Arc<JsonRpcTransport>,
    sink: Option<UpdateSink>,
}

impl Turn {
    fn new(
        session_id: String,
        transport: Arc<JsonRpcTransport>,
        sink: Option<UpdateSink>,
    ) -> Arc<Self> {
        Arc::new(Self {
            session_id,
            state: Mutex::new(TurnState::default()),
            cvar: Condvar::new(),
            transport,
            sink,
        })
    }

    pub fn completed(&self) -> bool {
        self.state.lock().map(|s| s.done).unwrap_or(true)
    }

    pub fn cancel_requested(&self) -> bool {
        self.state
            .lock()
            .map(|s| s.cancel_requested)
            .unwrap_or(false)
    }

    pub fn cancel(&self) {
        if let Ok(mut st) = self.state.lock() {
            if st.done {
                return;
            }
            st.cancel_requested = true;
        }
        let _ = self
            .transport
            .notify("session/cancel", json!({"sessionId": self.session_id}));
    }

    pub fn wait_done(&self, timeout: Duration) -> bool {
        let Ok(guard) = self.state.lock() else {
            return true;
        };
        if guard.done {
            return true;
        }
        let Ok((guard, _)) = self.cvar.wait_timeout_while(guard, timeout, |s| !s.done) else {
            return true;
        };
        guard.done
    }

    pub fn wait(&self, timeout_s: Option<f64>) -> Result<String, AcpError> {
        let guard = self
            .state
            .lock()
            .map_err(|_| AcpError::new("turn lock poisoned", "turn_failed"))?;
        let guard = if !guard.done {
            if let Some(secs) = timeout_s {
                let (g, _) = self
                    .cvar
                    .wait_timeout_while(guard, Duration::from_secs_f64(secs.max(0.0)), |s| !s.done)
                    .map_err(|_| AcpError::new("turn wait failed", "turn_failed"))?;
                if !g.done {
                    return Err(AcpError::new("ACP prompt timed out", "timeout"));
                }
                g
            } else {
                self.cvar
                    .wait_while(guard, |s| !s.done)
                    .map_err(|_| AcpError::new("turn wait failed", "turn_failed"))?
            }
        } else {
            guard
        };

        if let Some(ref err) = guard.error {
            return Err(err.clone());
        }
        match guard.stop_reason {
            Some(ref r) if !r.is_empty() => Ok(r.clone()),
            _ => Err(AcpError::new(
                "ACP prompt returned no stopReason",
                "protocol_error",
            )),
        }
    }

    pub fn full_output(&self) -> String {
        let Ok(st) = self.state.lock() else {
            return String::new();
        };
        let mut text = st.message.concat().trim().to_string();
        if text.is_empty() {
            text = st.thought.concat().trim().to_string();
        }
        let mut lines = Vec::new();
        for tool_id in &st.tool_order {
            if let Some(tool) = st.tools.get(tool_id) {
                let title = tool
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        tool.get("kind")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or("tool");
                let kind = tool.get("kind").and_then(Value::as_str).unwrap_or("");
                let status = tool.get("status").and_then(Value::as_str).unwrap_or("");
                let suffix_parts: Vec<&str> = [kind, status]
                    .into_iter()
                    .filter(|p| !p.is_empty())
                    .collect();
                if suffix_parts.is_empty() {
                    lines.push(format!("[tool] {title}"));
                } else {
                    lines.push(format!("[tool] {title} ({})", suffix_parts.join("/")));
                }
            }
        }
        for perm in &st.permissions {
            let decision = if perm.get("allowed").and_then(Value::as_bool) == Some(true) {
                "allowed"
            } else {
                "denied"
            };
            let kind = perm
                .get("kind")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown");
            let rule = perm.get("rule").and_then(Value::as_str).unwrap_or("");
            if rule.is_empty() {
                lines.push(format!("[permission] {kind} {decision}"));
            } else {
                lines.push(format!("[permission] {kind} {decision} via {rule}"));
            }
        }
        if !lines.is_empty() {
            if text.is_empty() {
                text = lines.join("\n");
            } else {
                text = format!("{text}\n{}", lines.join("\n"));
            }
        }
        text.trim().to_string()
    }

    pub fn attachments(&self) -> Vec<Value> {
        self.state
            .lock()
            .map(|st| st.attachments.iter().cloned().map(Value::Object).collect())
            .unwrap_or_default()
    }

    pub fn output_truncated(&self) -> bool {
        self.state
            .lock()
            .map(|st| st.output_truncated)
            .unwrap_or(false)
    }

    fn on_update(&self, update: &Map<String, Value>) {
        if let Some(cb) = self.sink.as_ref() {
            cb(update);
        }
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "agent_message_chunk" => {
                if let Ok(mut guard) = self.state.lock() {
                    let st = &mut *guard;
                    let chunk = consume_chunk(update.get("content"), st);
                    push_bounded_chunk(
                        &mut st.message,
                        &mut st.message_bytes,
                        &mut st.output_truncated,
                        chunk,
                    );
                }
            }
            "agent_thought_chunk" => {
                if let Ok(mut guard) = self.state.lock() {
                    let st = &mut *guard;
                    let chunk = consume_chunk(update.get("content"), st);
                    push_bounded_chunk(
                        &mut st.thought,
                        &mut st.thought_bytes,
                        &mut st.output_truncated,
                        chunk,
                    );
                }
            }
            "tool_call" => {
                if let Ok(mut st) = self.state.lock() {
                    collect_tool_attachments(update.get("content"), &mut st);
                    let mut tool_id = update
                        .get("toolCallId")
                        .or_else(|| update.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if tool_id.is_empty() {
                        tool_id = format!("tool-{}", st.tool_order.len() + 1);
                    }
                    let mut item = Map::new();
                    item.insert("id".to_string(), json!(tool_id));
                    for k in ["title", "kind", "status"] {
                        if let Some(v) = update.get(k) {
                            item.insert(k.to_string(), v.clone());
                        }
                    }
                    if !st.tools.contains_key(&tool_id) {
                        st.tool_order.push(tool_id.clone());
                    }
                    st.tools.insert(tool_id, item);
                }
            }
            "tool_call_update" => {
                let tool_id = update
                    .get("toolCallId")
                    .or_else(|| update.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if tool_id.is_empty() {
                    return;
                }
                if let Ok(mut st) = self.state.lock() {
                    collect_tool_attachments(update.get("content"), &mut st);
                    if !st.tools.contains_key(&tool_id) {
                        st.tool_order.push(tool_id.clone());
                        let mut m = Map::new();
                        m.insert("id".to_string(), json!(tool_id));
                        st.tools.insert(tool_id.clone(), m);
                    }
                    if let Some(item) = st.tools.get_mut(&tool_id) {
                        for k in ["title", "kind", "status"] {
                            if let Some(v) = update.get(k) {
                                if !v.is_null() {
                                    item.insert(k.to_string(), v.clone());
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn record_permission(&self, kind: &str, title: &str, allowed: bool, rule: Option<&str>) {
        if let Ok(mut st) = self.state.lock() {
            let mut m = Map::new();
            m.insert("kind".to_string(), json!(kind));
            m.insert("title".to_string(), json!(title));
            m.insert("allowed".to_string(), json!(allowed));
            m.insert("rule".to_string(), json!(rule.unwrap_or("")));
            st.permissions.push(m);
        }
    }

    fn finish(&self, res: Result<Value, AcpError>) {
        if let Ok(mut st) = self.state.lock() {
            match res {
                Ok(val) => {
                    if let Some(reason) = val
                        .as_object()
                        .and_then(|o| o.get("stopReason"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        st.stop_reason = Some(reason.to_string());
                    }
                }
                Err(err) => {
                    st.error = Some(err);
                }
            }
            st.done = true;
            self.cvar.notify_all();
        }
    }
}

fn base64_size(data: &str) -> usize {
    let trimmed = data.trim_end_matches('=');
    trimmed.len() * 3 / 4
}

fn short_sha256(data: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data.as_bytes());
    hex::encode(&hasher.finalize()[..8])
}

fn register_attachment(st: &mut TurnState, meta: Map<String, Value>) {
    if st.attachments.len() >= MAX_ATTACHMENTS {
        return;
    }
    let key = serde_json::to_string(&meta).unwrap_or_default();
    if st.attachment_keys.insert(key) {
        st.attachments.push(meta);
    }
}

fn string_field<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| {
        obj.get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })
}

/// 渲染 ACP ContentBlock；`st` 为 Some 时登记附件元数据（绝不保留 base64/blob 原始数据）。
fn render_content_block(block: &Map<String, Value>, st: Option<&mut TurnState>) -> String {
    let typ = block
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    match typ.as_str() {
        "text" | "" => block
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        "image" | "audio" => {
            let mime = block
                .get("mimeType")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("application/octet-stream");
            let mut meta = Map::new();
            meta.insert("type".to_string(), json!(typ));
            meta.insert("mime_type".to_string(), json!(mime));
            if let Some(data) = block
                .get("data")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                meta.insert("size_bytes".to_string(), json!(base64_size(data)));
                meta.insert("sha256".to_string(), json!(short_sha256(data)));
            }
            if let Some(uri) = string_field(block, &["uri"]) {
                meta.insert("uri".to_string(), json!(uri));
            }
            if let Some(st) = st {
                register_attachment(st, meta);
            }
            format!("[{typ} {mime}]")
        }
        "resource_link" => {
            let uri = string_field(block, &["uri"]).unwrap_or("");
            let name = string_field(block, &["name", "title"]).unwrap_or(uri);
            let mut meta = Map::new();
            meta.insert("type".to_string(), json!("resource_link"));
            for (key, field) in [
                ("uri", "uri"),
                ("name", "name"),
                ("title", "title"),
                ("description", "description"),
                ("mime_type", "mimeType"),
            ] {
                if let Some(val) = string_field(block, &[field]) {
                    meta.insert(key.to_string(), json!(val));
                }
            }
            if let Some(st) = st {
                register_attachment(st, meta);
            }
            if uri.is_empty() {
                format!("[resource_link {name}]")
            } else if name == uri {
                format!("[resource_link {uri}]")
            } else {
                format!("[resource_link {name} {uri}]")
            }
        }
        "resource" => {
            let res = block
                .get("resource")
                .and_then(Value::as_object)
                .unwrap_or(block);
            let uri = string_field(res, &["uri"]).unwrap_or("");
            let text = res
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let mut meta = Map::new();
            meta.insert("type".to_string(), json!("resource"));
            if !uri.is_empty() {
                meta.insert("uri".to_string(), json!(uri));
            }
            if let Some(mime) = string_field(res, &["mimeType"]) {
                meta.insert("mime_type".to_string(), json!(mime));
            }
            if let Some(t) = text {
                meta.insert("text_chars".to_string(), json!(t.chars().count()));
            }
            if let Some(blob) = res
                .get("blob")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                meta.insert("blob_bytes".to_string(), json!(base64_size(blob)));
                meta.insert("sha256".to_string(), json!(short_sha256(blob)));
            }
            if let Some(st) = st {
                register_attachment(st, meta);
            }
            let mut out = if uri.is_empty() {
                "[resource]".to_string()
            } else {
                format!("[resource {uri}]")
            };
            if let Some(t) = text {
                out.push(' ');
                out.push_str(t);
            }
            out
        }
        _ => block
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    }
}

fn push_bounded_chunk(
    dest: &mut Vec<String>,
    total_bytes: &mut usize,
    truncated: &mut bool,
    chunk: String,
) {
    if chunk.is_empty() {
        return;
    }
    if *total_bytes >= MAX_TURN_OUTPUT_BYTES {
        *truncated = true;
        return;
    }
    let remain = MAX_TURN_OUTPUT_BYTES - *total_bytes;
    if chunk.len() <= remain {
        *total_bytes += chunk.len();
        dest.push(chunk);
    } else {
        let mut cut = remain;
        while cut > 0 && !chunk.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut > 0 {
            *total_bytes += cut;
            dest.push(chunk[..cut].to_string());
        }
        *truncated = true;
    }
}

fn consume_chunk(content: Option<&Value>, st: &mut TurnState) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(map)) => render_content_block(map, Some(st)),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_object)
            .map(|m| render_content_block(m, Some(st)))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn collect_tool_attachments(content: Option<&Value>, st: &mut TurnState) {
    match content {
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(obj) = item.as_object() {
                    let _ = render_content_block(obj, Some(st));
                }
            }
        }
        Some(Value::Object(obj)) => {
            let _ = render_content_block(obj, Some(st));
        }
        _ => {}
    }
}

fn preview_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(map)) => render_content_block(map, None),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_object)
            .map(|m| render_content_block(m, None))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// 将 ACP `session/update` 格式化为可读的流式进度行（不包含 base64/blob 数据）。
pub fn update_summary_line(update: &Map<String, Value>) -> Option<String> {
    let kind = update.get("sessionUpdate").and_then(Value::as_str)?;
    match kind {
        "agent_message_chunk" => {
            let text = preview_content(update.get("content"));
            if text.is_empty() {
                None
            } else {
                Some(format!("[message] {text}"))
            }
        }
        "agent_thought_chunk" => {
            let text = preview_content(update.get("content"));
            if text.is_empty() {
                None
            } else {
                Some(format!("[thought] {text}"))
            }
        }
        "tool_call" => {
            let title = string_field(update, &["title"]).unwrap_or("tool");
            let kind = string_field(update, &["kind"]).unwrap_or("");
            let status = string_field(update, &["status"]).unwrap_or("");
            let extra: Vec<&str> = [kind, status]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect();
            if extra.is_empty() {
                Some(format!("[tool] {title}"))
            } else {
                Some(format!("[tool] {title} ({})", extra.join("/")))
            }
        }
        "tool_call_update" => {
            let title = string_field(update, &["title"])
                .or_else(|| string_field(update, &["toolCallId", "id"]))
                .unwrap_or("tool");
            let status = string_field(update, &["status"]).unwrap_or("");
            let content = preview_content(update.get("content"));
            let mut line = format!("[tool] {title}");
            if !status.is_empty() {
                line.push(' ');
                line.push_str(status);
            }
            if !content.is_empty() {
                line.push(' ');
                line.push_str(&content);
            }
            Some(line)
        }
        _ => None,
    }
}

pub fn choose_allow_option(options: Option<&Value>) -> Option<String> {
    let arr = options?.as_array()?;
    arr.iter().filter_map(Value::as_object).find_map(|item| {
        if item.get("kind").and_then(Value::as_str) == Some("allow_once") {
            item.get("optionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        } else {
            None
        }
    })
}

pub fn choose_allow_option_for_policy(options: Option<&Value>, policy: &str) -> Option<String> {
    if let Some(once) = choose_allow_option(options) {
        return Some(once);
    }
    if policy != "bypass" {
        return None;
    }
    let arr = options?.as_array()?;
    arr.iter().filter_map(Value::as_object).find_map(|item| {
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind.starts_with("allow") {
            item.get("optionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        } else {
            None
        }
    })
}

pub struct AcpProvider {
    agent: Map<String, Value>,
    permission_policy: String,
    permission_allow: Vec<String>,
    child: Option<Child>,
    pub transport: Option<Arc<JsonRpcTransport>>,
    pub can_load: bool,
    turns: Arc<Mutex<HashMap<String, Arc<Turn>>>>,
    pub stderr_tail: String,
}

impl AcpProvider {
    pub fn new(agent: Map<String, Value>) -> Result<Self, AcpError> {
        let policy =
            permissions::normalize_policy(agent.get("permission_policy").and_then(Value::as_str))
                .map_err(|e| AcpError::new(e, "bad_agent"))?;
        let allow = permissions::normalize_allow_value(agent.get("permission_allow"))
            .map_err(|e| AcpError::new(e, "bad_agent"))?;
        permissions::validate_allow_for_policy(&policy, &allow)
            .map_err(|e| AcpError::new(e, "bad_agent"))?;
        Ok(Self {
            agent,
            permission_policy: policy,
            permission_allow: allow,
            child: None,
            transport: None,
            can_load: false,
            turns: Arc::new(Mutex::new(HashMap::new())),
            stderr_tail: String::new(),
        })
    }

    pub fn is_alive(&mut self) -> bool {
        match self.child {
            Some(ref mut c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    pub fn start(&mut self, cwd: &str, env_map: &HashMap<String, String>) -> Result<(), AcpError> {
        let cmd = self
            .agent
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if cmd.is_empty() {
            return Err(AcpError::new("ACP agent has no command", "bad_agent"));
        }
        let mut argv = vec![cmd];
        if let Some(Value::Array(args)) = self.agent.get("args") {
            for a in args {
                if let Some(s) = a.as_str() {
                    argv.push(s.to_string());
                }
            }
        }

        let mut child = start_process(&argv, Some(cwd), Some(env_map))?;
        let turns_ref = self.turns.clone();
        let policy = self.permission_policy.clone();
        let allow = self.permission_allow.clone();
        let transport_holder: Arc<Mutex<Option<Arc<JsonRpcTransport>>>> =
            Arc::new(Mutex::new(None));
        let th_clone = transport_holder.clone();

        let handler: MessageHandler = Arc::new(move |method, params, req_id| match method {
            "session/update" => {
                let Some(sid) = params.get("sessionId").and_then(Value::as_str) else {
                    return;
                };
                let Some(upd) = params.get("update").and_then(Value::as_object) else {
                    return;
                };
                let turn = turns_ref.lock().ok().and_then(|m| m.get(sid).cloned());
                if let Some(t) = turn {
                    if !t.completed() {
                        t.on_update(upd);
                    }
                }
            }
            "session/request_permission" => {
                let Some(id_val) = req_id else { return };
                let Some(rpc) = th_clone.lock().ok().and_then(|g| g.clone()) else {
                    return;
                };
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let turn = turns_ref.lock().ok().and_then(|m| m.get(sid).cloned());
                let Some(turn) = turn else {
                    let _ = rpc.respond(id_val, json!({"outcome": {"outcome": "cancelled"}}));
                    return;
                };
                if turn.completed() || turn.cancel_requested() {
                    let _ = rpc.respond(id_val, json!({"outcome": {"outcome": "cancelled"}}));
                    return;
                }
                let empty_tool = json!({});
                let tool = params.get("toolCall").unwrap_or(&empty_tool);
                let (kind, title, tool_name, command) = permissions::extract_tool_facts(tool);
                let (allowed, rule) = permissions::decide_permission(
                    &policy, &kind, &title, &allow, &command, &tool_name,
                )
                .unwrap_or((false, None));
                let options = params.get("options");
                let option_id = if allowed {
                    choose_allow_option_for_policy(options, &policy)
                } else {
                    None
                };
                if let Some(opt_id) = option_id {
                    let _ = rpc.respond(
                        id_val,
                        json!({"outcome": {"outcome": "selected", "optionId": opt_id}}),
                    );
                    turn.record_permission(&kind, &title, true, rule.as_deref());
                } else {
                    let reject = options.and_then(Value::as_array).and_then(|arr| {
                        arr.iter().filter_map(Value::as_object).find_map(|item| {
                            if item.get("kind").and_then(Value::as_str) == Some("reject_once") {
                                item.get("optionId").and_then(Value::as_str)
                            } else {
                                None
                            }
                        })
                    });
                    if let Some(rej_id) = reject {
                        let _ = rpc.respond(
                            id_val,
                            json!({"outcome": {"outcome": "selected", "optionId": rej_id}}),
                        );
                    } else {
                        let _ = rpc.respond(id_val, json!({"outcome": {"outcome": "cancelled"}}));
                    }
                    turn.record_permission(&kind, &title, false, rule.as_deref());
                }
            }
            _ => {
                if let Some(id_val) = req_id {
                    if let Some(rpc) = th_clone.lock().ok().and_then(|g| g.clone()) {
                        let _ = rpc.respond_error(
                            id_val,
                            -32601,
                            &format!("unsupported request: {method}"),
                        );
                    }
                }
            }
        });

        let transport = Arc::new(JsonRpcTransport::new(&mut child, handler));
        if let Ok(mut g) = transport_holder.lock() {
            *g = Some(transport.clone());
        }
        self.child = Some(child);
        self.transport = Some(transport.clone());

        let init_res = transport.request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                }
            }),
            STARTUP_TIMEOUT_S,
        );
        match init_res {
            Ok(Value::Object(obj)) => {
                self.can_load = obj
                    .get("agentCapabilities")
                    .and_then(Value::as_object)
                    .and_then(|c| c.get("loadSession"))
                    .and_then(Value::as_bool)
                    == Some(true);
                Ok(())
            }
            Ok(_) => {
                self.stop();
                Err(AcpError::new(
                    "initialize returned a non-object result",
                    "protocol_error",
                ))
            }
            Err(err) => {
                self.stop();
                Err(err)
            }
        }
    }

    pub fn open_session(
        &self,
        cwd: &str,
        mcp_servers: &[Value],
        load_id: Option<&str>,
    ) -> Result<String, AcpError> {
        let Some(ref rpc) = self.transport else {
            return Err(AcpError::new("ACP provider is not started", "not_started"));
        };
        let session_id = if let Some(existing) = load_id {
            if !self.can_load {
                return Err(AcpError::new(
                    "Provider does not support session/load",
                    "unsupported",
                ));
            }
            let res = rpc.request(
                "session/load",
                json!({
                    "sessionId": existing,
                    "cwd": cwd,
                    "mcpServers": mcp_servers,
                }),
                STARTUP_TIMEOUT_S,
            )?;
            if !res.is_object() {
                return Err(AcpError::new(
                    "invalid session/load response",
                    "protocol_error",
                ));
            }
            existing.to_string()
        } else {
            let res = rpc.request(
                "session/new",
                json!({
                    "cwd": cwd,
                    "mcpServers": mcp_servers,
                }),
                STARTUP_TIMEOUT_S,
            )?;
            let Some(sid) = res
                .as_object()
                .and_then(|o| o.get("sessionId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Err(AcpError::new(
                    "session/new returned no sessionId",
                    "protocol_error",
                ));
            };
            sid.to_string()
        };

        if let Some(mode) = self
            .agent
            .get("permission_mode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let _ = rpc.request(
                "session/set_mode",
                json!({"sessionId": session_id, "modeId": mode}),
                10.0,
            );
        }
        Ok(session_id)
    }

    pub fn prompt(&self, session_id: &str, text: &str) -> Result<Arc<Turn>, AcpError> {
        self.prompt_with_sink(session_id, text, None)
    }

    pub fn prompt_with_sink(
        &self,
        session_id: &str,
        text: &str,
        sink: Option<UpdateSink>,
    ) -> Result<Arc<Turn>, AcpError> {
        let Some(ref rpc) = self.transport else {
            return Err(AcpError::new("ACP provider is not started", "not_started"));
        };
        let turn = Turn::new(session_id.to_string(), rpc.clone(), sink);
        if let Ok(mut map) = self.turns.lock() {
            if let Some(prev) = map.get(session_id) {
                if !prev.completed() {
                    return Err(AcpError::new(
                        "ACP session already has an active prompt",
                        "busy",
                    ));
                }
            }
            map.insert(session_id.to_string(), turn.clone());
        }
        let rx = rpc.request_async(
            "session/prompt",
            json!({
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": text}],
            }),
        );
        let turn_done = turn.clone();
        let turns_cleanup = self.turns.clone();
        let sid_cleanup = session_id.to_string();
        thread::spawn(move || {
            match rx.recv() {
                Ok(res) => turn_done.finish(res),
                Err(_) => {
                    turn_done.finish(Err(AcpError::new("ACP process exited", "process_exit")))
                }
            }
            if let Ok(mut map) = turns_cleanup.lock() {
                if map
                    .get(&sid_cleanup)
                    .is_some_and(|cur| Arc::ptr_eq(cur, &turn_done))
                {
                    map.remove(&sid_cleanup);
                }
            }
        });
        Ok(turn)
    }

    pub fn stop(&mut self) {
        if let Ok(mut map) = self.turns.lock() {
            map.clear();
        }
        if let Some(rpc) = self.transport.take() {
            self.stderr_tail = rpc.stderr_tail();
            if let Some(mut child) = self.child.take() {
                rpc.close_and_stop(&mut child, 0.5);
            }
            self.stderr_tail = rpc.stderr_tail();
        } else if let Some(mut child) = self.child.take() {
            let empty = Mutex::new(None);
            stop_process(&mut child, &empty, 0.5);
        }
    }
}

impl Drop for AcpProvider {
    fn drop(&mut self) {
        self.stop();
    }
}

fn resolve_okron_exe() -> PathBuf {
    if let Some(explicit) = core::env_value("OKRON_BIN").filter(|s| !s.is_empty()) {
        return PathBuf::from(explicit);
    }
    if let Ok(curr) = env::current_exe() {
        let name = curr.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name == "okron" {
            return curr;
        }
        // When linked into a cargo integration test binary (`target/<profile>/deps/<test-hash>`),
        // prefer the compiled sibling `target/<profile>/okron` binary.
        if let Some(deps_dir) = curr.parent() {
            if deps_dir.file_name().and_then(|s| s.to_str()) == Some("deps") {
                if let Some(profile_dir) = deps_dir.parent() {
                    let candidate = profile_dir.join("okron");
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }
        }
        return curr;
    }
    PathBuf::from("okron")
}

fn hub_servers(
    profile: Option<&str>,
    mcp_servers: Option<&[String]>,
    require_mcp: Option<&[String]>,
) -> Vec<Value> {
    let Some(prof) = profile.filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let exe = resolve_okron_exe().to_string_lossy().to_string();
    let home_dir = fs::canonicalize(core::home())
        .unwrap_or_else(|_| core::home())
        .to_string_lossy()
        .to_string();
    let mut args = vec![
        "--home".to_string(),
        home_dir,
        "mcp".to_string(),
        "serve".to_string(),
        "--profile".to_string(),
        prof.to_string(),
    ];
    if let Some(srvs) = mcp_servers.filter(|s| !s.is_empty()) {
        args.push("--servers".to_string());
        args.push(srvs.join(","));
    }
    if let Some(reqs) = require_mcp.filter(|s| !s.is_empty()) {
        args.push("--require".to_string());
        args.push(reqs.join(","));
    }
    vec![json!({
        "name": "okron",
        "command": exe,
        "args": args,
        "env": [],
    })]
}

fn parse_csv_field(fields: &HashMap<String, String>, key: &str) -> Option<Vec<String>> {
    let raw = fields.get(key)?.trim();
    if raw.is_empty() {
        return None;
    }
    let list: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if list.is_empty() {
        None
    } else {
        Some(list)
    }
}

fn build_env_for(
    agent: &Map<String, Value>,
    fields: &HashMap<String, String>,
    resident: bool,
) -> HashMap<String, String> {
    let mut env_map: HashMap<String, String> = env::vars().collect();
    if let Some(Value::Object(overrides)) = agent.get("env") {
        for (k, v) in overrides {
            env_map.insert(k.clone(), agents::expand(v.as_str().unwrap_or(""), fields));
        }
    }
    let job = fields.get("job").cloned().unwrap_or_default();
    let run_id = fields.get("run_id").cloned().unwrap_or_default();
    env_map.insert("OKRON_JOB".to_string(), job);
    if let Some(mcp_srvs) = fields.get("mcp_servers").filter(|s| !s.is_empty()) {
        env_map.insert("OKRON_MCP_SERVERS".to_string(), mcp_srvs.clone());
    }
    if resident {
        env_map.remove("OKRON_RUN_ID");
    } else {
        env_map.insert("OKRON_RUN_ID".to_string(), run_id);
    }
    env_map
}

fn wait_turn(
    turn: &Turn,
    timeout_s: f64,
    interrupt: Option<&(dyn Fn() -> Option<String> + Send + Sync)>,
) -> Result<(String, Option<String>), AcpError> {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_s.max(0.05));
    while !turn.completed() {
        let now = Instant::now();
        let cause = if now >= deadline {
            Some("timeout".to_string())
        } else if let Some(cb) = interrupt {
            cb()
        } else {
            None
        };
        if let Some(cause_str) = cause {
            turn.cancel();
            match turn.wait(Some(2.0)) {
                Ok(reason) => {
                    if cause_str == "timeout" || reason == "cancelled" {
                        return Ok((cause_str, Some(reason)));
                    }
                    break;
                }
                Err(_) => {
                    let final_status = if cause_str == "timeout" {
                        "timeout".to_string()
                    } else {
                        "interrupted".to_string()
                    };
                    return Ok((final_status, None));
                }
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let slice = if interrupt.is_some() {
            remaining.min(Duration::from_millis(80))
        } else {
            remaining
        };
        turn.wait_done(slice);
    }
    let reason = turn.wait(Some(0.0))?;
    let status = if reason == "end_turn" { "ok" } else { "error" };
    Ok((status.to_string(), Some(reason)))
}

pub struct AcpRunner {
    state_path: Option<PathBuf>,
    provider: Option<AcpProvider>,
    session_id: Option<String>,
    fingerprint: String,
}

impl AcpRunner {
    pub fn new(state_path: Option<PathBuf>) -> Self {
        Self {
            state_path,
            provider: None,
            session_id: None,
            fingerprint: String::new(),
        }
    }

    pub fn close(&mut self) {
        if let Some(mut p) = self.provider.take() {
            p.stop();
        }
        self.session_id = None;
    }

    fn connect(
        &mut self,
        config: &Map<String, Value>,
        cwd: &str,
        env_map: &HashMap<String, String>,
        mcp_servers: Option<&[String]>,
        require_mcp: Option<&[String]>,
    ) -> Result<(String, String), AcpError> {
        let servers = hub_servers(
            config.get("mcp_hub").and_then(Value::as_str),
            mcp_servers,
            require_mcp,
        );
        let mcp_digest: Vec<Map<String, Value>> = if config
            .get("mcp_hub")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        {
            crate::mcp::load_all(true)
                .into_iter()
                .filter(|spec| match mcp_servers.filter(|s| !s.is_empty()) {
                    Some(allowed) => spec
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| allowed.iter().any(|a| a == n)),
                    None => true,
                })
                .collect()
        } else {
            Vec::new()
        };
        let identity =
            serde_json::to_vec(&json!([config, cwd, servers, mcp_digest])).unwrap_or_default();
        let mut hasher = Sha256::new();
        hasher.update(&identity);
        let fp = hex::encode(hasher.finalize());

        if fp == self.fingerprint {
            if let (Some(ref mut prov), Some(ref sid)) = (&mut self.provider, &self.session_id) {
                if prov.is_alive() {
                    return Ok((sid.clone(), "reused".to_string()));
                }
            }
        }

        self.close();
        self.fingerprint = fp.clone();

        let previous = self.state_path.as_ref().and_then(|p| {
            core::read_json(p).and_then(|v| {
                let obj = v.as_object()?;
                if obj.get("fingerprint").and_then(Value::as_str) == Some(fp.as_str()) {
                    obj.get("session_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                } else {
                    None
                }
            })
        });

        let mut prov = AcpProvider::new(config.clone())?;
        prov.start(cwd, env_map)?;
        let mut action = "new".to_string();

        if let Some(prev_id) = previous {
            match prov.open_session(cwd, &servers, Some(&prev_id)) {
                Ok(sid) => {
                    self.session_id = Some(sid.clone());
                    self.provider = Some(prov);
                    return Ok((sid, "loaded".to_string()));
                }
                Err(exc) if exc.code == "unsupported" || exc.code == "protocol_error" => {
                    action = "fallback".to_string();
                    core::append_log(json!({
                        "kind": "acp",
                        "action": "load_fallback",
                        "code": exc.code,
                        "job": env_map.get("OKRON_JOB"),
                    }));
                }
                Err(exc) => {
                    prov.stop();
                    return Err(exc);
                }
            }
        }

        let sid = prov.open_session(cwd, &servers, None)?;
        if let Some(ref sp) = self.state_path {
            let _ = core::write_json(
                sp,
                &json!({
                    "fingerprint": fp,
                    "session_id": sid,
                }),
            );
        }
        self.session_id = Some(sid.clone());
        self.provider = Some(prov);
        Ok((sid, action))
    }

    pub fn call(
        &mut self,
        agent: &Map<String, Value>,
        prompt: &str,
        values: Option<&HashMap<String, String>>,
        timeout_s: Option<f64>,
        interrupt: Option<&(dyn Fn() -> Option<String> + Send + Sync)>,
    ) -> Map<String, Value> {
        self.call_with_sink(agent, prompt, values, timeout_s, interrupt, None)
    }

    pub fn call_with_sink(
        &mut self,
        agent: &Map<String, Value>,
        prompt: &str,
        values: Option<&HashMap<String, String>>,
        timeout_s: Option<f64>,
        interrupt: Option<&(dyn Fn() -> Option<String> + Send + Sync)>,
        sink: Option<UpdateSink>,
    ) -> Map<String, Value> {
        let mut fields = values.cloned().unwrap_or_default();
        fields.remove("prompt");
        if self.state_path.is_some() {
            fields.remove("run_id");
            fields.remove("gate_context");
        }

        let command = agents::expand(
            agent.get("command").and_then(Value::as_str).unwrap_or(""),
            &fields,
        )
        .trim()
        .to_string();
        let mut args = Vec::new();
        if let Some(Value::Array(raw_args)) = agent.get("args") {
            for a in raw_args {
                args.push(agents::expand(a.as_str().unwrap_or(""), &fields));
            }
        }
        let raw_cwd = agents::expand(
            agent.get("cwd").and_then(Value::as_str).unwrap_or(""),
            &fields,
        );
        let cwd_path = if raw_cwd.trim().is_empty() {
            env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        } else {
            let p = Path::new(raw_cwd.trim());
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(p)
            }
        };
        let cwd = cwd_path.to_string_lossy().to_string();

        let mut env_overrides = Map::new();
        if let Some(Value::Object(eobj)) = agent.get("env") {
            for (k, v) in eobj {
                env_overrides.insert(
                    k.clone(),
                    Value::String(agents::expand(v.as_str().unwrap_or(""), &fields)),
                );
            }
        }
        let mut config = agent.clone();
        config.insert("command".to_string(), json!(command));
        config.insert("args".to_string(), json!(args));
        config.insert("env".to_string(), Value::Object(env_overrides));

        let env_map = build_env_for(agent, &fields, self.state_path.is_some());
        let timeout = timeout_s
            .or_else(|| agent.get("timeout_s").and_then(Value::as_f64))
            .unwrap_or(1800.0);

        let started = Instant::now();
        let mut session_id: Option<String> = None;
        let mut action: Option<String> = None;
        let mut reason: Option<String> = None;
        let mut turn_opt: Option<Arc<Turn>> = None;
        let mut status = "error".to_string();
        let mut stderr = String::new();

        let mcp_servers = parse_csv_field(&fields, "mcp_servers");
        let require_mcp = parse_csv_field(&fields, "require_mcp");
        let outcome: Result<(), AcpError> = (|| {
            let (sid, act) = self.connect(
                &config,
                &cwd,
                &env_map,
                mcp_servers.as_deref(),
                require_mcp.as_deref(),
            )?;
            session_id = Some(sid.clone());
            action = Some(act);
            let prov = self.provider.as_ref().unwrap();
            let turn = prov.prompt_with_sink(&sid, prompt, sink)?;
            turn_opt = Some(turn.clone());
            let (st, rsn) = wait_turn(&turn, timeout, interrupt)?;
            status = st;
            reason = rsn;
            if status == "error" {
                stderr = format!("ACP stopReason={}", reason.as_deref().unwrap_or("None"));
            }
            if reason.is_none() {
                if let Some(ref sp) = self.state_path {
                    let _ = fs::remove_file(sp);
                }
            }
            Ok(())
        })();

        if let Err(exc) = outcome {
            stderr = format!("AcpError: {}", exc.message);
            if exc.code == "timeout" {
                status = "timeout".to_string();
            }
            let dead = !self.provider.as_mut().is_some_and(|p| p.is_alive());
            if dead
                || matches!(
                    exc.code,
                    "process_exit" | "not_started" | "unsupported" | "timeout"
                )
            {
                if let Some(ref sp) = self.state_path {
                    let _ = fs::remove_file(sp);
                }
            }
        }
        if let (Some(ref prov), Some(ref sid), Some(ref turn)) =
            (&self.provider, &session_id, &turn_opt)
        {
            if let Ok(mut map) = prov.turns.lock() {
                if map.get(sid).is_some_and(|cur| Arc::ptr_eq(cur, turn)) {
                    map.remove(sid);
                }
            }
        }

        let mut provider_stderr = String::new();
        if let Some(ref prov) = self.provider {
            if let Some(ref rpc) = prov.transport {
                provider_stderr = rpc.stderr_tail();
            }
        }
        if self.state_path.is_none()
            || reason.is_none()
            || status == "timeout"
            || status == "interrupted"
        {
            if let Some(mut prov) = self.provider.take() {
                prov.stop();
                if provider_stderr.is_empty() {
                    provider_stderr = prov.stderr_tail.clone();
                }
            }
            self.session_id = None;
        }

        if !provider_stderr.trim().is_empty() {
            stderr = if stderr.is_empty() {
                provider_stderr.trim().to_string()
            } else {
                format!("{}\n{}", provider_stderr.trim(), stderr)
            };
        }

        let output = turn_opt
            .as_ref()
            .map(|t| t.full_output())
            .unwrap_or_default();
        let attachments = turn_opt
            .as_ref()
            .map(|t| t.attachments())
            .unwrap_or_default();
        let exit_code = match status.as_str() {
            "ok" => 0,
            "timeout" => 124,
            "replaced" | "interrupted" => 130,
            _ => 1,
        };
        let turn_trunc = turn_opt.as_ref().is_some_and(|t| t.output_truncated());
        let (out_tail, out_trunc) = core::truncate_tail_chars(&output, 8000);
        let (err_tail, err_trunc) = core::truncate_tail_chars(&stderr, 4000);
        let mut argv = vec![command];
        argv.extend(args);

        json!({
            "status": status,
            "exit": exit_code,
            "ms": started.elapsed().as_millis() as u64,
            "stdout": out_tail,
            "stderr": err_tail,
            "argv": argv,
            "truncated": turn_trunc || out_trunc || err_trunc,
            "protocol": "acp",
            "session_id": session_id,
            "stop_reason": reason,
            "session_action": action,
            "attachments": attachments,
        })
        .as_object()
        .cloned()
        .unwrap()
    }
}

impl Drop for AcpRunner {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn run_acp(
    agent: &Map<String, Value>,
    prompt: &str,
    values: Option<&HashMap<String, String>>,
    timeout_s: Option<f64>,
) -> Map<String, Value> {
    let mut runner = AcpRunner::new(None);
    runner.call(agent, prompt, values, timeout_s, None)
}
