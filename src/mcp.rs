//! MCP 上游服务定义注册表、工具级只读启发式判定与客户端配置导出。

use crate::core;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

const WRITE_TOKENS: &[&str] = &[
    "write", "create", "update", "delete", "remove", "set", "add", "put", "patch", "post",
    "import", "upload", "send", "publish", "exec", "execute", "run", "apply", "approve", "reject",
    "cancel", "close", "drop", "move", "rename", "grant", "revoke", "enable", "disable", "reset",
    "submit", "commit", "push", "merge", "deploy", "start", "stop", "restart", "kill", "assign",
    "archive", "restore", "sync", "save", "insert", "upsert", "modify", "edit", "replace", "clear",
    "purge", "trigger", "invoke", "mark",
];

const WRITE_SUFFIX_TOKENS: &[&str] = &["write", "update", "delete", "create", "remove", "upsert"];

pub fn name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_.-]{0,63}$").unwrap())
}

pub fn tool_is_read_only(name: &str, annotations: Option<&Value>) -> bool {
    if let Some(Value::Object(ann)) = annotations {
        if let Some(hint) = ann.get("readOnlyHint").and_then(Value::as_bool) {
            return hint;
        }
        if ann.get("destructiveHint").and_then(Value::as_bool) == Some(true) {
            return false;
        }
    }
    let base = name
        .rsplit_once("__")
        .map(|(_, r)| r)
        .unwrap_or(name)
        .to_lowercase();
    static SPLIT_RE: OnceLock<Regex> = OnceLock::new();
    let re = SPLIT_RE.get_or_init(|| Regex::new(r"[^a-z0-9]+").unwrap());
    let tokens: Vec<&str> = re.split(&base).filter(|t| !t.is_empty()).collect();
    if tokens.is_empty() {
        return true;
    }
    let first = tokens[0];
    let last = *tokens.last().unwrap();
    !(WRITE_TOKENS.contains(&first) || WRITE_SUFFIX_TOKENS.contains(&last))
}

pub fn server_path(name: &str) -> PathBuf {
    core::home().join("mcp").join(format!("{name}.json"))
}

fn validate_server_name(name: &str) -> Result<(), String> {
    if !name_re().is_match(name) {
        return Err(format!("okron: bad server name {name:?}"));
    }
    if name.contains("__") {
        return Err(
            "okron: server name must not contain '__' (reserved for tool namespacing)".to_string(),
        );
    }
    Ok(())
}

pub fn load(name: &str) -> Result<Map<String, Value>, String> {
    validate_server_name(name)?;
    let path = server_path(name);
    if !path.exists() {
        return Err(format!(
            "okron: unknown mcp server {name:?} (okron mcp list)"
        ));
    }
    let data = core::load_definition(&path)
        .map_err(|e| format!("okron: mcp server {name:?} is invalid: {e}"))?;
    let Some(sname) = data.get("name").and_then(Value::as_str) else {
        return Err(format!(
            "okron: mcp server {name:?} is invalid: name missing or invalid"
        ));
    };
    if !name_re().is_match(sname) {
        return Err(format!(
            "okron: mcp server {name:?} is invalid: name missing or invalid"
        ));
    }
    Ok(data)
}

pub fn load_all(only_enabled: bool) -> Vec<Map<String, Value>> {
    let mut out = Vec::new();
    let dir = core::home().join("mcp");
    let Ok(entries) = fs::read_dir(&dir) else {
        return out;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    paths.sort();

    for path in paths {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let data = match core::load_definition(&path) {
            Ok(d) => d,
            Err(err) => {
                core::note_problem("mcp", &stem, &err);
                continue;
            }
        };
        let Some(name) = data.get("name").and_then(Value::as_str) else {
            core::note_problem("mcp", &stem, "name missing or invalid");
            continue;
        };
        if !name_re().is_match(name) {
            core::note_problem("mcp", &stem, "name missing or invalid");
            continue;
        }
        if only_enabled && !data.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            continue;
        }
        core::clear_problem("mcp", &stem);
        out.push(data);
    }
    out
}

pub fn check_transport(spec: &Map<String, Value>) -> Result<String, String> {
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
        let sname = spec.get("name").and_then(Value::as_str).unwrap_or("?");
        return Err(format!(
            "okron: mcp server {sname:?} uses removed transport {transport:?}; re-add it with --transport http (HTTP+SSE deprecated 2025-03-26)"
        ));
    }
    Ok(transport.to_string())
}

