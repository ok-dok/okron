//! 统一 Streamable HTTP MCP 传输栈：供 Hub 与 Broker 共用。
//!
//! 统一禁用重定向、16 MiB 字节上限、多行 SSE `data:` 拼接、sampling 次数上限（8）
//! 与递归阻断、URL query/fragment 脱敏，以及会话 `HTTP DELETE` 释放。

use crate::hub;
use regex::Regex;
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::redirect::Policy;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};
use std::sync::OnceLock;
use std::time::Duration;

pub const MAX_HTTP_MCP_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SAMPLING_PER_REQUEST: usize = 8;

/// 构造禁用 HTTP 重定向的 Streamable HTTP 客户端。
pub fn build_client(timeout: Duration) -> Result<Client, String> {
    Client::builder()
        .timeout(timeout)
        .redirect(Policy::none())
        .build()
        .map_err(|e| format!("http client build failed: {e}"))
}

/// 移除 URL 中的 `?query` 与 `#fragment`，防止错误文本泄露密钥参数。
pub fn redact_url(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    url[..end].to_string()
}

pub fn sanitize_error_text(text: &str, raw_url: Option<&str>) -> String {
    let mut out = text.to_string();
    if let Some(u) = raw_url {
        let redacted = redact_url(u);
        if !u.is_empty() && u != redacted {
            out = out.replace(u, &redacted);
        }
    }
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    let re = URL_RE.get_or_init(|| Regex::new(r#"https?://[^\s"'()<>]+"#).unwrap());
    re.replace_all(&out, |caps: &regex::Captures| redact_url(&caps[0]))
        .into_owned()
}

pub fn sanitize_http_error(err: &reqwest::Error, raw_url: &str, prefix: &str) -> String {
    if err.is_timeout() {
        return "timeout".to_string();
    }
    let clean = sanitize_error_text(&err.to_string(), Some(raw_url));
    format!("{prefix}: {clean}")
}

/// 读取有界 HTTP 响应体（超出 `max_bytes` 立即报错）。
pub fn read_bounded_body(mut resp: Response, max_bytes: usize) -> Result<String, String> {
    let mut buf = Vec::new();
    let limit = max_bytes.saturating_add(1) as u64;
    (&mut resp).take(limit).read_to_end(&mut buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock {
            "timeout".to_string()
        } else {
            format!("HTTP body read failed: {e}")
        }
    })?;
    if buf.len() > max_bytes {
        return Err(format!("HTTP MCP response exceeds {max_bytes} bytes"));
    }
    String::from_utf8(buf).map_err(|e| format!("invalid UTF-8 HTTP MCP response: {e}"))
}

fn dispatch_sse_data(
    data_lines: &mut Vec<String>,
    req_id: Option<&Value>,
    sampling_calls: &mut usize,
    send_reply: &mut dyn FnMut(&Value) -> Result<(), String>,
) -> Result<Option<Value>, String> {
    if data_lines.is_empty() {
        return Ok(None);
    }
    let payload = data_lines.join("\n");
    data_lines.clear();
    let trimmed = payload.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return Ok(None);
    }
    let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(None);
    };
    if let Some(method) = msg.get("method").and_then(Value::as_str) {
        if let Some(server_id) = msg.get("id").cloned() {
            *sampling_calls += 1;
            let reply = if *sampling_calls > MAX_SAMPLING_PER_REQUEST {
                json!({
                    "jsonrpc": "2.0",
                    "id": server_id,
                    "error": {"code": -32000, "message": "sampling call limit exceeded"}
                })
            } else {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                match hub::handle_sampling_request(method, &params) {
                    Ok(result) => json!({"jsonrpc": "2.0", "id": server_id, "result": result}),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": server_id,
                        "error": {"code": -32601, "message": err}
                    }),
                }
            };
            send_reply(&reply)?;
        }
        return Ok(None);
    }
    if req_id.is_some() && msg.get("id") == req_id {
        return Ok(Some(msg));
    }
    Ok(None)
}

