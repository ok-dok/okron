//! 门控侧一次性 MCP 调用（`okron call`）：工具级只读默认、双重写授权保护、输出截断与调用审计。

use crate::{agents, broker, core, hub, jobs, mcp};
use serde_json::{json, Map, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_REFUSED: i32 = 2;
pub const EXIT_TIMEOUT: i32 = 3;
pub const MIN_MAX_OUTPUT_BYTES: usize = 256;
pub const MAX_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

fn is_sandbox_restricted() -> bool {
    let home = core::home();
    home.join("jobs").is_dir() && !home.join("internal").join(".sentinel").is_file()
}

fn task_grant() -> (Option<bool>, broker::BrokerRole) {
    let restricted = is_sandbox_restricted();
    if let Some(grant_tok) = core::env_value("OKRON_WRITE_GRANT").filter(|s| !s.is_empty()) {
        if !broker::is_valid_grant_format(&grant_tok) {
            return (Some(false), broker::BrokerRole::ReadOnly);
        }
        if !restricted {
            if broker::verify_write_grant(&grant_tok) {
                return (Some(true), broker::BrokerRole::WriteGrant(grant_tok));
            }
            return (Some(false), broker::BrokerRole::ReadOnly);
        }
        if core::broker_socket().is_some() {
            // 沙箱内无法读取 internal/grants/，交由宿主机 Broker 做权威核验。
            return (Some(true), broker::BrokerRole::WriteGrant(grant_tok));
        }
        return (Some(false), broker::BrokerRole::ReadOnly);
    }
    if restricted {
        return (Some(false), broker::BrokerRole::ReadOnly);
    }
    if let Some(job) = core::env_value("OKRON_JOB").filter(|s| !s.is_empty()) {
        let allowed = match jobs::load(&job) {
            Ok(spec) => spec
                .get("allow_write")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            Err(_) => false,
        };
        let role = if allowed {
            broker::BrokerRole::Agent
        } else {
            broker::BrokerRole::ReadOnly
        };
        return (Some(allowed), role);
    }
    if std::env::var_os("OKRON_IN_GATE").is_some() {
        return (Some(false), broker::BrokerRole::ReadOnly);
    }
    (None, broker::BrokerRole::Agent)
}

fn serialize_result(raw: &Value) -> Value {
    let mut content = Vec::new();
    if let Some(arr) = raw.get("content").and_then(Value::as_array) {
        for block in arr {
            let btype = block
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            if btype == "text" {
                content.push(json!({
                    "type": "text",
                    "text": block.get("text").and_then(Value::as_str).unwrap_or(""),
                }));
            } else {
                content.push(json!({"type": btype}));
            }
        }
    }
    json!({
        "content": content,
        "structured": raw.get("structuredContent").cloned().unwrap_or(Value::Null),
        "is_error": raw.get("isError").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn truncate_head_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn validate_output_path(path: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to write symlink output path {}",
                path.display()
            ));
        }
        if meta.is_dir() {
            return Err(format!("output path is a directory: {}", path.display()));
        }
    }
    Ok(())
}

fn write_artifact_nofollow(path: &Path, content: &str) -> Result<usize, String> {
    validate_output_path(path)?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let existed = parent.exists();
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create output directory {}: {e}", parent.display()))?;
        if !existed {
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let mut fh = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("cannot open output file {}: {e}", path.display()))?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    fh.write_all(content.as_bytes())
        .and_then(|_| fh.flush())
        .map_err(|e| format!("failed to write output file {}: {e}", path.display()))?;
    Ok(content.len())
}

fn auto_spill_path(server: &str, tool: &str, job: Option<&str>, run_id: Option<&str>) -> PathBuf {
    let scope = job
        .filter(|j| agents::name_re().is_match(j))
        .unwrap_or("_adhoc");
    let base = if is_sandbox_restricted() {
        core::home()
            .join("state")
            .join("call-artifacts")
            .join(scope)
    } else {
        core::home().join("runs").join(scope).join("artifacts")
    };
    let mut rnd = [0u8; 4];
    let _ = getrandom::getrandom(&mut rnd);
    let ts = chrono::Local::now().format("%Y%m%dT%H%M%S");
    let safe_part = |s: &str| -> String {
        let filtered: String = s
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(32)
            .collect();
        if filtered.is_empty() {
            "x".to_string()
        } else {
            filtered
        }
    };
    let prefix = run_id
        .filter(|r| !r.is_empty())
        .map(safe_part)
        .unwrap_or_else(|| format!("{ts}-{}", hex::encode(rnd)));
    base.join(format!(
        "{prefix}-{}-{}-{}.json",
        safe_part(server),
        safe_part(tool),
        hex::encode(rnd)
    ))
}

