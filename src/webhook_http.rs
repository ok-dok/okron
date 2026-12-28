//! 本机回环 Webhook HTTP 接收器：支持 Okron / GitHub / GitLab / Codeup 验签，常量时间比较，严格连接与体积限流。

use crate::agents;
use crate::permissions::fnmatchcase;
use crate::webhook_files;
use crate::webhook_queue::{event_id_re, WebhookQueue, WebhookQueueError, MAX_EVENT_BYTES};
use hmac::{Hmac, Mac};
use regex::Regex;
use serde_json::{Map, Value};
use sha2::Sha256;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

const DELIVERY_WINDOW_S: i64 = 300;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 32;
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// `(webhook_source, secret_bytes, job_enabled)`
pub type TargetAuth = (String, Option<Vec<u8>>, bool);
pub type ResolveAuthFn = Arc<dyn Fn(&str) -> TargetAuth + Send + Sync>;
pub type ResolveFilterFn = Arc<dyn Fn(&str) -> Option<Value> + Send + Sync>;
pub type ResolveSpecFn = Arc<dyn Fn(&str) -> Option<Map<String, Value>> + Send + Sync>;

fn collect_string_field(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_string()),
        Value::Array(arr) => {
            for item in arr {
                collect_string_field(item, out);
            }
        }
        Value::Object(obj) => {
            for key in [
                "name",
                "title",
                "label",
                "labels",
                "path",
                "filename",
                "ref",
                "branch",
                "base",
                "head",
                "source",
                "target",
                "source_branch",
                "target_branch",
                "body",
                "note",
                "text",
                "description",
            ] {
                if let Some(v) = obj.get(key) {
                    collect_string_field(v, out);
                }
            }
        }
        _ => {}
    }
}

fn collect_file_entries(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Array(arr) => {
            for item in arr {
                match item {
                    Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_string()),
                    Value::Object(_) => collect_file_entries(item, out),
                    _ => {}
                }
            }
        }
        Value::Object(obj) => {
            if let Some(s) = obj
                .get("path")
                .or_else(|| obj.get("filename"))
                .or_else(|| obj.get("file_path"))
                .or_else(|| obj.get("new_path"))
                .or_else(|| obj.get("old_path"))
                .and_then(Value::as_str)
            {
                if !s.trim().is_empty() {
                    out.push(s.trim().to_string());
                }
            }
            for key in ["changes", "files"] {
                if let Some(child) = obj.get(key) {
                    collect_file_entries(child, out);
                }
            }
        }
        _ => {}
    }
}

fn collect_paths_rec(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Array(arr) => {
            for item in arr {
                collect_paths_rec(item, out);
            }
        }
        Value::Object(obj) => {
            for key in ["path", "filename", "file_path", "new_path", "old_path"] {
                if let Some(Value::String(s)) = obj.get(key) {
                    if !s.trim().is_empty() {
                        out.push(s.trim().to_string());
                    }
                }
            }
            for key in ["added", "modified", "removed", "files", "changes"] {
                if let Some(child) = obj.get(key) {
                    collect_file_entries(child, out);
                }
            }
            for key in [
                "pull_request",
                "merge_request",
                "object_attributes",
                "commits",
                "commit",
                "data",
            ] {
                if let Some(child) = obj.get(key) {
                    collect_paths_rec(child, out);
                }
            }
        }
        _ => {}
    }
}

pub fn payload_changed_paths(payload: &Map<String, Value>) -> Vec<String> {
    let mut path_candidates = Vec::new();
    for value in payload.values() {
        collect_paths_rec(value, &mut path_candidates);
    }
    path_candidates
}

pub fn event_matches_filter(
    filter: Option<&Value>,
    event_type: Option<&str>,
    payload: &Map<String, Value>,
) -> bool {
    event_matches_filter_with_paths(filter, event_type, payload, &[])
}

