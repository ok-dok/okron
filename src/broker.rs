//! 本地凭据 Broker（MVP）：Unix socket 上代理 HTTP MCP 请求，由 Broker 注入 secrets/OAuth，
//! 客户端不接触原始凭据且 Broker 只允许访问 `mcp` 注册表中已配置的上游 URL。

use crate::{core, hub, mcp, oauth};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::redirect::Policy;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

static STOP: AtomicBool = AtomicBool::new(false);
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

struct ActiveConnGuard(Arc<AtomicUsize>);
impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone)]
pub enum BrokerRole {
    ReadOnly,
    Agent,
    WriteGrant(String),
}

pub fn broker_token_path() -> PathBuf {
    core::home().join("internal").join("broker.token")
}

pub fn grant_path(grant_id: &str) -> PathBuf {
    core::home()
        .join("internal")
        .join("grants")
        .join(format!("{grant_id}.json"))
}

pub fn is_valid_grant_format(tok: &str) -> bool {
    tok.len() == 64
        && tok
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_private_file(path: &Path) -> Option<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let mut buf = String::new();
    Read::take(&mut file, 4096).read_to_string(&mut buf).ok()?;
    Some(buf)
}

pub fn read_broker_agent_token() -> Option<String> {
    let tok = read_private_file(&broker_token_path())?.trim().to_string();
    if is_valid_grant_format(&tok) {
        Some(tok)
    } else {
        None
    }
}

pub fn verify_write_grant(tok: &str) -> bool {
    if !is_valid_grant_format(tok) {
        return false;
    }
    let Some(text) = read_private_file(&grant_path(tok)) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    val.get("expires_at")
        .and_then(Value::as_f64)
        .is_some_and(|exp| exp > core::now_epoch_f64())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

type ToolAnnCache = HashMap<String, HashMap<String, Value>>;

fn tool_ann_cache() -> &'static Mutex<ToolAnnCache> {
    static CACHE: OnceLock<Mutex<ToolAnnCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_tools_list_annotations(server: &str, ctype: &str, body: &str) {
    let msg_val: Option<Value> = if ctype.to_ascii_lowercase().contains("text/event-stream") {
        body.lines().find_map(|line| {
            let data = line.trim_start().strip_prefix("data:")?.trim();
            if data.is_empty() || data == "[DONE]" {
                return None;
            }
            let v = serde_json::from_str::<Value>(data).ok()?;
            if v.get("method").is_none() {
                Some(v)
            } else {
                None
            }
        })
    } else {
        serde_json::from_str::<Value>(body).ok()
    };
    let Some(tools) = msg_val
        .as_ref()
        .and_then(|v| v.get("result"))
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
    else {
        return;
    };
    let mut map = HashMap::new();
    for tool in tools {
        if let Some(name) = tool.get("name").and_then(Value::as_str) {
            let ann = tool.get("annotations").cloned().unwrap_or(Value::Null);
            map.insert(name.to_string(), ann);
        }
    }
    if let Ok(mut guard) = tool_ann_cache().lock() {
        guard.insert(server.to_string(), map);
    }
}

fn cached_tool_annotation(server: &str, tool_name: &str) -> Option<Value> {
    let guard = tool_ann_cache().lock().ok()?;
    let val = guard.get(server)?.get(tool_name)?.clone();
    if val.is_null() {
        None
    } else {
        Some(val)
    }
}

fn check_readonly_rpc_allowed(
    server: &str,
    spec: &Map<String, Value>,
    body: &str,
) -> Result<bool, String> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|e| format!("refused: invalid JSON-RPC payload ({e})"))?;
    let Some(obj) = parsed.as_object() else {
        return Err("refused: JSON-RPC payload must be a single object".to_string());
    };
    let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "initialize"
        | "ping"
        | "tools/list"
        | "resources/list"
        | "resources/templates/list"
        | "resources/read"
        | "prompts/list"
        | "prompts/get"
        | "notifications/initialized"
        | "notifications/cancelled" => Ok(method == "tools/list"),
        "tools/call" => {
            if !spec
                .get("read_only")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                return Err(format!(
                    "refused: server {server:?} is read-write and caller has no write grant"
                ));
            }
            let tool_name = obj
                .get("params")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if tool_name.is_empty() {
                return Err("refused: tools/call missing tool name".to_string());
            }
            let ann = cached_tool_annotation(server, tool_name);
            if !mcp::tool_is_read_only(tool_name, ann.as_ref()) {
                return Err(format!(
                    "refused: write tool {tool_name:?} is not permitted without write grant"
                ));
            }
            Ok(false)
        }
        other => Err(format!(
            "refused: RPC method {other:?} is not permitted without write grant"
        )),
    }
}