fn attach_artifact(obj: &mut Map<String, Value>, artifact: Option<(&Path, usize)>) {
    if let Some((path, bytes)) = artifact {
        obj.insert("artifact_path".to_string(), json!(path.to_string_lossy()));
        obj.insert("artifact_bytes".to_string(), json!(bytes));
    }
}

fn minimal_truncated(ok: bool, limit: usize, artifact: Option<(&Path, usize)>) -> String {
    let mut full = json!({
        "ok": ok,
        "truncated": true,
        "error": {
            "code": "output_too_large",
            "message": format!("output exceeded {limit} bytes"),
        }
    });
    if let Some(obj) = full.as_object_mut() {
        attach_artifact(obj, artifact);
    }
    let s = serde_json::to_string(&full).unwrap_or_default();
    if s.len() <= limit {
        return s;
    }
    if let Some((path, bytes)) = artifact {
        let compact = serde_json::to_string(&json!({
            "ok": ok,
            "truncated": true,
            "artifact_path": path.to_string_lossy(),
            "artifact_bytes": bytes,
        }))
        .unwrap_or_default();
        if compact.len() <= limit {
            return compact;
        }
    }
    serde_json::to_string(&json!({
        "ok": ok,
        "truncated": true,
        "error": {"code": "output_too_large"},
    }))
    .unwrap_or_default()
}

fn shrink_output(payload: &Value, limit: usize, artifact: Option<(&Path, usize)>) -> String {
    let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let Some(mut obj) = payload.as_object().cloned() else {
        return minimal_truncated(ok, limit, artifact);
    };
    obj.insert("truncated".to_string(), json!(true));
    attach_artifact(&mut obj, artifact);
    let Some(mut result) = obj.get("result").and_then(Value::as_object).cloned() else {
        return minimal_truncated(ok, limit, artifact);
    };

    if let Some(structured) = result.get("structured") {
        if !structured.is_null() {
            let sz = serde_json::to_string(structured)
                .map(|s| s.len())
                .unwrap_or(0);
            if sz > limit / 2 {
                result.insert("structured".to_string(), Value::Null);
                result.insert("structured_dropped".to_string(), json!(true));
            }
        }
    }

    let blocks = result
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut shell = obj.clone();
    let mut empty_res = result.clone();
    empty_res.insert("content".to_string(), json!([]));
    empty_res.insert("dropped_blocks".to_string(), json!(blocks.len()));
    shell.insert("result".to_string(), Value::Object(empty_res));
    let shell_len = serde_json::to_string(&shell).map(|s| s.len()).unwrap_or(0);
    if shell_len >= limit {
        return minimal_truncated(ok, limit, artifact);
    }
    let mut budget = limit.saturating_sub(shell_len + 16);

    let mut kept: Vec<Value> = Vec::new();
    let mut dropped = 0usize;
    for block in blocks {
        let chunk_len = serde_json::to_string(&block).map(|s| s.len()).unwrap_or(0);
        if chunk_len <= budget {
            kept.push(block);
            budget = budget.saturating_sub(chunk_len + 1);
            continue;
        }
        if kept.is_empty() && block.get("type").and_then(Value::as_str) == Some("text") {
            let overhead = "{\"type\":\"text\",\"text\":\"…\"}".len();
            if budget > overhead + 1 {
                let room = budget - overhead;
                let txt = block.get("text").and_then(Value::as_str).unwrap_or("");
                let clipped = truncate_head_utf8_bytes(txt, room);
                kept.push(json!({"type": "text", "text": format!("{clipped}…")}));
                budget = 0;
                continue;
            }
        }
        dropped += 1;
    }

    result.insert("content".to_string(), Value::Array(kept.clone()));
    result.insert("dropped_blocks".to_string(), json!(dropped));
    obj.insert("result".to_string(), Value::Object(result.clone()));

    for _ in 0..4 {
        let text = serde_json::to_string(&obj).unwrap_or_default();
        if text.len() <= limit {
            return text;
        }
        let Some(first) = kept.first_mut() else {
            break;
        };
        if first.get("type").and_then(Value::as_str) != Some("text") {
            break;
        }
        let cur = first
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_end_matches('…')
            .to_string();
        if cur.is_empty() {
            break;
        }
        let over = text.len() - limit;
        let next_bytes = cur.len().saturating_sub(over + 8);
        let clipped = truncate_head_utf8_bytes(&cur, next_bytes);
        if clipped.is_empty() {
            kept.clear();
            result.insert("dropped_blocks".to_string(), json!(dropped + 1));
        } else {
            *first = json!({"type": "text", "text": format!("{clipped}…")});
        }
        result.insert("content".to_string(), Value::Array(kept.clone()));
        obj.insert("result".to_string(), Value::Object(result.clone()));
    }
    minimal_truncated(ok, limit, artifact)
}