pub fn validate(spec: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let name = spec.get("name").and_then(Value::as_str).unwrap_or("");
    if !name_re().is_match(name) {
        return Err(format!("okron: bad server name {name:?}"));
    }
    if name.contains("__") {
        return Err(
            "okron: server name must not contain '__' (reserved for tool namespacing)".to_string(),
        );
    }
    let transport = check_transport(spec)?;
    let cmd = spec
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let url = spec
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if transport == "stdio" && cmd.is_none() {
        return Err("okron: stdio server needs --command".to_string());
    }
    if transport == "http" && url.is_none() {
        return Err("okron: http server needs --url".to_string());
    }
    let timeout_field = |key: &str| -> Result<Option<f64>, String> {
        match spec.get(key) {
            Some(v) if !v.is_null() => {
                let n = v
                    .as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.1 && *n <= 3600.0)
                    .ok_or_else(|| format!("okron: {key} must be between 0.1 and 3600 seconds"))?;
                Ok(Some(n))
            }
            _ => Ok(None),
        }
    };
    let connect_timeout = timeout_field("connect_timeout")?;
    let call_timeout = timeout_field("call_timeout")?;

    let raw_args: Vec<String> = match spec.get("args") {
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    };
    let args = core::normalize_args(&raw_args);

    let mut env_map = Map::new();
    match spec.get("env") {
        Some(Value::Object(obj)) => {
            for (k, v) in obj {
                env_map.insert(
                    k.clone(),
                    Value::String(
                        v.as_str()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| v.to_string()),
                    ),
                );
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                let s = item.as_str().unwrap_or("");
                let Some((k, v)) = s.split_once('=') else {
                    return Err(format!("okron: bad --env {s:?} (want K=V)"));
                };
                if k.is_empty() {
                    return Err(format!("okron: bad --env {s:?} (want K=V)"));
                }
                env_map.insert(k.to_string(), Value::String(v.to_string()));
            }
        }
        _ => {}
    }

    let mut headers_map = Map::new();
    match spec.get("headers") {
        Some(Value::Object(obj)) => {
            for (k, v) in obj {
                headers_map.insert(
                    k.clone(),
                    Value::String(
                        v.as_str()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| v.to_string()),
                    ),
                );
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                let s = item.as_str().unwrap_or("");
                let Some((k, v)) = s.split_once(':') else {
                    return Err(format!("okron: bad --header {s:?} (want 'Name: value')"));
                };
                if k.trim().is_empty() {
                    return Err(format!("okron: bad --header {s:?} (want 'Name: value')"));
                }
                headers_map.insert(k.trim().to_string(), Value::String(v.trim().to_string()));
            }
        }
        _ => {}
    }

    let val = json!({
        "name": name,
        "transport": transport,
        "command": cmd,
        "args": args,
        "env": env_map,
        "url": url,
        "headers": headers_map,
        "read_only": spec.get("read_only").and_then(Value::as_bool).unwrap_or(true),
        "enabled": spec.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        "connect_timeout": connect_timeout,
        "call_timeout": call_timeout,
        "description": spec.get("description").and_then(Value::as_str).unwrap_or(""),
    });
    Ok(val.as_object().cloned().unwrap())
}

pub fn add(spec: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let _ = core::ensure_dirs();
    let validated = validate(spec)?;
    let name = validated["name"].as_str().unwrap();
    core::write_json(&server_path(name), &validated)
        .map_err(|e| format!("okron: failed to write mcp server: {e}"))?;
    core::append_log(json!({"kind": "mcp", "action": "add", "server": name}));
    Ok(validated)
}

pub fn remove(name: &str) -> bool {
    if validate_server_name(name).is_err() {
        return false;
    }
    let path = server_path(name);
    let existed = path.exists();
    let _ = fs::remove_file(&path);
    if existed {
        core::append_log(json!({"kind": "mcp", "action": "remove", "server": name}));
    }
    existed
}

// ------------------------------------------------------------------ 导出（保留以兼容旧配置）

fn plain_entry(s: &Map<String, Value>) -> Value {
    if s.get("transport").and_then(Value::as_str) == Some("stdio") {
        let mut entry = Map::new();
        entry.insert(
            "command".to_string(),
            s.get("command").cloned().unwrap_or(Value::Null),
        );
        entry.insert(
            "args".to_string(),
            s.get("args").cloned().unwrap_or_else(|| json!([])),
        );
        if let Some(Value::Object(env_obj)) = s.get("env") {
            if !env_obj.is_empty() {
                entry.insert("env".to_string(), Value::Object(env_obj.clone()));
            }
        }
        Value::Object(entry)
    } else {
        let mut entry = Map::new();
        entry.insert(
            "type".to_string(),
            s.get("transport").cloned().unwrap_or_else(|| json!("http")),
        );
        entry.insert(
            "url".to_string(),
            s.get("url").cloned().unwrap_or(Value::Null),
        );
        if let Some(Value::Object(hdrs)) = s.get("headers") {
            if !hdrs.is_empty() {
                entry.insert("headers".to_string(), Value::Object(hdrs.clone()));
            }
        }
        Value::Object(entry)
    }
}

fn toml_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) == 0x7F => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn toml_key(name: &str) -> String {
    static BARE_RE: OnceLock<Regex> = OnceLock::new();
    let re = BARE_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]+$").unwrap());
    if re.is_match(name) {
        name.to_string()
    } else {
        toml_str(name)
    }
}