fn read_request_line_with_deadline(
    stream: &mut UnixStream,
    deadline: Instant,
) -> Result<String, String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            buf.truncate(pos);
            return String::from_utf8(buf)
                .map_err(|e| format!("invalid UTF-8 broker request: {e}"));
        }
        if buf.len() >= MAX_REQUEST_BYTES {
            return Err("broker request exceeds size limit".to_string());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err("broker request timed out".to_string());
        }
        let _ = stream.set_read_timeout(Some(deadline - now));
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(String::new()),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err)
                if err.kind() == std::io::ErrorKind::TimedOut
                    || err.kind() == std::io::ErrorKind::WouldBlock =>
            {
                return Err("broker request timed out".to_string());
            }
            Err(err) => return Err(format!("broker read failed: {err}")),
        }
    }
}

extern "C" fn handle_signal(_sig: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

pub fn default_socket_path() -> PathBuf {
    core::home().join("run").join("broker.sock")
}

#[derive(Debug)]
pub struct BrokerHttpResponse {
    pub status: u16,
    pub session_id: Option<String>,
    pub content_type: String,
    pub body: String,
}

fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let fd = stream.as_raw_fd();
    #[cfg(target_os = "macos")]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        let rc = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) };
        if rc == 0 {
            Some(uid as u32)
        } else {
            None
        }
    }
    #[cfg(target_os = "linux")]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                &mut cred as *mut libc::ucred as *mut libc::c_void,
                &mut len,
            )
        };
        if rc == 0 {
            Some(cred.uid)
        } else {
            None
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = fd;
        None
    }
}

fn handle_connection(mut stream: UnixStream) {
    if peer_uid(&stream) != Some(unsafe { libc::geteuid() as u32 }) {
        let _ = stream.write_all(b"{\"ok\":false,\"error\":\"peer uid mismatch\"}\n");
        return;
    }
    let _ = stream.set_write_timeout(Some(Duration::from_secs(135)));
    let line =
        match read_request_line_with_deadline(&mut stream, Instant::now() + REQUEST_READ_TIMEOUT) {
            Ok(l) => l,
            Err(err) => {
                let msg = json!({"ok": false, "error": err}).to_string();
                let _ = stream.write_all(msg.as_bytes());
                let _ = stream.write_all(b"\n");
                let _ = stream.flush();
                return;
            }
        };
    if line.trim().is_empty() {
        return;
    }
    let response = match serde_json::from_str::<Value>(line.trim()) {
        Ok(Value::Object(req)) => handle_request(&req),
        Ok(_) => json!({"ok": false, "error": "request must be a JSON object"}),
        Err(err) => json!({"ok": false, "error": format!("invalid JSON request: {err}")}),
    };
    let Ok(text) = serde_json::to_string(&response) else {
        return;
    };
    let _ = stream.write_all(text.as_bytes());
    let _ = stream.write_all(b"\n");
    let _ = stream.flush();
}

fn caller_has_write_auth(req: &Map<String, Value>) -> bool {
    if let Some(agent_tok) = req
        .get("agent_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if let Some(expected) = read_broker_agent_token() {
            if constant_time_eq(agent_tok.as_bytes(), expected.as_bytes()) {
                return true;
            }
        }
    }
    if let Some(grant_tok) = req
        .get("write_grant")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if verify_write_grant(grant_tok) {
            return true;
        }
    }
    false
}