pub fn event_matches_filter_with_paths(
    filter: Option<&Value>,
    event_type: Option<&str>,
    payload: &Map<String, Value>,
    extra_paths: &[String],
) -> bool {
    let Some(Value::Object(filter)) = filter else {
        return true;
    };
    let patterns = |key: &str| -> Vec<String> {
        filter
            .get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    };
    let hit_glob = |candidates: &[String], pats: &[String]| -> bool {
        candidates.iter().any(|cand| {
            let lower = cand.to_lowercase();
            pats.iter().any(|p| fnmatchcase(&lower, p))
        })
    };
    let check_glob = |positive_key: &str, exclude_key: &str, candidates: &[String]| -> bool {
        let positive = patterns(positive_key);
        if !positive.is_empty() && !hit_glob(candidates, &positive) {
            return false;
        }
        let excluded = patterns(exclude_key);
        if !excluded.is_empty() && hit_glob(candidates, &excluded) {
            return false;
        }
        true
    };
    let check_contains = |positive_key: &str, exclude_key: &str, candidates: &[String]| -> bool {
        let positive = patterns(positive_key);
        if !positive.is_empty()
            && !candidates.iter().any(|cand| {
                let lower = cand.to_lowercase();
                positive.iter().any(|needle| lower.contains(needle))
            })
        {
            return false;
        }
        let excluded = patterns(exclude_key);
        if !excluded.is_empty()
            && candidates.iter().any(|cand| {
                let lower = cand.to_lowercase();
                excluded.iter().any(|needle| lower.contains(needle))
            })
        {
            return false;
        }
        true
    };

    let event_candidates: Vec<String> = event_type
        .into_iter()
        .chain(payload.get("event").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect();
    if !check_glob("events", "exclude_events", &event_candidates) {
        return false;
    }

    let mut action_candidates = Vec::new();
    for v in [
        payload.get("action"),
        payload
            .get("object_attributes")
            .and_then(|o| o.get("action")),
        payload
            .get("object_attributes")
            .and_then(|o| o.get("state")),
    ]
    .into_iter()
    .flatten()
    {
        collect_string_field(v, &mut action_candidates);
    }
    if !check_glob("actions", "exclude_actions", &action_candidates) {
        return false;
    }

    let mut branch_candidates = Vec::new();
    for v in [
        payload.get("ref"),
        payload.get("branch"),
        payload.get("object_attributes").and_then(|o| o.get("ref")),
        payload
            .get("object_attributes")
            .and_then(|o| o.get("source_branch")),
        payload
            .get("object_attributes")
            .and_then(|o| o.get("target_branch")),
        payload.get("merge_request"),
        payload.get("pull_request"),
    ]
    .into_iter()
    .flatten()
    {
        collect_string_field(v, &mut branch_candidates);
    }
    let stripped: Vec<String> = branch_candidates
        .iter()
        .map(|s| s.strip_prefix("refs/heads/").unwrap_or(s).to_string())
        .collect();
    branch_candidates.extend(stripped);
    if !check_glob("branches", "exclude_branches", &branch_candidates) {
        return false;
    }

    let mut path_candidates = payload_changed_paths(payload);
    path_candidates.extend(extra_paths.iter().cloned());
    if !check_glob("paths", "exclude_paths", &path_candidates) {
        return false;
    }

    let mut label_candidates = Vec::new();
    for v in [
        payload.get("label"),
        payload.get("labels"),
        payload.get("pull_request").and_then(|p| p.get("labels")),
        payload.get("issue").and_then(|p| p.get("labels")),
        payload
            .get("object_attributes")
            .and_then(|o| o.get("labels")),
        payload.get("merge_request").and_then(|p| p.get("labels")),
    ]
    .into_iter()
    .flatten()
    {
        collect_string_field(v, &mut label_candidates);
    }
    if !check_glob("labels", "exclude_labels", &label_candidates) {
        return false;
    }

    let mut comment_candidates = Vec::new();
    for v in [
        payload.get("comment"),
        payload.get("note"),
        payload.get("comment_body"),
        payload.get("object_attributes").and_then(|o| o.get("note")),
        payload
            .get("object_attributes")
            .and_then(|o| o.get("description")),
        payload.get("pull_request").and_then(|p| p.get("body")),
        payload.get("issue").and_then(|p| p.get("body")),
        payload.get("issue").and_then(|p| p.get("title")),
    ]
    .into_iter()
    .flatten()
    {
        collect_string_field(v, &mut comment_candidates);
    }
    check_contains(
        "comment_contains",
        "exclude_comment_contains",
        &comment_candidates,
    )
}

fn digits_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9]{1,12}$").unwrap())
}