pub fn export(target: &str, only_readonly: bool) -> Result<String, String> {
    if !["claude", "generic", "codex", "hermes"].contains(&target) {
        return Err(format!(
            "okron: unknown target {target:?} (claude|generic|codex|hermes)"
        ));
    }
    let servers: Vec<Map<String, Value>> = load_all(true)
        .into_iter()
        .filter(|s| !only_readonly || s.get("read_only").and_then(Value::as_bool).unwrap_or(true))
        .collect();
    for s in &servers {
        check_transport(s)?;
    }

    match target {
        "claude" | "generic" => {
            let mut map = Map::new();
            for s in &servers {
                let name = s.get("name").and_then(Value::as_str).unwrap_or("");
                map.insert(name.to_string(), plain_entry(s));
            }
            serde_json::to_string_pretty(&json!({"mcpServers": map})).map_err(|e| e.to_string())
        }
        "codex" => {
            let mut lines = Vec::new();
            for s in &servers {
                let name = s.get("name").and_then(Value::as_str).unwrap_or("");
                lines.push(format!("[mcp_servers.{}]", toml_key(name)));
                if s.get("transport").and_then(Value::as_str) == Some("stdio") {
                    let cmd = s.get("command").and_then(Value::as_str).unwrap_or("");
                    lines.push(format!("command = {}", toml_str(cmd)));
                    if let Some(Value::Array(args)) = s.get("args") {
                        if !args.is_empty() {
                            let items: Vec<String> = args
                                .iter()
                                .map(|a| toml_str(a.as_str().unwrap_or("")))
                                .collect();
                            lines.push(format!("args = [{}]", items.join(", ")));
                        }
                    }
                    if let Some(Value::Object(env_obj)) = s.get("env") {
                        if !env_obj.is_empty() {
                            let pairs: Vec<String> = env_obj
                                .iter()
                                .map(|(k, v)| {
                                    format!(
                                        "{} = {}",
                                        toml_str(k),
                                        toml_str(v.as_str().unwrap_or(""))
                                    )
                                })
                                .collect();
                            lines.push(format!("env = {{ {} }}", pairs.join(", ")));
                        }
                    }
                } else {
                    let url = s.get("url").and_then(Value::as_str).unwrap_or("");
                    lines.push(format!("url = {}", toml_str(url)));
                    if let Some(Value::Object(hdrs)) = s.get("headers") {
                        if !hdrs.is_empty() {
                            let pairs: Vec<String> = hdrs
                                .iter()
                                .map(|(k, v)| {
                                    format!(
                                        "{} = {}",
                                        toml_key(k),
                                        toml_str(v.as_str().unwrap_or(""))
                                    )
                                })
                                .collect();
                            lines.push(format!("http_headers = {{ {} }}", pairs.join(", ")));
                        }
                    }
                }
                lines.push(String::new());
            }
            Ok(format!("{}\n", lines.join("\n").trim_end()))
        }
        "hermes" => {
            let mut lines = vec!["mcp_servers:".to_string()];
            for s in &servers {
                let name = s.get("name").and_then(Value::as_str).unwrap_or("");
                let enabled = s.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                lines.push(format!("  {name}:"));
                lines.push(format!(
                    "    enabled: {}",
                    if enabled { "true" } else { "false" }
                ));
                if s.get("transport").and_then(Value::as_str) == Some("stdio") {
                    let cmd = s.get("command").and_then(Value::as_str).unwrap_or("");
                    lines.push(format!(
                        "    command: {}",
                        serde_json::to_string(cmd).unwrap_or_default()
                    ));
                    if let Some(Value::Array(args)) = s.get("args") {
                        if !args.is_empty() {
                            lines.push(format!(
                                "    args: {}",
                                serde_json::to_string(args).unwrap_or_default()
                            ));
                        }
                    }
                    if let Some(Value::Object(env_obj)) = s.get("env") {
                        if !env_obj.is_empty() {
                            lines.push(format!(
                                "    env: {}",
                                serde_json::to_string(env_obj).unwrap_or_default()
                            ));
                        }
                    }
                } else {
                    let url = s.get("url").and_then(Value::as_str).unwrap_or("");
                    lines.push(format!(
                        "    url: {}",
                        serde_json::to_string(url).unwrap_or_default()
                    ));
                    if let Some(Value::Object(hdrs)) = s.get("headers") {
                        if !hdrs.is_empty() {
                            lines.push(format!(
                                "    headers: {}",
                                serde_json::to_string(hdrs).unwrap_or_default()
                            ));
                        }
                    }
                }
            }
            Ok(format!("{}\n", lines.join("\n")))
        }
        _ => unreachable!(),
    }
}

pub fn write_generated(target: &str, only_readonly: bool) -> Result<PathBuf, String> {
    let _ = core::ensure_dirs();
    let text = export(target, only_readonly)?;
    let suffix = match target {
        "claude" | "generic" => "json",
        "codex" => "toml",
        "hermes" => "yaml",
        _ => "json",
    };
    let path = core::home()
        .join("generated")
        .join(format!("mcp.{target}.{suffix}"));
    core::write_text_atomic(&path, &text, 0o600)
        .map_err(|e| format!("okron: failed to write generated config: {e}"))?;
    Ok(path)
}