fn handle_request(req: &Map<String, Value>) -> Value {
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "ping" => json!({"ok": true, "version": env!("CARGO_PKG_VERSION")}),
        "http_mcp" => {
            let Some(server) = req.get("server").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "http_mcp requires server"});
            };
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            let body = req.get("body").and_then(Value::as_str).unwrap_or("");
            let timeout_ms = req
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(120_000);
            let mut headers = Vec::new();
            if let Some(Value::Object(map)) = req.get("headers") {
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        headers.push((k.clone(), s.to_string()));
                    }
                }
            }
            let has_write_auth = caller_has_write_auth(req);
            let result =
                handle_http_mcp(server, method, &headers, body, timeout_ms, has_write_auth);
            core::append_log(json!({
                "kind": "broker",
                "action": "http_mcp",
                "server": server,
                "ok": result.is_ok(),
            }));
            match result {
                Ok(resp) => resp,
                Err(err) => json!({"ok": false, "error": err}),
            }
        }
        _ => json!({"ok": false, "error": format!("unknown broker op {op:?}")}),
    }
}

fn handle_http_mcp(
    server: &str,
    method: &str,
    req_headers: &[(String, String)],
    body: &str,
    timeout_ms: u64,
    has_write_auth: bool,
) -> Result<Value, String> {
    if method != "POST" {
        return Err(format!(
            "broker only supports POST http_mcp (got {method:?})"
        ));
    }
    let spec = mcp::load(server)?;
    if !spec.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
        return Err(format!("server {server:?} is disabled"));
    }
    if mcp::check_transport(&spec)? != "http" {
        return Err(format!("server {server:?} is not an HTTP MCP server"));
    }
    let is_tools_list = if !has_write_auth {
        check_readonly_rpc_allowed(server, &spec, body)?
    } else {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| {
                v.get("method")
                    .and_then(Value::as_str)
                    .map(|m| m == "tools/list")
            })
            .unwrap_or(false)
    };
    let url = spec
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("server {server:?} has no url"))?;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!(
            "server {server:?} url must start with http:// or https://"
        ));
    }

    let merged = hub::merge_secrets(&spec);
    let mut headers = HeaderMap::new();
    // 仅转发协议相关请求头；Authorization 等凭据头只能来自 Broker 的 secrets/OAuth 注入。
    const ALLOWED: [&str; 5] = [
        "content-type",
        "accept",
        "mcp-session-id",
        "mcp-protocol-version",
        "last-event-id",
    ];
    for (k, v) in req_headers {
        let lower = k.to_ascii_lowercase();
        if !ALLOWED.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }
    if !headers.contains_key(CONTENT_TYPE) {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    if !headers.contains_key(ACCEPT) {
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
    }
    for (k, v) in &merged.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }
    let has_auth = headers.contains_key(AUTHORIZATION);
    if !has_auth && spec.get("oauth").is_some_and(|v| !v.is_null()) {
        let token = oauth::bearer_token(server, &spec)?;
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| "invalid OAuth access token header value".to_string())?,
        );
    }

    let timeout = Duration::from_millis(timeout_ms.clamp(100, 130_000));
    let client = Client::builder()
        .timeout(timeout)
        .redirect(Policy::none())
        .build()
        .map_err(|e| format!("cannot build broker HTTP client: {e}"))?;
    let resp = client
        .post(url)
        .headers(headers.clone())
        .body(body.to_string())
        .send()
        .map_err(|e| {
            if e.is_timeout() {
                "timeout".to_string()
            } else {
                format!("broker upstream HTTP request failed: {e}")
            }
        })?;
    let status = resp.status().as_u16();
    let session_id = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let req_id = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("id").cloned());
    let text = if content_type
        .to_ascii_lowercase()
        .contains("text/event-stream")
    {
        let mut reader = BufReader::new(resp);
        let mut raw = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).map_err(|e| {
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock
                {
                    "timeout".to_string()
                } else {
                    format!("broker upstream SSE read failed: {e}")
                }
            })?;
            if n == 0 {
                break;
            }
            raw.push_str(&line);
            let Some(data) = line.trim_start().strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(method) = msg.get("method").and_then(Value::as_str) {
                if let Some(server_id) = msg.get("id").cloned() {
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    let reply = match hub::handle_sampling_request(method, &params) {
                        Ok(result) => {
                            json!({"jsonrpc": "2.0", "id": server_id, "result": result})
                        }
                        Err(err) => json!({
                            "jsonrpc": "2.0",
                            "id": server_id,
                            "error": {"code": -32601, "message": err}
                        }),
                    };
                    let mut reply_headers = headers.clone();
                    reply_headers
                        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                    if let Some(ref sid) = session_id {
                        if let Ok(val) = HeaderValue::from_str(sid) {
                            reply_headers.insert(HeaderName::from_static("mcp-session-id"), val);
                        }
                    }
                    let reply_req = client.post(url).headers(reply_headers).json(&reply);
                    let reply_resp = reply_req.send().map_err(|e| {
                        if e.is_timeout() {
                            "timeout sending broker sampling reply".to_string()
                        } else {
                            format!("broker sampling reply failed: {e}")
                        }
                    })?;
                    let reply_status = reply_resp.status().as_u16();
                    if !(200..300).contains(&reply_status) {
                        return Err(format!(
                            "broker sampling reply returned status {reply_status}"
                        ));
                    }
                }
                continue;
            }
            if req_id.is_some() && msg.get("id") == req_id.as_ref() {
                break;
            }
        }
        raw
    } else {
        resp.text()
            .map_err(|e| format!("broker upstream body read failed: {e}"))?
    };
    if is_tools_list && (200..300).contains(&status) {
        cache_tools_list_annotations(server, &content_type, &text);
    }
    Ok(json!({
        "ok": true,
        "status": status,
        "session_id": session_id,
        "content_type": content_type,
        "body": text,
    }))
}