fn signature_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^sha256=[a-f0-9]{64}$").unwrap())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hmac_sha256_hex(secret: &[u8], data: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(data);
    hex::encode(mac.finalize().into_bytes())
}

fn clean_event_type(raw: &str) -> Result<Option<String>, ()> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if text.len() > 128
        || text
            .chars()
            .any(|ch| (ch as u32) < 32 || (ch as u32) == 127)
    {
        return Err(());
    }
    Ok(Some(text.to_string()))
}

fn header_values<'a>(headers: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
        .collect()
}

fn header_single<'a>(headers: &'a [(String, String)], key: &str) -> &'a str {
    let vals = header_values(headers, key);
    if vals.len() == 1 {
        vals[0]
    } else {
        ""
    }
}

fn first_header<'a>(headers: &'a [(String, String)], names: &[&str]) -> &'a str {
    for name in names {
        let vals = header_values(headers, name);
        if vals.len() > 1 {
            return "";
        }
        if vals.len() == 1 && !vals[0].is_empty() {
            return vals[0];
        }
    }
    ""
}

fn token_header<'a>(headers: &'a [(String, String)], source: &str) -> &'a str {
    if source == "codeup" {
        let codeup_vals = header_values(headers, "X-Codeup-Token");
        if !codeup_vals.is_empty() {
            return if codeup_vals.len() == 1 {
                codeup_vals[0]
            } else {
                ""
            };
        }
    }
    header_single(headers, "X-Gitlab-Token")
}

fn status_phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn escape_prom_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn write_raw_response(stream: &mut TcpStream, code: u16, content_type: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {code} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        status_phrase(code),
        body.len()
    );
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn write_json_response(stream: &mut TcpStream, code: u16, status: &str) {
    let body = format!("{{\"status\":\"{status}\"}}");
    write_raw_response(stream, code, "application/json", &body);
}