struct EmitContext<'a> {
    server: &'a str,
    tool: &'a str,
    job: Option<&'a str>,
    run_id: Option<&'a str>,
    output_path: Option<&'a Path>,
    max_output_bytes: usize,
}

fn emit_with(payload: &Value, ctx: &EmitContext<'_>) -> Result<(), String> {
    let full_text = serde_json::to_string(payload).unwrap_or_default();
    let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let mut artifact_buf: Option<(PathBuf, usize)> = None;

    if let Some(target) = ctx.output_path {
        let written = write_artifact_nofollow(target, &full_text)?;
        artifact_buf = Some((target.to_path_buf(), written));
    } else if ok
        && full_text.len() > ctx.max_output_bytes
        && core::env_value("OKRON_CALL_SPILL").as_deref() != Some("0")
    {
        let spill = auto_spill_path(ctx.server, ctx.tool, ctx.job, ctx.run_id);
        if let Ok(written) = write_artifact_nofollow(&spill, &full_text) {
            artifact_buf = Some((spill, written));
        }
    }

    let artifact_ref = artifact_buf.as_ref().map(|(p, sz)| (p.as_path(), *sz));
    if let Some(art) = artifact_ref {
        if let Some(mut obj) = payload.as_object().cloned() {
            attach_artifact(&mut obj, Some(art));
            let with_art = serde_json::to_string(&obj).unwrap_or_default();
            if with_art.len() <= ctx.max_output_bytes {
                println!("{with_art}");
                return Ok(());
            }
        }
        println!(
            "{}",
            shrink_output(payload, ctx.max_output_bytes, Some(art))
        );
        return Ok(());
    }

    if full_text.len() <= ctx.max_output_bytes {
        println!("{full_text}");
    } else {
        println!("{}", shrink_output(payload, ctx.max_output_bytes, None));
    }
    Ok(())
}

fn resolve_max_output(override_bytes: Option<usize>) -> usize {
    if let Some(n) = override_bytes {
        return n.clamp(MIN_MAX_OUTPUT_BYTES, MAX_MAX_OUTPUT_BYTES);
    }
    core::env_int("OKRON_CALL_MAX_OUTPUT", 8192)
        .clamp(MIN_MAX_OUTPUT_BYTES as i64, MAX_MAX_OUTPUT_BYTES as i64) as usize
}

pub fn execute(
    server: &str,
    tool: &str,
    args_json: Option<&str>,
    allow_write: bool,
    timeout_s: Option<f64>,
) -> i32 {
    execute_with_options(server, tool, args_json, allow_write, timeout_s, None, None)
}