/// 读取并解析多行 `data:` 的 SSE 流，处理服务端 `sampling/createMessage` 往返并施加总字节上限。
pub fn read_sse_exchange(
    resp: Response,
    req_id: Option<&Value>,
    max_bytes: usize,
    send_reply: &mut dyn FnMut(&Value) -> Result<(), String>,
) -> Result<(String, Option<Value>), String> {
    let mut reader = BufReader::new(resp);
    let mut raw = String::new();
    let mut line = String::new();
    let mut total_bytes = 0usize;
    let mut data_lines: Vec<String> = Vec::new();
    let mut sampling_calls = 0usize;

    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut
                || e.kind() == std::io::ErrorKind::WouldBlock
            {
                "timeout".to_string()
            } else {
                format!("HTTP SSE read failed: {e}")
            }
        })?;
        if n == 0 {
            let matched =
                dispatch_sse_data(&mut data_lines, req_id, &mut sampling_calls, send_reply)?;
            return Ok((raw, matched));
        }
        total_bytes = total_bytes.saturating_add(n);
        if total_bytes > max_bytes {
            return Err(format!("HTTP MCP SSE stream exceeds {max_bytes} bytes"));
        }
        raw.push_str(&line);
        let stripped = line.trim_end_matches(['\r', '\n']);
        if stripped.is_empty() {
            if let Some(matched) =
                dispatch_sse_data(&mut data_lines, req_id, &mut sampling_calls, send_reply)?
            {
                return Ok((raw, Some(matched)));
            }
            continue;
        }
        if let Some(rest) = stripped.strip_prefix("data:") {
            let value = rest.strip_prefix(' ').unwrap_or(rest);
            data_lines.push(value.to_string());
        }
    }
}

/// 解析已缓冲 SSE 文本中的多行 `data:` 事件，返回无 `method` 且 `id` 匹配的 JSON-RPC 响应。
pub fn parse_sse_response_for_id(text: &str, id: i64) -> Option<Value> {
    let mut data_lines: Vec<String> = Vec::new();
    let check_event = |lines: &mut Vec<String>| -> Option<Value> {
        if lines.is_empty() {
            return None;
        }
        let joined = lines.join("\n");
        lines.clear();
        let trimmed = joined.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return None;
        }
        let v = serde_json::from_str::<Value>(trimmed).ok()?;
        if v.get("method").is_none() && v.get("id").and_then(Value::as_i64) == Some(id) {
            Some(v)
        } else {
            None
        }
    };

    for raw_line in text.lines() {
        let stripped = raw_line.trim_end_matches('\r');
        if stripped.is_empty() {
            if let Some(v) = check_event(&mut data_lines) {
                return Some(v);
            }
            continue;
        }
        if let Some(rest) = stripped.strip_prefix("data:") {
            let value = rest.strip_prefix(' ').unwrap_or(rest);
            data_lines.push(value.to_string());
        }
    }
    check_event(&mut data_lines)
}

/// 发送 `sampling/createMessage` 应答 POST。
pub fn post_sampling_reply(
    client: &Client,
    url: &str,
    base_headers: &HeaderMap,
    session_id: Option<&str>,
    reply: &Value,
    timeout: Duration,
    label: &str,
) -> Result<(), String> {
    let mut headers = base_headers.clone();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(sid) = session_id {
        if let Ok(val) = HeaderValue::from_str(sid) {
            headers.insert(HeaderName::from_static("mcp-session-id"), val);
        }
    }
    let resp = client
        .post(url)
        .headers(headers)
        .timeout(timeout)
        .json(reply)
        .send()
        .map_err(|e| sanitize_http_error(&e, url, &format!("{label} sampling reply failed")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("{label} sampling reply returned status {status}"));
    }
    Ok(())
}

/// 会话关闭时尽力发送 `HTTP DELETE`（1s 超时）。
pub fn send_session_delete(client: &Client, url: &str, base_headers: &HeaderMap, session_id: &str) {
    let mut headers = base_headers.clone();
    if let Ok(val) = HeaderValue::from_str(session_id) {
        headers.insert(HeaderName::from_static("mcp-session-id"), val);
    }
    let _ = client
        .delete(url)
        .headers(headers)
        .timeout(Duration::from_secs(1))
        .send();
}
