//! 单二进制内置 MCP Hub 与客户端：支持 `stdio` 与 Streamable `http` 上游、凭据注入、命名空间聚合与故障隔离。

use crate::{core, mcp};
use reqwest::blocking::Client as HttpClient;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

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
            core::append_log(json!({
                "kind": "alert",
                "code": "secrets_bad_shape",
                "server": server,
                "error": format!("{label} is {}", core::json_type_name(v)),
            }));
            None
        }
    }
}

fn warn_permissions(path: &Path, server: &str) {
    if let Ok(meta) = fs::metadata(path) {
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            core::append_log(json!({
                "kind": "alert",
                "code": "secrets_permissions",
                "server": server,
                "message": format!("{} is 0o{:o}, should be 0o600", path.display(), mode),
            }));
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
        core::append_log(json!({
            "kind": "alert",
            "code": "secrets_unreadable",
            "server": name,
        }));
        return MergedSecrets {
            env: env_out,
            headers: hdr_out,
        };
    };
    let Some(obj) = data.as_object() else {
        core::append_log(json!({
            "kind": "alert",
            "code": "secrets_bad_shape",
            "server": name,
            "error": core::json_type_name(&data),
        }));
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
    Http(HttpMcpClient),
}

type PendingMap = HashMap<i64, mpsc::Sender<Result<Value, String>>>;
type ConnectItem = (
    usize,
    String,
    Result<(McpSession, Vec<ToolDef>), String>,
    bool,
    Duration,
);

pub struct StdioMcpClient {
    child: Child,
    stdin: Mutex<Option<ChildStdin>>,
    pending: Arc<Mutex<PendingMap>>,
    next_id: AtomicI64,
}

impl StdioMcpClient {
    fn connect(
        command: &str,
        args: &[String],
        env_extra: &HashMap<String, String>,
        timeout: Duration,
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
        let stdin = Mutex::new(child.stdin.take());
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "MCP stdout unavailable".to_string())?;
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = pending.clone();

        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line_res in reader.lines() {
                let Ok(line) = line_res else { break };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if msg.contains_key("method") {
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

        let client = Self {
            child,
            stdin,
            pending,
            next_id: AtomicI64::new(1),
        };
        client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "okron", "version": env!("CARGO_PKG_VERSION")},
            }),
            timeout,
        )?;
        let _ = client.notify("notifications/initialized", json!({}));
        Ok(client)
    }

    fn write_msg(&self, msg: &Value) -> Result<(), String> {
        let mut bytes = serde_json::to_vec(msg).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| "stdin poisoned".to_string())?;
        let Some(ref mut pipe) = *guard else {
            return Err("MCP stdin closed".to_string());
        };
        pipe.write_all(&bytes)
            .and_then(|_| pipe.flush())
            .map_err(|e| format!("write to MCP failed: {e}"))
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write_msg(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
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
        if matches!(self.child.try_wait(), Ok(None)) {
            unsafe {
                libc::killpg(pgid, libc::SIGTERM);
            }
            thread::sleep(Duration::from_millis(40));
            if matches!(self.child.try_wait(), Ok(None)) {
                unsafe {
                    libc::killpg(pgid, libc::SIGKILL);
                }
            }
        }
        let _ = self.child.wait();
    }
}

impl Drop for StdioMcpClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub struct HttpMcpClient {
    url: String,
    client: HttpClient,
    headers: HeaderMap,
    session_id: Mutex<Option<String>>,
    next_id: AtomicI64,
}

