//! 单二进制内置 MCP Hub 与客户端：支持 `stdio` 与 Streamable `http` 上游、凭据注入、命名空间聚合与故障隔离。

use crate::{core, http_mcp, mcp};
use reqwest::blocking::Client as HttpClient;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::io::{self, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

static HUB_STOP: AtomicBool = AtomicBool::new(false);
const MAX_STDIO_MCP_LINE_BYTES: usize = 8 * 1024 * 1024;

extern "C" fn handle_hub_stop_signal(_sig: libc::c_int) {
    HUB_STOP.store(true, Ordering::SeqCst);
}

#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
    pub annotations: Option<Value>,
}

pub struct MergedSecrets {
    pub env: HashMap<String, String>,
    pub headers: HashMap<String, String>,
}

fn scalar_map(server: &str, section: &str, data: &Map<String, Value>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (key, val) in data {
        match val {
            Value::Object(_) | Value::Array(_) => {
                core::append_log(json!({
                    "kind": "hub",
                    "action": "secret_skipped",
                    "server": server,
                    "section": section,
                    "key": key,
                    "error": format!("non-scalar {}", core::json_type_name(val)),
                }));
            }
            Value::String(s) => {
                out.insert(key.clone(), s.clone());
            }
            Value::Null => {
                out.insert(key.clone(), String::new());
            }
            other => {
                out.insert(key.clone(), other.to_string());
            }
        }
    }
    out
}

fn check_section<'a>(
    server: &str,
    label: &str,
    val: Option<&'a Value>,
) -> Option<&'a Map<String, Value>> {
    let v = val?;
    if v.is_null() {
        return None;
    }
    match v.as_object() {
        Some(obj) => Some(obj),
        None => {
            core::emit_alert(
                "secrets_bad_shape",
                json!({
                    "server": server,
                    "error": format!("{label} is {}", core::json_type_name(v)),
                }),
            );
            None
        }
    }
}

fn warn_permissions(path: &Path, server: &str) {
    if let Ok(meta) = fs::metadata(path) {
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            core::emit_alert(
                "secrets_permissions",
                json!({
                    "server": server,
                    "message": format!("{} is 0o{:o}, should be 0o600", path.display(), mode),
                }),
            );
        }
    }
}

pub fn merge_secrets(spec: &Map<String, Value>) -> MergedSecrets {
    let name = spec.get("name").and_then(Value::as_str).unwrap_or("?");
    let mut env_out = HashMap::new();
    if let Some(Value::Object(e)) = spec.get("env") {
        for (k, v) in e {
            if let Some(s) = v.as_str() {
                env_out.insert(k.clone(), s.to_string());
            }
        }
    }
    let mut hdr_out = HashMap::new();
    if let Some(Value::Object(h)) = spec.get("headers") {
        for (k, v) in h {
            if let Some(s) = v.as_str() {
                hdr_out.insert(k.clone(), s.to_string());
            }
        }
    }

    let secret_path = core::home().join("secrets").join(format!("{name}.json"));
    if !secret_path.exists() {
        return MergedSecrets {
            env: env_out,
            headers: hdr_out,
        };
    }

    warn_permissions(&secret_path, name);
    let Some(data) = core::read_json(&secret_path) else {
        core::emit_alert(
            "secrets_unreadable",
            json!({
                "server": name,
            }),
        );
        return MergedSecrets {
            env: env_out,
            headers: hdr_out,
        };
    };
    let Some(obj) = data.as_object() else {
        core::emit_alert(
            "secrets_bad_shape",
            json!({
                "server": name,
                "error": core::json_type_name(&data),
            }),
        );
        return MergedSecrets {
            env: env_out,
            headers: hdr_out,
        };
    };

    if obj.contains_key("env") || obj.contains_key("headers") {
        let mut extra: Vec<String> = obj
            .keys()
            .filter(|k| k.as_str() != "env" && k.as_str() != "headers")
            .cloned()
            .collect();
        extra.sort();
        if !extra.is_empty() {
            core::append_log(json!({
                "kind": "hub",
                "action": "secret_ignored_keys",
                "server": name,
                "keys": extra,
            }));
        }
        if let Some(sec) = check_section(name, "env", obj.get("env")) {
            env_out.extend(scalar_map(name, "env", sec));
        }
        if let Some(sec) = check_section(name, "headers", obj.get("headers")) {
            hdr_out.extend(scalar_map(name, "headers", sec));
        }
    } else if spec.get("transport").and_then(Value::as_str) == Some("stdio") {
        env_out.extend(scalar_map(name, "env", obj));
    } else {
        hdr_out.extend(scalar_map(name, "headers", obj));
    }

    MergedSecrets {
        env: env_out,
        headers: hdr_out,
    }
}

// ------------------------------------------------------------------ MCP 客户端连接（Stdio + Streamable HTTP）

pub enum McpSession {
    Stdio(StdioMcpClient),
    BrokerStdio(BrokerStdioMcpClient),
    Http(Box<HttpMcpClient>),
}

type PendingMap = HashMap<i64, mpsc::Sender<Result<Value, String>>>;
fn write_stdin_message(stdin: &Arc<Mutex<Option<ChildStdin>>>, msg: &Value) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(msg).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    let mut guard = stdin.lock().map_err(|_| "stdin poisoned".to_string())?;
    let Some(ref mut pipe) = *guard else {
        return Err("MCP stdin closed".to_string());
    };
    pipe.write_all(&bytes)
        .and_then(|_| pipe.flush())
        .map_err(|e| format!("write to MCP failed: {e}"))
}

fn run_command_input(command: &str, input: &str, timeout: Duration) -> Result<String, String> {
    let mut cmd = match crate::sandbox::hook_command("/bin/sh", &["-c", command]) {
        Ok(cmd) => cmd,
        Err(err) => {
            core::append_log(json!({
                "kind": "sandbox",
                "action": "hook_failed",
                "hook": "sampling",
                "error": core::truncate_head_chars(&err, 200),
            }));
            return Err(err);
        }
    };
    cmd.env("OKRON_IN_SAMPLING_HOOK", "1");
    let mut bytes = input.as_bytes().to_vec();
    bytes.push(b'\n');
    let out = crate::process::run_command(
        cmd,
        Some(bytes),
        timeout,
        crate::process::DEFAULT_MAX_CAPTURE_BYTES,
        true,
        None,
    )
    .map_err(|e| format!("failed to spawn sampling command: {e}"))?;
    if out.timed_out {
        return Err("sampling command timed out".to_string());
    }
    if !out.ok {
        return Err(format!(
            "sampling command exited with {}: {}",
            out.returncode,
            out.stderr.trim()
        ));
    }
    Ok(out.stdout)
}

pub(crate) fn handle_sampling_request(method: &str, params: &Value) -> Result<Value, String> {
    let result = handle_sampling_request_inner(method, params);
    core::append_log(json!({
        "kind": "hub",
        "action": "sampling",
        "ok": result.is_ok(),
    }));
    result
}