pub fn execute_with_options(
    server: &str,
    tool: &str,
    args_json: Option<&str>,
    allow_write: bool,
    timeout_s: Option<f64>,
    output_path: Option<&Path>,
    max_output_bytes: Option<usize>,
) -> i32 {
    if let Some(n) = max_output_bytes {
        if !(MIN_MAX_OUTPUT_BYTES..=MAX_MAX_OUTPUT_BYTES).contains(&n) {
            println!(
                "{}",
                json!({
                    "ok": false,
                    "error": {
                        "code": "bad_args",
                        "message": format!("--max-output must be between {MIN_MAX_OUTPUT_BYTES} and {MAX_MAX_OUTPUT_BYTES} bytes")
                    }
                })
            );
            return EXIT_ERROR;
        }
    }
    if let Some(path) = output_path {
        if let Err(msg) = validate_output_path(path) {
            println!(
                "{}",
                json!({"ok": false, "error": {"code": "bad_output", "message": msg}})
            );
            return EXIT_ERROR;
        }
    }

    let arguments: Map<String, Value> = if let Some(raw) = args_json.filter(|s| !s.is_empty()) {
        match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                println!(
                    "{}",
                    json!({"ok": false, "error": {"code": "bad_args", "message": "--args must be a JSON object"}})
                );
                return EXIT_ERROR;
            }
            Err(e) => {
                println!(
                    "{}",
                    json!({"ok": false, "error": {"code": "bad_args", "message": e.to_string()}})
                );
                return EXIT_ERROR;
            }
        }
    } else {
        Map::new()
    };

    let started = Instant::now();
    let job = core::env_value("OKRON_JOB").filter(|s| !s.is_empty());
    let run_id = core::env_value("OKRON_RUN_ID").filter(|s| !s.is_empty());
    let emit_ctx = EmitContext {
        server,
        tool,
        job: job.as_deref(),
        run_id: run_id.as_deref(),
        output_path,
        max_output_bytes: resolve_max_output(max_output_bytes),
    };
    let emit = |payload: &Value| -> bool {
        match emit_with(payload, &emit_ctx) {
            Ok(()) => true,
            Err(err) => {
                println!(
                    "{}",
                    json!({"ok": false, "error": {"code": "output_write_failed", "message": err}})
                );
                false
            }
        }
    };

    let audit = |ok: bool, err_code: &str, write_opt: Option<bool>| {
        let mut row = json!({
            "kind": "call",
            "server": server,
            "tool": tool,
            "ok": ok,
            "ms": started.elapsed().as_millis() as u64,
            "job": job,
            "run_id": run_id,
            "error": err_code,
        });
        if let (Some(w), Some(obj)) = (write_opt, row.as_object_mut()) {
            obj.insert("write".to_string(), json!(w));
        }
        core::append_log(row);
    };

    let refuse = |code: &str, message: &str| -> i32 {
        emit(&json!({"ok": false, "error": {"code": code, "message": message}}));
        audit(false, code, None);
        EXIT_REFUSED
    };

    let spec = match mcp::load(server) {
        Ok(s) => s,
        Err(msg) => {
            emit(&json!({"ok": false, "error": {"code": "unknown_server", "message": msg}}));
            audit(false, "unknown_server", None);
            return EXIT_ERROR;
        }
    };

    let server_rw = !spec
        .get("read_only")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let (grant, role) = task_grant();
    let grant_msg = format!(
        "job {:?} does not declare allow_write=true",
        job.as_deref().unwrap_or("")
    );

    if server_rw && !allow_write {
        return refuse(
            "write_not_allowed",
            &format!("server {server} is read-write; pass --allow-write"),
        );
    }
    if server_rw && grant == Some(false) {
        return refuse("task_not_allowed", &grant_msg);
    }

    let total_timeout = timeout_s
        .unwrap_or_else(|| core::env_float("OKRON_CALL_TIMEOUT", 20.0))
        .max(0.1);
    let budget = Duration::from_secs_f64(total_timeout);

    let timeout_reply = || -> i32 {
        emit(&json!({
            "ok": false,
            "error": {"code": "timeout", "message": format!("no answer in {total_timeout:.0}s")}
        }));
        audit(false, "timeout", None);
        EXIT_TIMEOUT
    };

    let session_role = if allow_write && grant != Some(false) {
        role
    } else {
        broker::BrokerRole::ReadOnly
    };
    let session = match hub::McpSession::connect_with_role(&spec, budget, session_role) {
        Ok(s) => s,
        Err(err) => {
            if err == "timeout" || started.elapsed() >= budget {
                return timeout_reply();
            }
            emit(&json!({"ok": false, "error": {"code": "transport", "message": err}}));
            audit(false, "transport", None);
            return EXIT_ERROR;
        }
    };

    let remaining = budget.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        return timeout_reply();
    }
    let listed = match session.list_tools(remaining) {
        Ok(t) => t,
        Err(err) => {
            if err == "timeout" || started.elapsed() >= budget {
                return timeout_reply();
            }
            emit(&json!({"ok": false, "error": {"code": "transport", "message": err}}));
            audit(false, "transport", None);
            return EXIT_ERROR;
        }
    };

    let Some(found) = listed.iter().find(|t| t.name == tool) else {
        let mut names: Vec<&str> = listed.iter().map(|t| t.name.as_str()).collect();
        names.sort_unstable();
        names.truncate(8);
        let msg = format!(
            "unknown tool {tool:?} on {server} (have: {})",
            names.join(", ")
        );
        emit(&json!({"ok": false, "error": {"code": "unknown_tool", "message": msg}}));
        audit(false, "unknown_tool", None);
        return EXIT_ERROR;
    };

    let write_call = server_rw || !mcp::tool_is_read_only(&found.name, found.annotations.as_ref());
    if write_call {
        if !allow_write {
            return refuse(
                "write_not_allowed",
                &format!("tool {tool:?} is a write; pass --allow-write"),
            );
        }
        if grant == Some(false) {
            return refuse("task_not_allowed", &grant_msg);
        }
    }

    let remaining = budget.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        return timeout_reply();
    }
    let raw_result = match session.call_tool(tool, &arguments, remaining) {
        Ok(r) => r,
        Err(err) => {
            if err == "timeout" || started.elapsed() >= budget {
                return timeout_reply();
            }
            emit(&json!({"ok": false, "error": {"code": "transport", "message": err}}));
            audit(false, "transport", None);
            return EXIT_ERROR;
        }
    };

    if write_call {
        core::mark_write(run_id.as_deref(), tool);
    }
    let serialized = serialize_result(&raw_result);
    let ok = !serialized
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let emitted_ok = if ok {
        emit(&json!({"ok": true, "result": serialized}))
    } else {
        emit(&json!({"ok": false, "error": serialized}))
    };
    audit(
        ok && emitted_ok,
        if !emitted_ok {
            "output_write_failed"
        } else if ok {
            ""
        } else {
            "tool_error"
        },
        Some(write_call),
    );
    if ok && emitted_ok {
        EXIT_OK
    } else {
        EXIT_ERROR
    }
}