impl HttpMcpClient {
    fn connect(
        url: &str,
        raw_headers: &HashMap<String, String>,
        timeout: Duration,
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
        let client = HttpClient::builder()
            .build()
            .map_err(|e| format!("http client build failed: {e}"))?;
        let http = Self {
            url: url.to_string(),
            client,
            headers,
            session_id: Mutex::new(None),
            next_id: AtomicI64::new(1),
        };
        http.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "okron", "version": env!("CARGO_PKG_VERSION")},
            }),
            timeout,
        )?;
        let _ = http.notify("notifications/initialized", timeout);
        Ok(http)
    }

    fn notify(&self, method: &str, timeout: Duration) -> Result<(), String> {
        let mut req = self
            .client
            .post(&self.url)
            .headers(self.headers.clone())
            .timeout(timeout)
            .json(&json!({"jsonrpc": "2.0", "method": method}));
        if let Ok(guard) = self.session_id.lock() {
            if let Some(ref sid) = *guard {
                req = req.header("Mcp-Session-Id", sid);
            }
        }
        let _ = req.send();
        Ok(())
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut req = self
            .client
            .post(&self.url)
            .headers(self.headers.clone())
            .timeout(timeout)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }));
        if let Ok(guard) = self.session_id.lock() {
            if let Some(ref sid) = *guard {
                req = req.header("Mcp-Session-Id", sid);
            }
        }
        let resp = req.send().map_err(|e| {
            if e.is_timeout() {
                "timeout".to_string()
            } else {
                format!("HTTP MCP request failed: {e}")
            }
        })?;
        if !resp.status().is_success() {
            return Err(format!("HTTP MCP returned status {}", resp.status()));
        }
        if let Some(sid_hdr) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            if let Ok(mut guard) = self.session_id.lock() {
                *guard = Some(sid_hdr.to_string());
            }
        }
        let ctype = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();
        let text = resp.text().map_err(|e| {
            if e.is_timeout() {
                "timeout".to_string()
            } else {
                format!("HTTP body read failed: {e}")
            }
        })?;

        let msg_val: Value = if ctype.contains("text/event-stream") {
            let mut matched = None;
            for line in text.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    let payload = data.trim();
                    if payload.is_empty() || payload == "[DONE]" {
                        continue;
                    }
                    if let Ok(v) = serde_json::from_str::<Value>(payload) {
                        if v.get("id").and_then(Value::as_i64) == Some(id) {
                            matched = Some(v);
                            break;
                        }
                    }
                }
            }
            matched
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
            core::append_log(json!({
                "kind": "alert",
                "code": "mcp_transport_removed",
                "server": sname,
                "transport": transport,
            }));
            return Err(format!(
                "transport {transport:?} was removed (HTTP+SSE deprecated 2025-03-26); re-add this server with --transport http"
            ));
        }
        let merged = merge_secrets(spec);
        if transport == "stdio" {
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
            )?))
        } else {
            let url = spec.get("url").and_then(Value::as_str).unwrap_or("");
            Ok(Self::Http(HttpMcpClient::connect(
                url,
                &merged.headers,
                timeout,
            )?))
        }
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
            Self::Http(h) => h.request("tools/call", params, timeout),
        }
    }
}

// ------------------------------------------------------------------ MCP Hub (stdio Server)

struct Upstream {
    name: String,
    session: McpSession,
    tools: Vec<ToolDef>,
    read_only: bool,
    call_timeout: Duration,
}

#[derive(Default)]
struct HubCatalog {
    upstreams: Vec<Upstream>,
    index: HashMap<String, (usize, String)>,
    blocked: HashMap<String, String>,
    exposed_tools: Vec<Value>,
}