fn handle_sampling_request_inner(method: &str, params: &Value) -> Result<Value, String> {
    if method != "sampling/createMessage" {
        return Err(format!("unsupported client request method {method:?}"));
    }
    if env::var("OKRON_IN_SAMPLING_HOOK").as_deref() == Ok("1") {
        return Err("recursive sampling hook blocked".to_string());
    }
    let Some(command) = core::sampling_command() else {
        return Err(
            "upstream requested sampling/createMessage but no sampling command is configured \
             (set OKRON_HUB_SAMPLING_COMMAND or `okron config set sampling_command ...`)"
                .to_string(),
        );
    };
    let input = serde_json::to_string(&json!({"method": method, "params": params}))
        .map_err(|e| e.to_string())?;
    let out = run_command_input(&command, &input, Duration::from_secs(120))?;
    let value: Value = serde_json::from_str(out.trim())
        .map_err(|e| format!("sampling command returned invalid JSON: {e}"))?;
    if let Some(err) = value.get("error").and_then(Value::as_object) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("sampling command returned error");
        return Err(msg.to_string());
    }
    if let Some(result) = value.get("result") {
        return Ok(result.clone());
    }
    Ok(value)
}

pub struct StdioMcpClient {
    child: Child,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pending: Arc<Mutex<PendingMap>>,
    next_id: AtomicI64,
    pub(crate) capabilities: Value,
}

impl StdioMcpClient {
    pub(crate) fn connect(
        command: &str,
        args: &[String],
        env_extra: &HashMap<String, String>,
        timeout: Duration,
        client_capabilities: &Value,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .envs(env_extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn MCP server {command:?}: {e}"))?;
        let stdin = Arc::new(Mutex::new(child.stdin.take()));
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "MCP stdout unavailable".to_string())?;
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = pending.clone();
        let stdin_reader = stdin.clone();

        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(line)) =
                crate::process::read_bounded_line(&mut reader, MAX_STDIO_MCP_LINE_BYTES)
            {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if let Some(method) = msg.get("method").and_then(Value::as_str) {
                    if let Some(req_id) = msg.get("id").cloned() {
                        let params = msg.get("params").cloned().unwrap_or(Value::Null);
                        let method = method.to_string();
                        let reply_stdin = stdin_reader.clone();
                        thread::spawn(move || {
                            let reply = match handle_sampling_request(&method, &params) {
                                Ok(result) => json!({"jsonrpc":"2.0","id":req_id,"result":result}),
                                Err(err) => json!({
                                    "jsonrpc":"2.0","id":req_id,
                                    "error":{"code":-32601,"message":err}
                                }),
                            };
                            let _ = write_stdin_message(&reply_stdin, &reply);
                        });
                    }
                    continue;
                }
                let Some(id) = msg.get("id").and_then(Value::as_i64) else {
                    continue;
                };
                let tx = pending_reader.lock().ok().and_then(|mut m| m.remove(&id));
                if let Some(sender) = tx {
                    if let Some(err) = msg.get("error") {
                        let text = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("MCP RPC error");
                        let _ = sender.send(Err(text.to_string()));
                    } else {
                        let _ = sender.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                    }
                }
            }
            if let Ok(mut m) = pending_reader.lock() {
                for (_, tx) in m.drain() {
                    let _ = tx.send(Err("MCP upstream process exited".to_string()));
                }
            }
        });

        let mut client = Self {
            child,
            stdin,
            pending,
            next_id: AtomicI64::new(1),
            capabilities: Value::Null,
        };
        let init = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": client_capabilities,
                "clientInfo": {"name": "okron", "version": env!("CARGO_PKG_VERSION")},
            }),
            timeout,
        )?;
        client.capabilities = init.get("capabilities").cloned().unwrap_or(Value::Null);
        let _ = client.notify("notifications/initialized", json!({}));
        Ok(client)
    }

    fn write_msg(&self, msg: &Value) -> Result<(), String> {
        write_stdin_message(&self.stdin, msg)
    }

    pub(crate) fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write_msg(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    pub(crate) fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        if let Ok(mut map) = self.pending.lock() {
            map.insert(id, tx);
        }
        if let Err(e) = self.write_msg(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })) {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                Err("timeout".to_string())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("MCP upstream process exited".to_string())
            }
        }
    }

    pub fn shutdown(&mut self) {
        if let Ok(mut g) = self.stdin.lock() {
            let _ = g.take();
        }
        let pgid = self.child.id() as i32;
        // 即使外层包装进程已先退出，也无条件回收整个进程组以防孙进程残留。
        let _ = crate::process::kill_process_group(pgid, Duration::from_millis(50));
        let _ = self.child.wait();
    }
}

impl Drop for StdioMcpClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub struct BrokerStdioMcpClient {
    server: String,
    socket: PathBuf,
    role: crate::broker::BrokerRole,
    capabilities: Value,
}

impl BrokerStdioMcpClient {
    fn connect(
        server: &str,
        socket: &Path,
        timeout: Duration,
        role: crate::broker::BrokerRole,
    ) -> Result<Self, String> {
        let init = crate::broker::stdio_mcp_request(
            socket,
            server,
            "initialize",
            json!({}),
            timeout,
            &role,
        )?;
        let capabilities = init.get("capabilities").cloned().unwrap_or(Value::Null);
        Ok(Self {
            server: server.to_string(),
            socket: socket.to_path_buf(),
            role,
            capabilities,
        })
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        crate::broker::stdio_mcp_request(
            &self.socket,
            &self.server,
            method,
            params,
            timeout,
            &self.role,
        )
    }
}

pub struct HttpMcpClient {
    url: String,
    client: HttpClient,
    headers: Mutex<HeaderMap>,
    session_id: Mutex<Option<String>>,
    next_id: AtomicI64,
    capabilities: Value,
    client_capabilities: Value,
    oauth_ctx: Option<(String, Map<String, Value>)>,
    broker: Option<(String, PathBuf, crate::broker::BrokerRole)>,
}

impl Drop for HttpMcpClient {
    fn drop(&mut self) {
        let sid = self.session_id.lock().ok().and_then(|mut g| g.take());
        let Some(sid) = sid else { return };
        if let Some((ref server, ref socket, ref role)) = self.broker {
            let headers = vec![("Mcp-Session-Id".to_string(), sid)];
            let _ = crate::broker::http_mcp_request(
                socket,
                server,
                "DELETE",
                &headers,
                "",
                Duration::from_secs(1),
                role,
            );
            return;
        }
        if let Ok(hdrs) = self.headers.lock() {
            http_mcp::send_session_delete(&self.client, &self.url, &hdrs, &sid);
        }
    }
}

