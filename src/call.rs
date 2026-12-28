//! 门控侧一次性 MCP 调用（`okron call`）：工具级只读默认、双重写授权保护、输出截断与调用审计。

use crate::{broker, core, hub, jobs, mcp};
use serde_json::{json, Map, Value};
use std::time::{Duration, Instant};

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_REFUSED: i32 = 2;
pub const EXIT_TIMEOUT: i32 = 3;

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

fn minimal_truncated(ok: bool, limit: usize) -> String {
    serde_json::to_string(&json!({
        "ok": ok,
        "truncated": true,
        "error": {
            "code": "output_too_large",
            "message": format!("output exceeded {limit} chars"),
        }
    }))
    .unwrap_or_default()
}

fn shrink_output(payload: &Value, limit: usize) -> String {
    let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let Some(mut obj) = payload.as_object().cloned() else {
        return minimal_truncated(ok, limit);
    };
    obj.insert("truncated".to_string(), json!(true));
    let Some(mut result) = obj.get("result").and_then(Value::as_object).cloned() else {
        return minimal_truncated(ok, limit);
    };

    if let Some(structured) = result.get("structured") {
        if !structured.is_null() {
            let sz = serde_json::to_string(structured)
                .map(|s| s.chars().count())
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
    shell.insert("result".to_string(), Value::Object(empty_res));
    let shell_len = serde_json::to_string(&shell)
        .map(|s| s.chars().count())
        .unwrap_or(0);
    let mut budget = limit.saturating_sub(shell_len + 64).max(256);

    let mut kept: Vec<Value> = Vec::new();
    let mut dropped = 0usize;
    for block in blocks {
        let chunk_len = serde_json::to_string(&block)
            .map(|s| s.chars().count())
            .unwrap_or(0);
        if chunk_len <= budget {
            kept.push(block);
            budget -= chunk_len;
            continue;
        }
        if kept.is_empty() && block.get("type").and_then(Value::as_str) == Some("text") {
            let room = budget.saturating_sub(40).max(64);
            let txt = block.get("text").and_then(Value::as_str).unwrap_or("");
            let clipped = core::truncate_head_chars(txt, room);
            kept.push(json!({"type": "text", "text": format!("{clipped}…")}));
            budget = 0;
            continue;
        }
        dropped += 1;
    }

    result.insert("content".to_string(), Value::Array(kept.clone()));
    result.insert("dropped_blocks".to_string(), json!(dropped));
    obj.insert("result".to_string(), Value::Object(result.clone()));

    for _ in 0..3 {
        let text = serde_json::to_string(&obj).unwrap_or_default();
        let len = text.chars().count();
        if len <= limit {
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
            .to_string();
        let cur_len = cur.chars().count();
        if cur_len <= 64 {
            break;
        }
        let over = len - limit;
        let next_len = cur_len.saturating_sub(over + 32).max(64);
        let clipped = core::truncate_head_chars(&cur, next_len);
        *first = json!({"type": "text", "text": format!("{clipped}…")});
        result.insert("content".to_string(), Value::Array(kept.clone()));
        obj.insert("result".to_string(), Value::Object(result.clone()));
    }
    minimal_truncated(ok, limit)
}

fn emit(payload: &Value) {
    let max_output = core::env_int("OKRON_CALL_MAX_OUTPUT", 8192).max(256) as usize;
    let text = serde_json::to_string(payload).unwrap_or_default();
    if text.chars().count() <= max_output {
        println!("{text}");
    } else {
        println!("{}", shrink_output(payload, max_output));
    }
}

pub fn execute(
    server: &str,
    tool: &str,
    args_json: Option<&str>,
    allow_write: bool,
    timeout_s: Option<f64>,
) -> i32 {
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
    if ok {
        emit(&json!({"ok": true, "result": serialized}));
    } else {
        emit(&json!({"ok": false, "error": serialized}));
    }
    audit(ok, if ok { "" } else { "tool_error" }, Some(write_call));
    if ok {
        EXIT_OK
    } else {
        EXIT_ERROR
    }
}