fn send_request(socket: &Path, req: &Value, timeout: Duration) -> Result<Value, String> {
    let mut stream = UnixStream::connect(socket).map_err(|e| {
        format!(
            "cannot connect credential broker at {}: {e}",
            socket.display()
        )
    })?;
    if peer_uid(&stream) != Some(unsafe { libc::geteuid() as u32 }) {
        return Err("credential broker peer uid mismatch".to_string());
    }
    let wait = timeout.saturating_add(Duration::from_secs(5));
    let _ = stream.set_read_timeout(Some(wait));
    let _ = stream.set_write_timeout(Some(wait));
    let line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    stream
        .write_all(line.as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("broker write failed: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    let mut limited = Read::take(&mut reader, 64 * 1024 * 1024);
    limited
        .read_line(&mut response)
        .map_err(|e| format!("broker read failed: {e}"))?;
    if response.trim().is_empty() {
        return Err("credential broker closed connection without response".to_string());
    }
    serde_json::from_str(response.trim()).map_err(|e| format!("invalid broker response: {e}"))
}

pub fn ping(socket: &Path) -> Result<Value, String> {
    let resp = send_request(socket, &json!({"op": "ping"}), Duration::from_secs(5))?;
    if resp.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(resp
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("broker ping failed")
            .to_string());
    }
    Ok(resp)
}

pub fn http_mcp_request(
    socket: &Path,
    server: &str,
    method: &str,
    headers: &[(String, String)],
    body: &str,
    timeout: Duration,
    role: &BrokerRole,
) -> Result<BrokerHttpResponse, String> {
    let mut hdr_map = Map::new();
    for (k, v) in headers {
        hdr_map.insert(k.clone(), json!(v));
    }
    let timeout_ms = timeout.as_millis().min(130_000) as u64;
    let mut payload = json!({
        "op": "http_mcp",
        "server": server,
        "method": method,
        "headers": Value::Object(hdr_map),
        "body": body,
        "timeout_ms": timeout_ms,
    });
    if let Some(obj) = payload.as_object_mut() {
        match role {
            BrokerRole::ReadOnly => {}
            BrokerRole::Agent => {
                if let Some(tok) = read_broker_agent_token() {
                    obj.insert("agent_token".to_string(), json!(tok));
                }
            }
            BrokerRole::WriteGrant(tok) => {
                if !tok.is_empty() {
                    obj.insert("write_grant".to_string(), json!(tok));
                }
            }
        }
    }
    let resp = send_request(socket, &payload, timeout)?;
    if resp.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(resp
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("credential broker request failed")
            .to_string());
    }
    Ok(BrokerHttpResponse {
        status: resp.get("status").and_then(Value::as_u64).unwrap_or(502) as u16,
        session_id: resp
            .get("session_id")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        content_type: resp
            .get("content_type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        body: resp
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

fn install_signal_handlers() {
    STOP.store(false, Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_signal as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
}

pub fn serve(socket: &Path) -> Result<(), String> {
    let _ = core::ensure_dirs();
    let Some(lock_path) = core::acquire_lock("broker", 86_400.0) else {
        return Err(format!(
            "credential broker already running for {}",
            core::home().display()
        ));
    };
    let result = serve_inner(socket);
    core::release_lock(Some(&lock_path));
    result
}

fn serve_inner(socket: &Path) -> Result<(), String> {
    if let Some(parent) = socket.parent() {
        let existed = parent.exists();
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create broker socket directory: {e}"))?;
        if !existed {
            // 私有目录避免 socket chmod 完成前的极短可访问窗口。
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    if let Ok(meta) = fs::symlink_metadata(socket) {
        if !meta.file_type().is_socket() {
            return Err(format!(
                "refusing to remove non-socket path at broker socket {}",
                socket.display()
            ));
        }
        if UnixStream::connect(socket).is_ok() {
            return Err(format!(
                "credential broker already running on {}",
                socket.display()
            ));
        }
        let _ = fs::remove_file(socket);
    }
    let old_umask = unsafe { libc::umask(0o077) };
    let bind_res = UnixListener::bind(socket);
    unsafe {
        libc::umask(old_umask);
    }
    let listener =
        bind_res.map_err(|e| format!("cannot bind broker socket {}: {e}", socket.display()))?;
    let _ = fs::set_permissions(socket, fs::Permissions::from_mode(0o600));
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("cannot set broker socket nonblocking: {e}"))?;
    let mut tok_bytes = [0u8; 32];
    getrandom::getrandom(&mut tok_bytes).map_err(|e| format!("RNG error: {e}"))?;
    let tok_path = broker_token_path();
    core::write_text_atomic(&tok_path, &format!("{}\n", hex::encode(tok_bytes)), 0o600)
        .map_err(|e| format!("cannot write broker token {}: {e}", tok_path.display()))?;
    install_signal_handlers();
    println!(
        "okron credential broker listening on unix://{}",
        socket.display()
    );
    let _ = std::io::stdout().flush();
    let active = Arc::new(AtomicUsize::new(0));

    while !STOP.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let prev = active.fetch_add(1, Ordering::SeqCst);
                if prev >= 32 {
                    active.fetch_sub(1, Ordering::SeqCst);
                    let mut s = stream;
                    let _ =
                        s.write_all(b"{\"ok\":false,\"error\":\"too many broker connections\"}\n");
                    continue;
                }
                let guard = ActiveConnGuard(active.clone());
                thread::spawn(move || {
                    let _conn_guard = guard;
                    handle_connection(stream);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
    let _ = fs::remove_file(&tok_path);
    let _ = fs::remove_file(socket);
    Ok(())
}