impl HttpMcpClient {
    fn connect(
        url: &str,
        raw_headers: &HashMap<String, String>,
        timeout: Duration,
        client_capabilities: &Value,
        oauth_ctx: Option<(String, Map<String, Value>)>,
    ) -> Result<Self, String> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        for (k, v) in raw_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                headers.insert(hn, hv);
            }
        }
        let client = http_mcp::build_client(timeout)?;
        let mut http = Self {
            url: url.to_string(),
            client,
            headers: Mutex::new(headers),
            session_id: Mutex::new(None),
            next_id: AtomicI64::new(1),
            capabilities: Value::Null,
            client_capabilities: client_capabilities.clone(),
            oauth_ctx,
            broker: None,
        };
        http.initialize(timeout, client_capabilities)?;
        Ok(http)
    }

    fn connect_broker(
        server: &str,
        socket: &Path,
        timeout: Duration,
        client_capabilities: &Value,
        role: crate::broker::BrokerRole,
    ) -> Result<Self, String> {
        let client = http_mcp::build_client(timeout)?;
        let mut http = Self {
            url: String::new(),
            client,
            headers: Mutex::new(HeaderMap::new()),
            session_id: Mutex::new(None),
            next_id: AtomicI64::new(1),
            capabilities: Value::Null,
            client_capabilities: client_capabilities.clone(),
            oauth_ctx: None,
            broker: Some((server.to_string(), socket.to_path_buf(), role)),
        };
        http.initialize(timeout, client_capabilities)?;
        Ok(http)
    }

    fn initialize(&mut self, timeout: Duration, client_capabilities: &Value) -> Result<(), String> {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": client_capabilities,
                "clientInfo": {"name": "okron", "version": env!("CARGO_PKG_VERSION")},
            }),
            timeout,
        )?;
        self.capabilities = init.get("capabilities").cloned().unwrap_or(Value::Null);
        let _ = self.notify("notifications/initialized", timeout);
        Ok(())
    }

    fn reinitialize(&self, timeout: Duration) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": self.client_capabilities,
                "clientInfo": {"name": "okron", "version": env!("CARGO_PKG_VERSION")},
            },
        });
        let (status, sid_hdr, ctype, text) = self.send_payload(&payload, timeout)?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP MCP re-initialize returned status {status}"));
        }
        if let Some(sid_hdr) = sid_hdr {
            if let Ok(mut guard) = self.session_id.lock() {
                *guard = Some(sid_hdr);
            }
        }
        let msg_val: Value = if ctype.to_lowercase().contains("text/event-stream") {
            http_mcp::parse_sse_response_for_id(&text, id)
                .ok_or_else(|| "SSE stream contained no matching JSON-RPC response".to_string())?
        } else {
            serde_json::from_str(&text)
                .map_err(|e| format!("invalid JSON-RPC HTTP response: {e}"))?
        };
        if let Some(err) = msg_val.get("error") {
            let m = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("MCP HTTP error");
            return Err(m.to_string());
        }
        let _ = self.notify("notifications/initialized", timeout);
        Ok(())
    }

    fn send_payload_once(
        &self,
        payload: &Value,
        timeout: Duration,
    ) -> Result<(u16, Option<String>, String, String), String> {
        let base_headers = self.headers.lock().map(|g| g.clone()).unwrap_or_default();
        let current_sid = self.session_id.lock().ok().and_then(|g| g.clone());
        let mut req = self
            .client
            .post(&self.url)
            .headers(base_headers.clone())
            .timeout(timeout)
            .json(payload);
        if let Some(ref sid) = current_sid {
            req = req.header("Mcp-Session-Id", sid);
        }
        let resp = req
            .send()
            .map_err(|e| http_mcp::sanitize_http_error(&e, &self.url, "HTTP MCP request failed"))?;
        let status = resp.status().as_u16();
        let sid = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        if let Some(sid_hdr) = sid.clone() {
            if let Ok(mut guard) = self.session_id.lock() {
                *guard = Some(sid_hdr);
            }
        }
        let ctype = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let text = if ctype.to_ascii_lowercase().contains("text/event-stream") {
            let req_id = payload.get("id");
            let active_sid = sid.as_deref().or(current_sid.as_deref());
            let mut reply_fn = |reply: &Value| {
                http_mcp::post_sampling_reply(
                    &self.client,
                    &self.url,
                    &base_headers,
                    active_sid,
                    reply,
                    timeout,
                    "HTTP MCP",
                )
            };
            let (raw, _) = http_mcp::read_sse_exchange(
                resp,
                req_id,
                http_mcp::MAX_HTTP_MCP_BYTES,
                &mut reply_fn,
            )?;
            raw
        } else {
            http_mcp::read_bounded_body(resp, http_mcp::MAX_HTTP_MCP_BYTES)?
        };
        Ok((status, sid, ctype, text))
    }

    fn send_payload(
        &self,
        payload: &Value,
        timeout: Duration,
    ) -> Result<(u16, Option<String>, String, String), String> {
        if let Some((ref server, ref socket, ref role)) = self.broker {
            let mut headers = vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                (
                    "Accept".to_string(),
                    "application/json, text/event-stream".to_string(),
                ),
            ];
            if let Ok(guard) = self.session_id.lock() {
                if let Some(ref sid) = *guard {
                    headers.push(("Mcp-Session-Id".to_string(), sid.clone()));
                }
            }
            let body = serde_json::to_string(payload).map_err(|e| e.to_string())?;
            let resp = crate::broker::http_mcp_request(
                socket, server, "POST", &headers, &body, timeout, role,
            )?;
            return Ok((resp.status, resp.session_id, resp.content_type, resp.body));
        }

        let (status, sid, ctype, text) = self.send_payload_once(payload, timeout)?;
        if status == 401 {
            if let Some((ref sname, ref spec)) = self.oauth_ctx {
                let stale = self
                    .headers
                    .lock()
                    .ok()
                    .and_then(|h| {
                        h.get(AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(ToString::to_string)
                    })
                    .and_then(|s| s.strip_prefix("Bearer ").map(ToString::to_string));
                if let Ok(fresh) =
                    crate::oauth::force_refresh_bearer_token(sname, spec, stale.as_deref())
                {
                    if let Ok(val) = HeaderValue::from_str(&format!("Bearer {fresh}")) {
                        if let Ok(mut h) = self.headers.lock() {
                            h.insert(AUTHORIZATION, val);
                        }
                        return self.send_payload_once(payload, timeout);
                    }
                }
            }
        }
        Ok((status, sid, ctype, text))
    }

    fn notify(&self, method: &str, timeout: Duration) -> Result<(), String> {
        let payload = json!({"jsonrpc": "2.0", "method": method});
        let _ = self.send_payload(&payload, timeout);
        Ok(())
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let had_session = self.session_id.lock().ok().is_some_and(|g| g.is_some());
        let (mut status, mut sid_hdr, mut ctype, mut text) =
            self.send_payload(&payload, timeout)?;
        if status == 404 && method != "initialize" && had_session {
            if let Ok(mut guard) = self.session_id.lock() {
                *guard = None;
            }
            if self.reinitialize(timeout).is_ok() {
                let retry_res = self.send_payload(&payload, timeout)?;
                status = retry_res.0;
                sid_hdr = retry_res.1;
                ctype = retry_res.2;
                text = retry_res.3;
            }
        }
        if !(200..300).contains(&status) {
            return Err(format!("HTTP MCP returned status {status}"));
        }
        if let Some(sid_hdr) = sid_hdr {
            if let Ok(mut guard) = self.session_id.lock() {
                *guard = Some(sid_hdr);
            }
        }
        let ctype = ctype.to_lowercase();
        let msg_val: Value = if ctype.contains("text/event-stream") {
            http_mcp::parse_sse_response_for_id(&text, id)
                .ok_or_else(|| "SSE stream contained no matching JSON-RPC response".to_string())?
        } else {
            serde_json::from_str(&text)
                .map_err(|e| format!("invalid JSON-RPC HTTP response: {e}"))?
        };

        if let Some(err) = msg_val.get("error") {
            let m = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("MCP HTTP error");
            return Err(m.to_string());
        }
        Ok(msg_val.get("result").cloned().unwrap_or(Value::Null))
    }
}

impl McpSession {
    pub fn connect(spec: &Map<String, Value>, timeout: Duration) -> Result<Self, String> {
        Self::connect_with_role(spec, timeout, crate::broker::BrokerRole::ReadOnly)
    }