fn write_rate_limited(stream: &mut TcpStream) {
    let body = "{\"status\":\"rate_limited\"}";
    let resp = format!(
        "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

#[derive(Clone, Copy)]
pub struct RateBucket {
    tokens: f64,
    last: Instant,
}

impl RateBucket {
    pub fn full(rate: f64, now: Instant) -> Self {
        Self {
            tokens: rate,
            last: now,
        }
    }
}

/// 固定容量令牌桶：容量与每分钟补充速率均为 `rate`；测试可直接注入 `now`。
pub fn take_rate_token(bucket: &mut RateBucket, rate: f64, now: Instant) -> bool {
    if rate <= 0.0 {
        return true;
    }
    let elapsed = now.saturating_duration_since(bucket.last).as_secs_f64();
    bucket.tokens = (bucket.tokens + elapsed * rate / 60.0).min(rate);
    bucket.last = now;
    if bucket.tokens >= 1.0 {
        bucket.tokens -= 1.0;
        true
    } else {
        false
    }
}

fn rate_limit_exceeded(
    limiter: &Arc<Mutex<HashMap<String, RateBucket>>>,
    job: &str,
    rate: f64,
) -> bool {
    let now = Instant::now();
    match limiter.lock() {
        Ok(mut guard) => {
            let bucket = guard
                .entry(job.to_string())
                .or_insert_with(|| RateBucket::full(rate, now));
            !take_rate_token(bucket, rate, now)
        }
        Err(_) => false,
    }
}

type PrecheckOk = (String, Option<String>, String, String);
type HttpReject = (u16, &'static str);

fn precheck(
    source: &str,
    job_secret: Option<&[u8]>,
    headers: &[(String, String)],
) -> Result<PrecheckOk, HttpReject> {
    if source == "github" {
        let event_id = header_single(headers, "X-GitHub-Delivery");
        if !event_id_re().is_match(event_id) {
            return Err((400, "invalid_event_id"));
        }
        let Ok(event_type) = clean_event_type(header_single(headers, "X-GitHub-Event")) else {
            return Err((400, "invalid_event_type"));
        };
        let signature = header_single(headers, "X-Hub-Signature-256").to_ascii_lowercase();
        let has_secret = job_secret.is_some_and(|s| !s.is_empty());
        if !has_secret || !signature_re().is_match(&signature) {
            return Err((401, "unauthorized"));
        }
        return Ok((event_id.to_string(), event_type, String::new(), signature));
    }

    if source == "gitlab" || source == "codeup" {
        let id_headers: &[&str] = if source == "codeup" {
            &[
                "X-Codeup-Delivery",
                "X-Gitlab-Event-UUID",
                "X-Request-Id",
                "X-EagleEye-TraceId",
                "X-Okron-Id",
            ]
        } else {
            &["X-Gitlab-Event-UUID", "X-Request-Id", "X-Okron-Id"]
        };
        let event_id = first_header(headers, id_headers);
        if !event_id_re().is_match(event_id) {
            return Err((400, "invalid_event_id"));
        }
        let raw_event = if source == "codeup" {
            first_header(headers, &["X-Codeup-Event", "X-Gitlab-Event"])
        } else {
            header_single(headers, "X-Gitlab-Event")
        };
        let Ok(event_type) = clean_event_type(raw_event) else {
            return Err((400, "invalid_event_type"));
        };
        let token = token_header(headers, source);
        let Some(secret) = job_secret.filter(|s| !s.is_empty()) else {
            return Err((401, "unauthorized"));
        };
        if token.is_empty() || !constant_time_eq(secret, token.as_bytes()) {
            return Err((401, "unauthorized"));
        }
        return Ok((
            event_id.to_string(),
            event_type,
            String::new(),
            String::new(),
        ));
    }

    // 默认 okron 协议：要求时间戳 ±300s 与带任务名的 HMAC-SHA256
    let event_id = header_single(headers, "X-Okron-Id");
    if !event_id_re().is_match(event_id) {
        return Err((400, "invalid_event_id"));
    }
    let Ok(event_type) = clean_event_type(header_single(headers, "X-Okron-Event")) else {
        return Err((400, "invalid_event_type"));
    };
    let timestamp = header_single(headers, "X-Okron-Timestamp");
    let signature = header_single(headers, "X-Okron-Signature");
    let has_secret = job_secret.is_some_and(|s| !s.is_empty());
    if !has_secret || !digits_re().is_match(timestamp) || !signature_re().is_match(signature) {
        return Err((401, "unauthorized"));
    }
    let Ok(ts_val) = timestamp.parse::<i64>() else {
        return Err((401, "unauthorized"));
    };
    let now_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if (now_sec - ts_val).abs() > DELIVERY_WINDOW_S {
        return Err((401, "unauthorized"));
    }
    Ok((
        event_id.to_string(),
        event_type,
        timestamp.to_string(),
        signature.to_string(),
    ))
}

fn verify_body(
    source: &str,
    job: &str,
    event_id: &str,
    timestamp: &str,
    signature: &str,
    body: &[u8],
    job_secret: Option<&[u8]>,
) -> bool {
    let Some(secret) = job_secret.filter(|s| !s.is_empty()) else {
        return false;
    };
    if source == "gitlab" || source == "codeup" {
        return true;
    }
    if source == "github" {
        let expected = format!("sha256={}", hmac_sha256_hex(secret, body));
        return constant_time_eq(expected.as_bytes(), signature.as_bytes());
    }
    let prefix = format!("{timestamp}.{job}.{event_id}.");
    let mut signed = Vec::with_capacity(prefix.len() + body.len());
    signed.extend_from_slice(prefix.as_bytes());
    signed.extend_from_slice(body);
    let expected = format!("sha256={}", hmac_sha256_hex(secret, &signed));
    constant_time_eq(expected.as_bytes(), signature.as_bytes())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|idx| idx + 4)
}

fn handle_connection(
    mut stream: TcpStream,
    queue: &WebhookQueue,
    resolve_auth: &ResolveAuthFn,
    resolve_spec: &ResolveSpecFn,
    resolve_filter: &ResolveFilterFn,
    limiter: &Arc<Mutex<HashMap<String, RateBucket>>>,
) {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut raw = Vec::with_capacity(2048);
    let mut scratch = [0u8; 4096];

    let header_end = loop {
        if let Some(end) = find_header_end(&raw) {
            if end > MAX_HEADER_BYTES {
                write_json_response(&mut stream, 400, "invalid_request");
                return;
            }
            break end;
        }
        if raw.len() >= MAX_HEADER_BYTES {
            write_json_response(&mut stream, 400, "invalid_request");
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            if !raw.is_empty() {
                write_json_response(&mut stream, 408, "request_timeout");
            }
            return;
        }
        let _ = stream.set_read_timeout(Some(deadline - now));
        match stream.read(&mut scratch) {
            Ok(0) => {
                if !raw.is_empty() {
                    write_json_response(&mut stream, 400, "invalid_request");
                }
                return;
            }
            Ok(n) => raw.extend_from_slice(&scratch[..n]),
            Err(err)
                if err.kind() == std::io::ErrorKind::TimedOut
                    || err.kind() == std::io::ErrorKind::WouldBlock =>
            {
                if !raw.is_empty() {
                    write_json_response(&mut stream, 408, "request_timeout");
                }
                return;
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
    };

    let (method, path, parsed_headers) = {
        let mut hdrs = [httparse::EMPTY_HEADER; 128];
        let mut req = httparse::Request::new(&mut hdrs);
        match req.parse(&raw[..header_end]) {
            Ok(httparse::Status::Complete(_)) => {
                let m = req.method.unwrap_or("").to_string();
                let p = req.path.unwrap_or("").to_string();
                let mut pairs = Vec::with_capacity(req.headers.len());
                for h in req.headers.iter() {
                    let Ok(val) = std::str::from_utf8(h.value) else {
                        write_json_response(&mut stream, 400, "invalid_request");
                        return;
                    };
                    pairs.push((h.name.to_string(), val.trim().to_string()));
                }
                (m, p, pairs)
            }
            _ => {
                write_json_response(&mut stream, 400, "invalid_request");
                return;
            }
        }
    };
    let route_path = path.split('?').next().unwrap_or(path.as_str());

    if method == "GET" {
        match route_path {
            "/healthz" => {
                let (queued, running, terminal) = queue.counts().unwrap_or((0, 0, 0));
                let body = serde_json::to_string(&serde_json::json!({
                    "ok": true,
                    "service": "okron-webhook",
                    "version": env!("CARGO_PKG_VERSION"),
                    "queued": queued,
                    "running": running,
                    "terminal": terminal,
                }))
                .unwrap_or_else(|_| "{}".to_string());
                write_raw_response(&mut stream, 200, "application/json", &body);
            }
            "/metrics" => {
                let (queued, running, terminal) = queue.counts().unwrap_or((0, 0, 0));
                let status_counts = queue.status_counts().unwrap_or_default();
                let mut statuses: Vec<(&String, &usize)> = status_counts.iter().collect();
                statuses.sort_by(|a, b| a.0.cmp(b.0));
                let mut status_lines = String::new();
                for (status, count) in statuses {
                    status_lines.push_str(&format!(
                        "okron_webhook_events{{status=\"{}\"}} {count}\n",
                        escape_prom_label(status)
                    ));
                }
                let body = format!(
                    "# HELP okron_webhook_queue_events Current webhook event counts by state.\n\
                     # TYPE okron_webhook_queue_events gauge\n\
                     okron_webhook_queue_events{{status=\"queued\"}} {queued}\n\
                     okron_webhook_queue_events{{status=\"running\"}} {running}\n\
                     okron_webhook_queue_events{{status=\"terminal\"}} {terminal}\n\
                     # HELP okron_webhook_events Webhook events by exact status.\n\
                     # TYPE okron_webhook_events gauge\n\
                     {status_lines}\
                     # HELP okron_webhook_dead_events Dead-letter webhook events.\n\
                     # TYPE okron_webhook_dead_events gauge\n\
                     okron_webhook_dead_events {}\n\
                     # TYPE okron_webhook_service_up gauge\n\
                     okron_webhook_service_up 1\n\
                     # TYPE okron_build_info gauge\n\
                     okron_build_info{{version=\"{}\"}} 1\n",
                    status_counts.get("dead").copied().unwrap_or(0),
                    env!("CARGO_PKG_VERSION")
                );
                write_raw_response(&mut stream, 200, "text/plain; version=0.0.4", &body);
            }
            _ => write_json_response(&mut stream, 404, "not_found"),
        }
        return;
    }

    if method != "POST" {
        write_json_response(&mut stream, 405, "invalid_request");
        return;
    }

    let Some(job) = route_path.strip_prefix("/webhook/") else {
        write_json_response(&mut stream, 404, "not_found");
        return;
    };
    if !agents::name_re().is_match(job) {
        write_json_response(&mut stream, 404, "not_found");
        return;
    }

    let (source, job_secret, enabled) = resolve_auth(job);
    let (event_id, event_type, timestamp, signature) =
        match precheck(&source, job_secret.as_deref(), &parsed_headers) {
            Ok(t) => t,
            Err((code, status)) => {
                write_json_response(&mut stream, code, status);
                return;
            }
        };

    let length_str = header_single(&parsed_headers, "Content-Length");
    if !header_values(&parsed_headers, "Transfer-Encoding").is_empty()
        || !digits_re().is_match(length_str)
    {
        write_json_response(&mut stream, 400, "invalid_length");
        return;
    }
    let Ok(size) = length_str.parse::<usize>() else {
        write_json_response(&mut stream, 400, "invalid_length");
        return;
    };
    if size > MAX_EVENT_BYTES {
        write_json_response(&mut stream, 413, "body_too_large");
        return;
    }

    let mut body = Vec::with_capacity(size);
    let already = &raw[header_end..];
    if already.len() >= size {
        body.extend_from_slice(&already[..size]);
    } else {
        body.extend_from_slice(already);
        while body.len() < size {
            let now = Instant::now();
            if now >= deadline {
                write_json_response(&mut stream, 408, "request_timeout");
                return;
            }
            let _ = stream.set_read_timeout(Some(deadline - now));
            let want = (size - body.len()).min(scratch.len());
            match stream.read(&mut scratch[..want]) {
                Ok(0) => {
                    write_json_response(&mut stream, 400, "invalid_length");
                    return;
                }
                Ok(n) => body.extend_from_slice(&scratch[..n]),
                Err(err)
                    if err.kind() == std::io::ErrorKind::TimedOut
                        || err.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    write_json_response(&mut stream, 408, "request_timeout");
                    return;
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return,
            }
        }
    }

    if !verify_body(
        &source,
        job,
        &event_id,
        &timestamp,
        &signature,
        &body,
        job_secret.as_deref(),
    ) {
        write_json_response(&mut stream, 401, "unauthorized");
        return;
    }
    if !enabled {
        write_json_response(&mut stream, 404, "not_found");
        return;
    }

    let job_spec = resolve_spec(job);
    let rate = job_spec
        .as_ref()
        .and_then(|s| s.get("webhook_rate_per_min"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if rate > 0 && rate_limit_exceeded(limiter, job, rate as f64) {
        crate::core::append_log(serde_json::json!({
            "kind": "webhook",
            "action": "rate_limited",
            "job": job,
        }));
        write_rate_limited(&mut stream);
        return;
    }

    let Ok(body_str) = std::str::from_utf8(&body) else {
        write_json_response(&mut stream, 400, "invalid_payload");
        return;
    };
    let Ok(Value::Object(payload_obj)) = serde_json::from_str::<Value>(body_str) else {
        write_json_response(&mut stream, 400, "invalid_payload");
        return;
    };

    let job_filter = resolve_filter(job);
    let mut fetched_paths = Vec::new();
    let existing_paths = payload_changed_paths(&payload_obj);
    if webhook_files::should_fetch(job_filter.as_ref(), job_spec.as_ref(), &existing_paths) {
        let Some(spec) = job_spec.as_ref() else {
            write_json_response(&mut stream, 503, "file_fetch_failed");
            return;
        };
        match webhook_files::fetch_changed_paths(&source, &payload_obj, spec) {
            Ok(paths) => {
                crate::core::append_log(serde_json::json!({
                    "kind": "webhook",
                    "action": "files_fetched",
                    "job": job,
                    "source": source,
                    "count": paths.len(),
                }));
                fetched_paths = paths;
            }
            Err(err) => {
                crate::core::append_log(serde_json::json!({
                    "kind": "webhook",
                    "action": "files_fetch_failed",
                    "job": job,
                    "source": source,
                    "error": crate::core::truncate_head_chars(&err, 200),
                }));
                crate::core::emit_alert(
                    "webhook_file_fetch_failed",
                    serde_json::json!({
                        "job": job,
                        "source": source,
                        "error": crate::core::truncate_head_chars(&err, 200),
                    }),
                );
                write_json_response(&mut stream, 503, "file_fetch_failed");
                return;
            }
        }
    }
    if !event_matches_filter_with_paths(
        job_filter.as_ref(),
        event_type.as_deref(),
        &payload_obj,
        &fetched_paths,
    ) {
        write_json_response(&mut stream, 202, "filtered");
        return;
    }

    match queue.enqueue(job, &event_id, &payload_obj, event_type.as_deref()) {
        Ok(true) => write_json_response(&mut stream, 202, "queued"),
        Ok(false) => write_json_response(&mut stream, 200, "duplicate"),
        Err(WebhookQueueError::Invalid(_)) => {
            write_json_response(&mut stream, 400, "invalid_payload")
        }
        Err(WebhookQueueError::QueueFull | WebhookQueueError::Sqlite(_)) => {
            write_json_response(&mut stream, 503, "queue_unavailable")
        }
    }
}

pub struct WebhookHttpServer {
    listener: TcpListener,
    port: u16,
    queue: WebhookQueue,
    resolve_auth: ResolveAuthFn,
    resolve_spec: ResolveSpecFn,
    resolve_filter: ResolveFilterFn,
    limiter: Arc<Mutex<HashMap<String, RateBucket>>>,
    active_conns: Arc<AtomicUsize>,
}

impl WebhookHttpServer {
    pub fn bind(
        addr: (&str, u16),
        queue: WebhookQueue,
        resolve_auth: ResolveAuthFn,
        resolve_spec: ResolveSpecFn,
        resolve_filter: ResolveFilterFn,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind(addr)
            .map_err(|e| format!("cannot bind webhook server on {}:{}: {e}", addr.0, addr.1))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("cannot configure nonblocking listener: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("cannot inspect listener address: {e}"))?
            .port();
        Ok(Self {
            listener,
            port,
            queue,
            resolve_auth,
            resolve_spec,
            resolve_filter,
            limiter: Arc::new(Mutex::new(HashMap::new())),
            active_conns: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// 轮询并接受当前到达的所有连接（最多阻塞 `timeout_ms` 毫秒等待首个事件）。
    pub fn poll_once(&self, timeout_ms: i32) {
        use std::os::unix::io::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: self.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe {
            let _ = libc::poll(&mut pfd, 1, timeout_ms);
        }
        let mut accepted = 0usize;
        loop {
            match self.listener.accept() {
                Ok((mut stream, _peer)) => {
                    accepted += 1;
                    let _ = stream.set_nonblocking(false);
                    let prev = self.active_conns.fetch_add(1, Ordering::SeqCst);
                    if prev >= MAX_CONNECTIONS {
                        self.active_conns.fetch_sub(1, Ordering::SeqCst);
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
                        let _ = stream.write_all(
                            b"HTTP/1.0 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                        );
                        let _ = stream.shutdown(Shutdown::Both);
                        if accepted >= 32 {
                            break;
                        }
                        continue;
                    }
                    let queue = self.queue.clone();
                    let resolver = self.resolve_auth.clone();
                    let spec_resolver = self.resolve_spec.clone();
                    let filter_resolver = self.resolve_filter.clone();
                    let limiter = self.limiter.clone();
                    let counter = self.active_conns.clone();
                    thread::spawn(move || {
                        handle_connection(
                            stream,
                            &queue,
                            &resolver,
                            &spec_resolver,
                            &filter_resolver,
                            &limiter,
                        );
                        counter.fetch_sub(1, Ordering::SeqCst);
                    });
                    if accepted >= 32 {
                        break;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }
}
