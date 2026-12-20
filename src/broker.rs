//! 本地凭据 Broker（MVP）：Unix socket 上代理 HTTP MCP 请求，由 Broker 注入 secrets/OAuth，
//! 客户端不接触原始凭据且 Broker 只允许访问 `mcp` 注册表中已配置的上游 URL。

use crate::{core, hub, mcp, oauth};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::redirect::Policy;
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

static STOP: AtomicBool = AtomicBool::new(false);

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
    let _ = stream.set_read_timeout(Some(Duration::from_secs(135)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(135)));
    let Ok(read_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_stream);
    let mut line = String::new();
    let mut limited = Read::take(&mut reader, 8 * 1024 * 1024);
    if limited.read_line(&mut line).unwrap_or(0) == 0 {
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
            let result = handle_http_mcp(server, method, &headers, body, timeout_ms);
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
) -> Result<Value, String> {
    if method != "POST" {
        return Err(format!(
            "broker only supports POST http_mcp (got {method:?})"
        ));
    }
    let spec = mcp::load(server)?;
    if mcp::check_transport(&spec)? != "http" {
        return Err(format!("server {server:?} is not an HTTP MCP server"));
    }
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
) -> Result<BrokerHttpResponse, String> {
    let mut hdr_map = Map::new();
    for (k, v) in headers {
        hdr_map.insert(k.clone(), json!(v));
    }
    let timeout_ms = timeout.as_millis().min(130_000) as u64;
    let resp = send_request(
        socket,
        &json!({
            "op": "http_mcp",
            "server": server,
            "method": method,
            "headers": Value::Object(hdr_map),
            "body": body,
            "timeout_ms": timeout_ms,
        }),
        timeout,
    )?;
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
                let counter = active.clone();
                thread::spawn(move || {
                    handle_connection(stream);
                    counter.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
    let _ = fs::remove_file(socket);
    Ok(())
}