    pub fn connect_with_role(
        spec: &Map<String, Value>,
        timeout: Duration,
        role: crate::broker::BrokerRole,
    ) -> Result<Self, String> {
        let sname = spec.get("name").and_then(Value::as_str).unwrap_or("?");
        let default_tr = if spec
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        {
            "stdio"
        } else {
            "http"
        };
        let transport = spec
            .get("transport")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_tr);
        if transport != "stdio" && transport != "http" {
            core::emit_alert(
                "mcp_transport_removed",
                json!({
                    "server": sname,
                    "transport": transport,
                }),
            );
            return Err(format!(
                "transport {transport:?} was removed (HTTP+SSE deprecated 2025-03-26); re-add this server with --transport http"
            ));
        }
        let client_capabilities = if core::sampling_command().is_some() {
            json!({"sampling": {}})
        } else {
            json!({})
        };
        if transport == "stdio" {
            if let Some(socket) = core::broker_socket() {
                return Ok(Self::BrokerStdio(BrokerStdioMcpClient::connect(
                    sname, &socket, timeout, role,
                )?));
            }
            let merged = merge_secrets(spec);
            let cmd = spec.get("command").and_then(Value::as_str).unwrap_or("");
            let args: Vec<String> = spec
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            Ok(Self::Stdio(StdioMcpClient::connect(
                cmd,
                &args,
                &merged.env,
                timeout,
                &client_capabilities,
            )?))
        } else {
            let url = spec.get("url").and_then(Value::as_str).unwrap_or("");
            if let Some(socket) = core::broker_socket() {
                return Ok(Self::Http(Box::new(HttpMcpClient::connect_broker(
                    sname,
                    &socket,
                    timeout,
                    &client_capabilities,
                    role,
                )?)));
            }
            let merged = merge_secrets(spec);
            let mut headers = merged.headers;
            let has_auth = headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("authorization"));
            let mut oauth_ctx = None;
            if !has_auth && spec.get("oauth").is_some_and(|v| !v.is_null()) {
                let token = crate::oauth::bearer_token(sname, spec)?;
                headers.insert("Authorization".to_string(), format!("Bearer {token}"));
                oauth_ctx = Some((sname.to_string(), spec.clone()));
            }
            Ok(Self::Http(Box::new(HttpMcpClient::connect(
                url,
                &headers,
                timeout,
                &client_capabilities,
                oauth_ctx,
            )?)))
        }
    }

    pub fn capabilities(&self) -> Value {
        match self {
            Self::Stdio(s) => s.capabilities.clone(),
            Self::BrokerStdio(b) => b.capabilities.clone(),
            Self::Http(h) => h.capabilities.clone(),
        }
    }

    pub fn request_raw(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        match self {
            Self::Stdio(s) => s.request(method, params, timeout),
            Self::BrokerStdio(b) => b.request(method, params, timeout),
            Self::Http(h) => h.request(method, params, timeout),
        }
    }

    fn list_paginated(
        &self,
        method: &str,
        field: &str,
        timeout: Duration,
    ) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..32 {
            let params = match cursor {
                Some(ref c) => json!({"cursor": c}),
                None => json!({}),
            };
            let res = self.request_raw(method, params, timeout)?;
            if let Some(arr) = res.get(field).and_then(Value::as_array) {
                out.extend(arr.iter().cloned());
            }
            cursor = res
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    pub fn list_resources(&self, timeout: Duration) -> Result<Vec<Value>, String> {
        self.list_paginated("resources/list", "resources", timeout)
    }

    pub fn list_resource_templates(&self, timeout: Duration) -> Result<Vec<Value>, String> {
        self.list_paginated("resources/templates/list", "resourceTemplates", timeout)
    }

    pub fn read_resource(&self, uri: &str, timeout: Duration) -> Result<Value, String> {
        self.request_raw("resources/read", json!({"uri": uri}), timeout)
    }

    pub fn list_prompts(&self, timeout: Duration) -> Result<Vec<Value>, String> {
        self.list_paginated("prompts/list", "prompts", timeout)
    }

    pub fn get_prompt(
        &self,
        name: &str,
        arguments: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let mut params = json!({"name": name});
        if let Some(args) = arguments.filter(|v| !v.is_null()) {
            if let Some(obj) = params.as_object_mut() {
                obj.insert("arguments".to_string(), args);
            }
        }
        self.request_raw("prompts/get", params, timeout)
    }

    pub fn list_tools(&self, timeout: Duration) -> Result<Vec<ToolDef>, String> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..32 {
            let params = match cursor {
                Some(ref c) => json!({"cursor": c}),
                None => json!({}),
            };
            let res = match self {
                Self::Stdio(s) => s.request("tools/list", params, timeout)?,
                Self::BrokerStdio(b) => b.request("tools/list", params, timeout)?,
                Self::Http(h) => h.request("tools/list", params, timeout)?,
            };
            if let Some(arr) = res.get("tools").and_then(Value::as_array) {
                for item in arr {
                    let Some(name) = item.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let description = item
                        .get("description")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let input_schema = item
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                    let annotations = item.get("annotations").cloned().filter(|v| !v.is_null());
                    out.push(ToolDef {
                        name: name.to_string(),
                        description,
                        input_schema,
                        annotations,
                    });
                }
            }
            cursor = res
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    pub fn call_tool(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let params = json!({
            "name": name,
            "arguments": arguments,
        });
        match self {
            Self::Stdio(s) => s.request("tools/call", params, timeout),
            Self::BrokerStdio(b) => b.request("tools/call", params, timeout),
            Self::Http(h) => h.request("tools/call", params, timeout),
        }
    }
}

// ------------------------------------------------------------------ MCP Hub (stdio Server)

struct UpstreamInit {
    session: McpSession,
    tools: Vec<ToolDef>,
    resources: Vec<Value>,
    resource_templates: Vec<Value>,
    prompts: Vec<Value>,
    capabilities: Value,
}

struct ConnectItem {
    idx: usize,
    name: String,
    spec: Map<String, Value>,
    read_only: bool,
    connect_timeout: Duration,
    call_timeout: Duration,
    result: Result<UpstreamInit, String>,
}

struct Upstream {
    name: String,
    spec: Map<String, Value>,
    session: McpSession,
    tools: Vec<ToolDef>,
    resources: Vec<Value>,
    resource_templates: Vec<Value>,
    prompts: Vec<Value>,
    capabilities: Value,
    read_only: bool,
    connect_timeout: Duration,
    call_timeout: Duration,
}

#[derive(Default)]
struct HubCatalog {
    upstreams: Vec<Upstream>,
    failed_upstreams: BTreeMap<String, String>,
    index: HashMap<String, (usize, String)>,
    blocked: HashMap<String, String>,
    exposed_tools: Vec<Value>,
    resources: Vec<Value>,
    resource_index: HashMap<String, (usize, String)>,
    resource_templates: Vec<Value>,
    prompts: Vec<Value>,
    prompt_index: HashMap<String, (usize, String)>,
}

fn normalize_server_list(list: Option<&[String]>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(items) = list {
        for raw in items {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !out.iter().any(|x: &String| x == trimmed) {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

pub(crate) fn sanitize_upstream_error(spec: &Map<String, Value>, raw: &str) -> String {
    let mut out = http_mcp::sanitize_error_text(raw, spec.get("url").and_then(Value::as_str));
    let mut secrets: Vec<String> = Vec::new();
    let name = spec.get("name").and_then(Value::as_str).unwrap_or("");
    if !name.is_empty() {
        let merged = merge_secrets(spec);
        for v in merged.env.into_values().chain(merged.headers.into_values()) {
            if v.len() >= 6 {
                secrets.push(v);
            }
        }
        let oauth_path = core::home()
            .join("secrets")
            .join(format!("{name}.oauth.json"));
        if let Some(Value::Object(obj)) = core::read_json(&oauth_path) {
            for k in ["access_token", "refresh_token", "client_secret"] {
                if let Some(s) = obj.get(k).and_then(Value::as_str) {
                    if s.len() >= 6 {
                        secrets.push(s.to_string());
                    }
                }
            }
        }
    }
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for secret in secrets {
        out = out.replace(&secret, "[REDACTED]");
    }
    core::truncate_head_chars(&out, 180)
}

fn load_upstream_capabilities(
    sess: &McpSession,
    caps: &Value,
    timeout: Duration,
    sname: &str,
) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let mut resources = Vec::new();
    let mut templates = Vec::new();
    let mut prompts = Vec::new();
    if caps.get("resources").is_some() {
        match sess.list_resources(timeout) {
            Ok(v) => resources = v,
            Err(err) => core::append_log(json!({
                "kind": "hub",
                "action": "upstream_capability_failed",
                "server": sname,
                "capability": "resources/list",
                "error": core::truncate_head_chars(&err, 200),
            })),
        }
        match sess.list_resource_templates(timeout) {
            Ok(v) => templates = v,
            Err(err) if !err.to_lowercase().contains("method not found") => {
                core::append_log(json!({
                    "kind": "hub",
                    "action": "upstream_capability_failed",
                    "server": sname,
                    "capability": "resources/templates/list",
                    "error": core::truncate_head_chars(&err, 200),
                }));
            }
            Err(_) => {}
        }
    }
    if caps.get("prompts").is_some() {
        match sess.list_prompts(timeout) {
            Ok(v) => prompts = v,
            Err(err) => core::append_log(json!({
                "kind": "hub",
                "action": "upstream_capability_failed",
                "server": sname,
                "capability": "prompts/list",
                "error": core::truncate_head_chars(&err, 200),
            })),
        }
    }
    (resources, templates, prompts)
}

fn build_catalog(
    profile: &str,
    servers_filter: Option<&[String]>,
    require_servers: &[String],
    default_connect_timeout: Duration,
    default_call_timeout: Duration,
    max_parallel: usize,
) -> HubCatalog {
    let loaded = mcp::load_all(true);
    let mut failed_upstreams = BTreeMap::new();
    let mut failed_names: Vec<String> = Vec::new();
    let specs: Vec<Map<String, Value>> = match servers_filter {
        Some(filter) => {
            let mut selected = Vec::new();
            for name in filter {
                if let Some(spec) = loaded
                    .iter()
                    .find(|s| s.get("name").and_then(Value::as_str) == Some(name.as_str()))
                {
                    let ro = spec
                        .get("read_only")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    if profile == "gate" && !ro {
                        let msg = "read-write server is not allowed in gate profile".to_string();
                        failed_upstreams.insert(name.clone(), msg);
                        failed_names.push(name.clone());
                        continue;
                    }
                    selected.push(spec.clone());
                } else {
                    let msg = "server not found or disabled".to_string();
                    failed_upstreams.insert(name.clone(), msg);
                    failed_names.push(name.clone());
                }
            }
            selected
        }
        None => loaded
            .into_iter()
            .filter(|s| {
                profile != "gate" || s.get("read_only").and_then(Value::as_bool).unwrap_or(true)
            })
            .collect(),
    };
    for req in require_servers {
        if failed_upstreams.contains_key(req) {
            continue;
        }
        let in_selected = specs
            .iter()
            .any(|s| s.get("name").and_then(Value::as_str) == Some(req.as_str()));
        if !in_selected {
            let msg = if servers_filter.is_some() {
                "required server is not included in --servers".to_string()
            } else {
                "required server not found, disabled, or blocked by profile".to_string()
            };
            failed_upstreams.insert(req.clone(), msg);
            failed_names.push(req.clone());
        }
    }

    let mut upstreams: Vec<Upstream> = Vec::new();

    if !specs.is_empty() {
        let queue = Arc::new(Mutex::new(
            specs.iter().cloned().enumerate().collect::<Vec<_>>(),
        ));
        let results: Arc<Mutex<Vec<ConnectItem>>> = Arc::new(Mutex::new(Vec::new()));
        let workers = max_parallel.min(specs.len());
        let mut handles = Vec::with_capacity(workers);

        for _ in 0..workers {
            let q = queue.clone();
            let res_vec = results.clone();
            let prof_str = profile.to_string();
            handles.push(thread::spawn(move || loop {
                let item = q.lock().ok().and_then(|mut g| {
                    if g.is_empty() {
                        None
                    } else {
                        Some(g.remove(0))
                    }
                });
                let Some((idx, spec)) = item else { break };
                let sname = spec
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                let ro = spec
                    .get("read_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let server_timeout = |key: &str, fallback: Duration| -> Duration {
                    spec.get(key)
                        .and_then(Value::as_f64)
                        .filter(|n| n.is_finite() && *n >= 0.1)
                        .map(Duration::from_secs_f64)
                        .unwrap_or(fallback)
                };
                let connect_timeout = server_timeout("connect_timeout", default_connect_timeout);
                let call_timeout = server_timeout("call_timeout", default_call_timeout);
                let role = if prof_str == "agent" {
                    crate::broker::BrokerRole::Agent
                } else {
                    crate::broker::BrokerRole::ReadOnly
                };
                let connected = (|| -> Result<UpstreamInit, String> {
                    let sess = McpSession::connect_with_role(&spec, connect_timeout, role)?;
                    let capabilities = sess.capabilities();
                    let tools = sess.list_tools(connect_timeout)?;
                    let (resources, resource_templates, prompts) =
                        load_upstream_capabilities(&sess, &capabilities, connect_timeout, &sname);
                    Ok(UpstreamInit {
                        session: sess,
                        tools,
                        resources,
                        resource_templates,
                        prompts,
                        capabilities,
                    })
                })();
                if let Ok(mut out) = res_vec.lock() {
                    out.push(ConnectItem {
                        idx,
                        name: sname,
                        spec,
                        read_only: ro,
                        connect_timeout,
                        call_timeout,
                        result: connected,
                    });
                }
            }));
        }
        for h in handles {
            let _ = h.join();
        }
        if let Ok(mut collected) = results.lock() {
            collected.sort_by_key(|x| x.idx);
            for item in collected.drain(..) {
                match item.result {
                    Ok(init) => {
                        upstreams.push(Upstream {
                            name: item.name,
                            spec: item.spec,
                            session: init.session,
                            tools: init.tools,
                            resources: init.resources,
                            resource_templates: init.resource_templates,
                            prompts: init.prompts,
                            capabilities: init.capabilities,
                            read_only: item.read_only,
                            connect_timeout: item.connect_timeout,
                            call_timeout: item.call_timeout,
                        });
                    }
                    Err(err) => {
                        let clean_err = sanitize_upstream_error(&item.spec, &err);
                        core::append_log(json!({
                            "kind": "hub",
                            "action": "upstream_failed",
                            "server": item.name,
                            "error": clean_err,
                        }));
                        failed_upstreams.insert(item.name.clone(), clean_err);
                        failed_names.push(item.name);
                    }
                }
            }
        };
    }

    let aggregated = aggregate_indexes(profile, &upstreams, true);
    let upstream_names: Vec<&str> = upstreams.iter().map(|u| u.name.as_str()).collect();
    core::append_log(json!({
        "kind": "hub",
        "action": "serve_start",
        "profile": profile,
        "upstreams": upstream_names,
        "tools": aggregated.total_upstream_tools,
        "resources": aggregated.resources.len(),
        "prompts": aggregated.prompts.len(),
        "failed": failed_names,
    }));

    HubCatalog {
        upstreams,
        failed_upstreams,
        index: aggregated.index,
        blocked: aggregated.blocked,
        exposed_tools: aggregated.exposed_tools,
        resources: aggregated.resources,
        resource_index: aggregated.resource_index,
        resource_templates: aggregated.resource_templates,
        prompts: aggregated.prompts,
        prompt_index: aggregated.prompt_index,
    }
}

struct AggregatedIndexes {
    index: HashMap<String, (usize, String)>,
    blocked: HashMap<String, String>,
    exposed_tools: Vec<Value>,
    resources: Vec<Value>,
    resource_index: HashMap<String, (usize, String)>,
    resource_templates: Vec<Value>,
    prompts: Vec<Value>,
    prompt_index: HashMap<String, (usize, String)>,
    total_upstream_tools: usize,
}

fn aggregate_indexes(
    profile: &str,
    upstreams: &[Upstream],
    log_warnings: bool,
) -> AggregatedIndexes {
    let mut index: HashMap<String, (usize, String)> = HashMap::new();
    let mut blocked: HashMap<String, String> = HashMap::new();
    let mut exposed_tools: Vec<Value> = Vec::new();
    let mut resources: Vec<Value> = Vec::new();
    let mut resource_index: HashMap<String, (usize, String)> = HashMap::new();
    let mut resource_templates: Vec<Value> = Vec::new();
    let mut prompts: Vec<Value> = Vec::new();
    let mut prompt_index: HashMap<String, (usize, String)> = HashMap::new();
    let mut total_upstream_tools = 0usize;

    for (up_idx, up) in upstreams.iter().enumerate() {
        total_upstream_tools += up.tools.len();
        let mut write_tools_on_ro = Vec::new();
        for tool in &up.tools {
            let qualified = format!("{}__{}", up.name, tool.name);
            if index.contains_key(&qualified) {
                if log_warnings {
                    core::emit_alert(
                        "hub_duplicate_tool",
                        json!({
                            "server": up.name,
                            "tool": qualified,
                        }),
                    );
                }
                continue;
            }
            let is_ro = mcp::tool_is_read_only(&tool.name, tool.annotations.as_ref());
            if !is_ro {
                if up.read_only {
                    write_tools_on_ro.push(tool.name.clone());
                }
                if profile == "gate" {
                    blocked.insert(
                        qualified,
                        format!("write tool {:?} is not exposed to gate sessions", tool.name),
                    );
                    continue;
                }
            }
            index.insert(qualified.clone(), (up_idx, tool.name.clone()));
            let desc = match tool.description {
                Some(ref d) if !d.trim().is_empty() => format!("[{}] {}", up.name, d.trim()),
                _ => format!("[{}]", up.name),
            };
            let mut t_json = json!({
                "name": qualified,
                "description": desc,
                "inputSchema": tool.input_schema,
            });
            if let Some(ref ann) = tool.annotations {
                if let Some(obj) = t_json.as_object_mut() {
                    obj.insert("annotations".to_string(), ann.clone());
                }
            }
            exposed_tools.push(t_json);
        }
        if !write_tools_on_ro.is_empty() && log_warnings {
            write_tools_on_ro.truncate(10);
            core::emit_alert(
                "read_only_server_has_write_tools",
                json!({
                    "server": up.name,
                    "tools": write_tools_on_ro,
                }),
            );
        }
        for res in &up.resources {
            let Some(uri) = res
                .get("uri")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if resource_index.contains_key(uri) {
                if log_warnings {
                    core::append_log(json!({
                        "kind": "hub",
                        "action": "duplicate_resource_uri",
                        "server": up.name,
                        "uri": uri,
                    }));
                }
                continue;
            }
            resource_index.insert(uri.to_string(), (up_idx, uri.to_string()));
            resources.push(res.clone());
        }
        resource_templates.extend(up.resource_templates.iter().cloned());
        for prompt in &up.prompts {
            let Some(pname) = prompt
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let qualified = format!("{}__{}", up.name, pname);
            if prompt_index.contains_key(&qualified) {
                continue;
            }
            let mut obj = prompt.as_object().cloned().unwrap_or_default();
            obj.insert("name".to_string(), json!(qualified));
            prompt_index.insert(qualified, (up_idx, pname.to_string()));
            prompts.push(Value::Object(obj));
        }
    }
    AggregatedIndexes {
        index,
        blocked,
        exposed_tools,
        resources,
        resource_index,
        resource_templates,
        prompts,
        prompt_index,
        total_upstream_tools,
    }
}

impl HubCatalog {
    fn rebuild_indexes(&mut self, profile: &str) {
        let aggregated = aggregate_indexes(profile, &self.upstreams, false);
        self.index = aggregated.index;
        self.blocked = aggregated.blocked;
        self.exposed_tools = aggregated.exposed_tools;
        self.resources = aggregated.resources;
        self.resource_index = aggregated.resource_index;
        self.resource_templates = aggregated.resource_templates;
        self.prompts = aggregated.prompts;
        self.prompt_index = aggregated.prompt_index;
    }
}

pub(crate) fn is_connection_error(err: &str) -> bool {
    let lower = err.to_lowercase();
    lower.contains("process exited")
        || lower.contains("stdin closed")
        || lower.contains("stdin poisoned")
        || lower.contains("write to mcp failed")
        || lower.contains("http mcp request failed")
        || lower.contains("broker upstream http request failed")
        || lower.contains("credential broker")
        || lower.contains("connection")
}

fn reconnect_upstream(up: &mut Upstream, profile: &str) -> Result<(), String> {
    let role = if profile == "agent" {
        crate::broker::BrokerRole::Agent
    } else {
        crate::broker::BrokerRole::ReadOnly
    };
    let sess = match McpSession::connect_with_role(&up.spec, up.connect_timeout, role) {
        Ok(sess) => sess,
        Err(err) => {
            core::append_log(json!({
                "kind": "hub",
                "action": "upstream_reconnect_failed",
                "server": up.name,
                "error": core::truncate_head_chars(&err, 200),
            }));
            return Err(err);
        }
    };
    let capabilities = sess.capabilities();
    let tools = sess.list_tools(up.connect_timeout)?;
    let (resources, resource_templates, prompts) =
        load_upstream_capabilities(&sess, &capabilities, up.connect_timeout, &up.name);
    up.session = sess;
    up.capabilities = capabilities;
    up.tools = tools;
    up.resources = resources;
    up.resource_templates = resource_templates;
    up.prompts = prompts;
    core::append_log(json!({
        "kind": "hub",
        "action": "upstream_reconnected",
        "server": up.name,
        "tools": up.tools.len(),
        "resources": up.resources.len(),
        "prompts": up.prompts.len(),
    }));
    Ok(())
}

fn invoke_upstream<F>(
    cat: &mut HubCatalog,
    profile: &str,
    up_idx: usize,
    timeout: Duration,
    call: F,
) -> Result<Value, String>
where
    F: Fn(&McpSession, Duration) -> Result<Value, String>,
{
    let first = call(&cat.upstreams[up_idx].session, timeout);
    match first {
        Ok(v) => Ok(v),
        Err(err) if is_connection_error(&err) => {
            reconnect_upstream(&mut cat.upstreams[up_idx], profile)?;
            cat.rebuild_indexes(profile);
            call(&cat.upstreams[up_idx].session, timeout)
        }
        Err(err) => Err(err),
    }
}

fn upstream_matches_resource_template(up: &Upstream, uri: &str) -> bool {
    up.resource_templates.iter().any(|tpl| {
        let Some(raw) = tpl.get("uriTemplate").and_then(Value::as_str) else {
            return false;
        };
        let prefix = raw.split('{').next().unwrap_or("");
        !prefix.is_empty() && uri.starts_with(prefix)
    })
}

fn ensure_catalog<'a>(
    slot: &'a mut Option<HubCatalog>,
    rx: Option<&mpsc::Receiver<HubCatalog>>,
) -> &'a mut HubCatalog {
    if slot.is_none() {
        let catalog = rx.and_then(|r| r.recv().ok()).unwrap_or_default();
        *slot = Some(catalog);
    }
    slot.as_mut().expect("catalog initialized")
}

pub fn preflight_required_servers(reqs: &[String], profile: &str) -> Value {
    let unique = normalize_server_list(Some(reqs));
    let default_connect =
        Duration::from_secs_f64(core::env_float("OKRON_HUB_CONNECT_TIMEOUT", 10.0).max(0.2));
    let role = if profile == "agent" {
        crate::broker::BrokerRole::Agent
    } else {
        crate::broker::BrokerRole::ReadOnly
    };
    let mut checked = Vec::new();
    let mut failed = Vec::new();
    for name in &unique {
        let spec = match mcp::load(name) {
            Ok(s) => s,
            Err(err) => {
                failed.push(json!({
                    "server": name,
                    "error": core::truncate_head_chars(&http_mcp::sanitize_error_text(&err, None), 180),
                }));
                continue;
            }
        };
        if !spec.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            failed.push(json!({"server": name, "error": "server is disabled"}));
            continue;
        }
        let ro = spec
            .get("read_only")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if profile == "gate" && !ro {
            failed.push(json!({
                "server": name,
                "error": "read-write server is not allowed in gate profile",
            }));
            continue;
        }
        let timeout = spec
            .get("connect_timeout")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.1)
            .map(Duration::from_secs_f64)
            .unwrap_or(default_connect);
        let outcome = (|| -> Result<(), String> {
            let sess = McpSession::connect_with_role(&spec, timeout, role.clone())?;
            let _ = sess.list_tools(timeout)?;
            Ok(())
        })();
        match outcome {
            Ok(()) => checked.push(name.clone()),
            Err(err) => failed.push(json!({
                "server": name,
                "error": sanitize_upstream_error(&spec, &err),
            })),
        }
    }
    json!({
        "ok": failed.is_empty(),
        "required": unique,
        "checked": checked,
        "failed": failed,
    })
}