fn build_catalog(
    profile: &str,
    default_connect_timeout: Duration,
    default_call_timeout: Duration,
    max_parallel: usize,
) -> HubCatalog {
    let specs: Vec<Map<String, Value>> = mcp::load_all(true)
        .into_iter()
        .filter(|s| {
            profile != "gate" || s.get("read_only").and_then(Value::as_bool).unwrap_or(true)
        })
        .collect();

    let mut upstreams: Vec<Upstream> = Vec::new();
    let mut failed_names: Vec<String> = Vec::new();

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
                let connected = McpSession::connect(&spec, connect_timeout).and_then(|sess| {
                    let tools = sess.list_tools(connect_timeout)?;
                    Ok((sess, tools))
                });
                if let Ok(mut out) = res_vec.lock() {
                    out.push((idx, sname, connected, ro, call_timeout));
                }
            }));
        }
        for h in handles {
            let _ = h.join();
        }
        if let Ok(mut collected) = results.lock() {
            collected.sort_by_key(|x| x.0);
            for (_, sname, res, ro, call_timeout) in collected.drain(..) {
                match res {
                    Ok((session, tools)) => {
                        upstreams.push(Upstream {
                            name: sname,
                            session,
                            tools,
                            read_only: ro,
                            call_timeout,
                        });
                    }
                    Err(err) => {
                        core::append_log(json!({
                            "kind": "hub",
                            "action": "upstream_failed",
                            "server": sname,
                            "error": core::truncate_head_chars(&err, 200),
                        }));
                        failed_names.push(sname);
                    }
                }
            }
        };
    }

    let mut index: HashMap<String, (usize, String)> = HashMap::new();
    let mut blocked: HashMap<String, String> = HashMap::new();
    let mut exposed_tools: Vec<Value> = Vec::new();
    let mut total_upstream_tools = 0usize;

    for (up_idx, up) in upstreams.iter().enumerate() {
        total_upstream_tools += up.tools.len();
        let mut write_tools_on_ro = Vec::new();
        for tool in &up.tools {
            let qualified = format!("{}__{}", up.name, tool.name);
            if index.contains_key(&qualified) {
                core::append_log(json!({
                    "kind": "alert",
                    "code": "hub_duplicate_tool",
                    "server": up.name,
                    "tool": qualified,
                }));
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
        if !write_tools_on_ro.is_empty() {
            write_tools_on_ro.truncate(10);
            core::append_log(json!({
                "kind": "alert",
                "code": "read_only_server_has_write_tools",
                "server": up.name,
                "tools": write_tools_on_ro,
            }));
        }
    }

    let upstream_names: Vec<&str> = upstreams.iter().map(|u| u.name.as_str()).collect();
    core::append_log(json!({
        "kind": "hub",
        "action": "serve_start",
        "profile": profile,
        "upstreams": upstream_names,
        "tools": total_upstream_tools,
        "failed": failed_names,
    }));

    HubCatalog {
        upstreams,
        index,
        blocked,
        exposed_tools,
    }
}

fn ensure_catalog<'a>(
    slot: &'a mut Option<HubCatalog>,
    rx: &mpsc::Receiver<HubCatalog>,
) -> &'a HubCatalog {
    if slot.is_none() {
        let catalog = rx.recv().unwrap_or_default();
        *slot = Some(catalog);
    }
    slot.as_ref().expect("catalog initialized")
}

pub fn serve(profile: &str) -> i32 {
    let connect_timeout =
        Duration::from_secs_f64(core::env_float("OKRON_HUB_CONNECT_TIMEOUT", 10.0).max(0.2));
    let call_timeout =
        Duration::from_secs_f64(core::env_float("OKRON_HUB_CALL_TIMEOUT", 120.0).max(0.5));
    let max_parallel = core::env_int("OKRON_HUB_PARALLEL", 8).max(1) as usize;

    // 上游发现放到后台线程：MCP initialize / ping 立即响应，不再被慢启动的
    // stdio/HTTP 上游阻塞；tools/list 与 tools/call 在首次需要时等待目录就绪。
    let (catalog_tx, catalog_rx) = mpsc::channel::<HubCatalog>();
    let init_profile = profile.to_string();
    thread::Builder::new()
        .name("okron-hub-init".to_string())
        .spawn(move || {
            let catalog = build_catalog(&init_profile, connect_timeout, call_timeout, max_parallel);
            let _ = catalog_tx.send(catalog);
        })
        .ok();
    let mut catalog: Option<HubCatalog> = None;

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out_lock = stdout.lock();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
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
                        "capabilities": {"tools": {"listChanged": false}},
                        "serverInfo": {"name": "okron-hub", "version": env!("CARGO_PKG_VERSION")},
                    }
                })
            }
            "ping" => json!({"jsonrpc": "2.0", "id": req_id, "result": {}}),
            "tools/list" => {
                let cat = ensure_catalog(&mut catalog, &catalog_rx);
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"tools": cat.exposed_tools.clone()},
                })
            }
            "tools/call" => {
                let cat = ensure_catalog(&mut catalog, &catalog_rx);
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
                } else if let Some((up_idx, real_name)) = cat.index.get(tool_name) {
                    let up = &cat.upstreams[*up_idx];
                    match up.session.call_tool(real_name, args, up.call_timeout) {
                        Ok(res) => res,
                        Err(err) if err == "timeout" => json!({
                            "content": [{"type": "text", "text": format!("upstream {} timed out", up.name)}],
                            "isError": true,
                        }),
                        Err(err) => json!({
                            "content": [{"type": "text", "text": err}],
                            "isError": true,
                        }),
                    }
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

    drop(catalog);
    0
}