pub fn probe_server(name: &str, timeout_s: Option<f64>) -> Result<Value, String> {
    let spec = mcp::load(name)?;
    let timeout = Duration::from_secs_f64(timeout_s.unwrap_or(3.0).clamp(0.2, 60.0));
    let sess = McpSession::connect(&spec, timeout)?;
    let capabilities = sess.capabilities();
    let tools = sess.list_tools(timeout)?;
    let (resources, resource_templates, prompts) =
        load_upstream_capabilities(&sess, &capabilities, timeout, name);
    Ok(json!({
        "name": name,
        "tools": tools.len(),
        "resources": resources.len(),
        "resource_templates": resource_templates.len(),
        "prompts": prompts.len(),
        "capabilities": capabilities,
    }))
}

struct HubSignalGuard {
    old_int: libc::sigaction,
    old_term: libc::sigaction,
}

impl HubSignalGuard {
    fn install() -> Self {
        HUB_STOP.store(false, Ordering::SeqCst);
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handle_hub_stop_signal as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = 0;
            let mut old_int: libc::sigaction = std::mem::zeroed();
            let mut old_term: libc::sigaction = std::mem::zeroed();
            libc::sigaction(libc::SIGINT, &sa, &mut old_int);
            libc::sigaction(libc::SIGTERM, &sa, &mut old_term);
            Self { old_int, old_term }
        }
    }
}

impl Drop for HubSignalGuard {
    fn drop(&mut self) {
        unsafe {
            libc::sigaction(libc::SIGINT, &self.old_int, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &self.old_term, std::ptr::null_mut());
        }
    }
}

pub fn serve(profile: &str) -> i32 {
    serve_with_options(profile, None, None)
}

pub fn serve_with_options(
    profile: &str,
    servers: Option<&[String]>,
    require: Option<&[String]>,
) -> i32 {
    let connect_timeout =
        Duration::from_secs_f64(core::env_float("OKRON_HUB_CONNECT_TIMEOUT", 10.0).max(0.2));
    let call_timeout =
        Duration::from_secs_f64(core::env_float("OKRON_HUB_CALL_TIMEOUT", 120.0).max(0.5));
    let max_parallel = core::env_int("OKRON_HUB_PARALLEL", 8).max(1) as usize;
    let servers_opt = servers.map(|_| normalize_server_list(servers));
    let require_list = normalize_server_list(require);
    let _sig_guard = HubSignalGuard::install();

    let shutting_down = Arc::new(AtomicBool::new(false));
    let (mut catalog, catalog_rx): (Option<HubCatalog>, Option<mpsc::Receiver<HubCatalog>>) =
        if !require_list.is_empty() {
            let built = build_catalog(
                profile,
                servers_opt.as_deref(),
                &require_list,
                connect_timeout,
                call_timeout,
                max_parallel,
            );
            let missing_req: Vec<Value> = require_list
                .iter()
                .filter_map(|name| {
                    built
                        .failed_upstreams
                        .get(name)
                        .map(|err| json!({"server": name, "error": err}))
                })
                .collect();
            if !missing_req.is_empty() {
                core::emit_alert(
                    "mcp_required_unavailable",
                    json!({
                        "phase": "hub_start",
                        "profile": profile,
                        "failed": missing_req,
                    }),
                );
                for item in &missing_req {
                    let srv = item.get("server").and_then(Value::as_str).unwrap_or("?");
                    let err = item
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("unavailable");
                    eprintln!("okron: required MCP server {srv:?} unavailable: {err}");
                }
                drop(built);
                return 1;
            }
            (Some(built), None)
        } else {
            // 上游发现放到后台线程：若主循环先 EOF/SIGTERM 退出，shutdown_flag 确保后台线程完成即刻回收全部子进程。
            let (tx, rx) = mpsc::channel::<HubCatalog>();
            let shutting_down_bg = shutting_down.clone();
            let init_profile = profile.to_string();
            let init_servers = servers_opt.clone();
            let init_require = require_list.clone();
            thread::Builder::new()
                .name("okron-hub-init".to_string())
                .spawn(move || {
                    let built = build_catalog(
                        &init_profile,
                        init_servers.as_deref(),
                        &init_require,
                        connect_timeout,
                        call_timeout,
                        max_parallel,
                    );
                    if shutting_down_bg.load(Ordering::SeqCst) {
                        drop(built);
                        return;
                    }
                    let _ = tx.send(built);
                })
                .ok();
            (None, Some(rx))
        };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out_lock = stdout.lock();
    let mut stdin_reader = BufReader::new(stdin.lock());

    loop {
        if HUB_STOP.load(Ordering::SeqCst) {
            break;
        }
        let line =
            match crate::process::read_bounded_line(&mut stdin_reader, MAX_STDIO_MCP_LINE_BYTES) {
                Ok(Some(l)) => l,
                Ok(None) => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            continue;
        };
        let Some(req_id) = msg.get("id").cloned() else {
            // Notification (e.g. notifications/initialized)
            continue;
        };
        let params = msg.get("params").and_then(Value::as_object);

        let reply = match method {
            "initialize" => {
                let requested_ver = params
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("2025-03-26");
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": requested_ver,
                        "capabilities": {
                            "tools": {"listChanged": false},
                            "resources": {"subscribe": false, "listChanged": false},
                            "prompts": {"listChanged": false},
                        },
                        "serverInfo": {"name": "okron-hub", "version": env!("CARGO_PKG_VERSION")},
                    }
                })
            }
            "ping" => json!({"jsonrpc": "2.0", "id": req_id, "result": {}}),
            "tools/list" => {
                let cat = ensure_catalog(&mut catalog, catalog_rx.as_ref());
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"tools": cat.exposed_tools.clone()},
                })
            }
            "tools/call" => {
                let cat = ensure_catalog(&mut catalog, catalog_rx.as_ref());
                let tool_name = params
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let empty_args = Map::new();
                let args = params
                    .and_then(|p| p.get("arguments"))
                    .and_then(Value::as_object)
                    .unwrap_or(&empty_args);

                let call_result = if let Some(reason) = cat.blocked.get(tool_name) {
                    json!({
                        "content": [{"type": "text", "text": format!("refused: {reason}")}],
                        "isError": true,
                    })
                } else if let Some((up_idx, real_name)) = cat.index.get(tool_name).cloned() {
                    let up_name = cat.upstreams[up_idx].name.clone();
                    let timeout = cat.upstreams[up_idx].call_timeout;
                    let first = cat.upstreams[up_idx]
                        .session
                        .call_tool(&real_name, args, timeout);
                    let outcome = match first {
                        Ok(res) => Ok(res),
                        Err(err) if is_connection_error(&err) => {
                            match reconnect_upstream(&mut cat.upstreams[up_idx], profile) {
                                Ok(()) => {
                                    cat.rebuild_indexes(profile);
                                    if let Some(reason) = cat.blocked.get(tool_name) {
                                        Err(format!("refused: {reason}"))
                                    } else if let Some((new_idx, new_name)) =
                                        cat.index.get(tool_name).cloned()
                                    {
                                        let new_timeout = cat.upstreams[new_idx].call_timeout;
                                        cat.upstreams[new_idx].session.call_tool(
                                            &new_name,
                                            args,
                                            new_timeout,
                                        )
                                    } else {
                                        Err(format!(
                                            "tool {tool_name:?} no longer available after reconnect"
                                        ))
                                    }
                                }
                                Err(reconn_err) => Err(reconn_err),
                            }
                        }
                        Err(err) => Err(err),
                    };
                    match outcome {
                        Ok(res) => res,
                        Err(err) if err == "timeout" => json!({
                            "content": [{"type": "text", "text": format!("upstream {up_name} timed out")}],
                            "isError": true,
                        }),
                        Err(err) => json!({
                            "content": [{"type": "text", "text": err}],
                            "isError": true,
                        }),
                    }
                } else if let Some((srv, _)) = tool_name
                    .split_once("__")
                    .filter(|(s, _)| cat.failed_upstreams.contains_key(*s))
                {
                    let reason = cat
                        .failed_upstreams
                        .get(srv)
                        .map(String::as_str)
                        .unwrap_or("unavailable");
                    json!({
                        "content": [{
                            "type": "text",
                            "text": format!("upstream {srv:?} unavailable (degraded): {reason}")
                        }],
                        "isError": true,
                    })
                } else {
                    let mut avail: Vec<&str> = cat.index.keys().map(String::as_str).collect();
                    avail.sort_unstable();
                    avail.truncate(5);
                    json!({
                        "content": [{
                            "type": "text",
                            "text": format!("unknown tool {tool_name:?} (available: {}...)", avail.join(", "))
                        }],
                        "isError": true,
                    })
                };
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": call_result,
                })
            }
            "resources/list" => {
                let cat = ensure_catalog(&mut catalog, catalog_rx.as_ref());
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"resources": cat.resources.clone()},
                })
            }
            "resources/templates/list" => {
                let cat = ensure_catalog(&mut catalog, catalog_rx.as_ref());
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"resourceTemplates": cat.resource_templates.clone()},
                })
            }
            "resources/read" => {
                let uri = params
                    .and_then(|p| p.get("uri"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if uri.is_empty() {
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {"code": -32602, "message": "resources/read requires params.uri"},
                    })
                } else {
                    let cat = ensure_catalog(&mut catalog, catalog_rx.as_ref());
                    let mut outcome: Option<Result<Value, String>> = None;
                    if let Some((idx, original)) = cat.resource_index.get(uri).cloned() {
                        let timeout = cat.upstreams[idx].call_timeout;
                        outcome = Some(invoke_upstream(
                            cat,
                            profile,
                            idx,
                            timeout,
                            |sess, timeout| sess.read_resource(&original, timeout),
                        ));
                    } else {
                        let candidates: Vec<usize> = cat
                            .upstreams
                            .iter()
                            .enumerate()
                            .filter(|(_, up)| {
                                up.capabilities.get("resources").is_some()
                                    && upstream_matches_resource_template(up, uri)
                            })
                            .map(|(idx, _)| idx)
                            .collect();
                        for idx in candidates {
                            let timeout = cat.upstreams[idx].call_timeout;
                            if let Ok(value) =
                                invoke_upstream(cat, profile, idx, timeout, |sess, timeout| {
                                    sess.read_resource(uri, timeout)
                                })
                            {
                                outcome = Some(Ok(value));
                                break;
                            }
                        }
                    }
                    match outcome {
                        Some(Ok(value)) => json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": value,
                        }),
                        Some(Err(err)) => json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {"code": -32000, "message": err},
                        }),
                        None => json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {"code": -32002, "message": format!("unknown resource uri {uri:?}")},
                        }),
                    }
                }
            }
            "prompts/list" => {
                let cat = ensure_catalog(&mut catalog, catalog_rx.as_ref());
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"prompts": cat.prompts.clone()},
                })
            }
            "prompts/get" => {
                let pname = params
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if pname.is_empty() {
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {"code": -32602, "message": "prompts/get requires params.name"},
                    })
                } else {
                    let cat = ensure_catalog(&mut catalog, catalog_rx.as_ref());
                    if let Some((idx, original)) = cat.prompt_index.get(pname).cloned() {
                        let arguments = params.and_then(|p| p.get("arguments")).cloned();
                        let timeout = cat.upstreams[idx].call_timeout;
                        match invoke_upstream(cat, profile, idx, timeout, |sess, timeout| {
                            sess.get_prompt(&original, arguments.clone(), timeout)
                        }) {
                            Ok(value) => json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": value,
                            }),
                            Err(err) => json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "error": {"code": -32000, "message": err},
                            }),
                        }
                    } else if let Some((srv, _)) = pname
                        .split_once("__")
                        .filter(|(s, _)| cat.failed_upstreams.contains_key(*s))
                    {
                        let reason = cat
                            .failed_upstreams
                            .get(srv)
                            .map(String::as_str)
                            .unwrap_or("unavailable");
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {
                                "code": -32000,
                                "message": format!("upstream {srv:?} unavailable (degraded): {reason}")
                            },
                        })
                    } else {
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {"code": -32602, "message": format!("unknown prompt {pname:?}")},
                        })
                    }
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32601, "message": format!("Method not found: {method}")},
            }),
        };

        if let Ok(text) = serde_json::to_string(&reply) {
            if writeln!(out_lock, "{text}").is_err() || out_lock.flush().is_err() {
                break;
            }
        }
    }

    shutting_down.store(true, Ordering::SeqCst);
    drop(catalog);
    if let Some(rx) = catalog_rx {
        while let Ok(late) = rx.try_recv() {
            drop(late);
        }
    }
    0
}
