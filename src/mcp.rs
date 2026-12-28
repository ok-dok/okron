//! MCP 上游服务定义注册表、强类型定义模型与工具级只读启发式判定。

use crate::core;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerDef {
    pub name: String,
    pub transport: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Map<String, Value>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: Map<String, Value>,
    #[serde(default = "default_true")]
    pub read_only: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub connect_timeout: Option<f64>,
    #[serde(default)]
    pub call_timeout: Option<f64>,
    #[serde(default)]
    pub oauth: Option<Value>,
    #[serde(default)]
    pub description: String,
}

fn default_true() -> bool {
    true
}

impl McpServerDef {
    pub fn from_map(spec: &Map<String, Value>) -> Result<Self, String> {
        let name = spec
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !name_re().is_match(&name) {
            return Err(format!("okron: bad server name {name:?}"));
        }
        if name.contains("__") {
            return Err(
                "okron: server name must not contain '__' (reserved for tool namespacing)"
                    .to_string(),
            );
        }
        let transport = check_transport(spec)?;
        let command = spec
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let url = spec
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if transport == "stdio" && command.is_none() {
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
                        .ok_or_else(|| {
                            format!("okron: {key} must be between 0.1 and 3600 seconds")
                        })?;
                    Ok(Some(n))
                }
                _ => Ok(None),
            }
        };
        let connect_timeout = timeout_field("connect_timeout")?;
        let call_timeout = timeout_field("call_timeout")?;
        let oauth = match spec.get("oauth") {
            Some(v) if !v.is_null() => {
                let obj = v
                    .as_object()
                    .ok_or_else(|| "okron: oauth must be an object".to_string())?;
                const KEYS: [&str; 6] = [
                    "token_url",
                    "authorization_url",
                    "issuer",
                    "client_id",
                    "scopes",
                    "redirect_uri",
                ];
                for key in obj.keys() {
                    if !KEYS.contains(&key.as_str()) {
                        return Err(format!(
                            "okron: oauth has unknown key {key:?} (supported: {})",
                            KEYS.join(", ")
                        ));
                    }
                }
                for key in [
                    "token_url",
                    "authorization_url",
                    "issuer",
                    "client_id",
                    "redirect_uri",
                ] {
                    if let Some(field) = obj.get(key) {
                        if !field.is_string()
                            || field.as_str().map(str::trim).unwrap_or("").is_empty()
                        {
                            return Err(format!("okron: oauth.{key} must be a non-empty string"));
                        }
                    }
                }
                let has_http_url = url
                    .as_deref()
                    .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://"));
                if obj.get("token_url").is_none() && obj.get("issuer").is_none() && !has_http_url {
                    return Err(
                        "okron: oauth requires token_url, issuer, or http(s) url for automatic discovery"
                            .to_string(),
                    );
                }
                if obj.get("client_id").is_none() {
                    return Err("okron: oauth requires client_id".to_string());
                }
                if let Some(scopes) = obj.get("scopes") {
                    match scopes {
                        Value::String(s) if !s.trim().is_empty() => {}
                        Value::Array(arr) => {
                            if arr.iter().any(|x| {
                                !x.is_string() || x.as_str().unwrap_or("").trim().is_empty()
                            }) {
                                return Err("okron: oauth.scopes must contain non-empty strings"
                                    .to_string());
                            }
                        }
                        _ => {
                            return Err("okron: oauth.scopes must be a string or array of strings"
                                .to_string())
                        }
                    }
                }
                if transport != "http" {
                    return Err("okron: oauth is only supported for http transport".to_string());
                }
                Some(Value::Object(obj.clone()))
            }
            _ => None,
        };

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

        let mut env = Map::new();
        match spec.get("env") {
            Some(Value::Object(obj)) => {
                for (k, v) in obj {
                    env.insert(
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
                    env.insert(k.to_string(), Value::String(v.to_string()));
                }
            }
            _ => {}
        }

        let mut headers = Map::new();
        match spec.get("headers") {
            Some(Value::Object(obj)) => {
                for (k, v) in obj {
                    headers.insert(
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
                    headers.insert(k.trim().to_string(), Value::String(v.trim().to_string()));
                }
            }
            _ => {}
        }

        Ok(Self {
            name,
            transport,
            command,
            args,
            env,
            url,
            headers,
            read_only: spec
                .get("read_only")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            enabled: spec.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            connect_timeout,
            call_timeout,
            oauth,
            description: spec
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
    }

    pub fn into_map(self) -> Map<String, Value> {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }
}

const WRITE_TOKENS: &[&str] = &[
    "write",
    "create",
    "update",
    "delete",
    "remove",
    "set",
    "add",
    "put",
    "patch",
    "post",
    "import",
    "upload",
    "send",
    "publish",
    "exec",
    "execute",
    "run",
    "eval",
    "shell",
    "bash",
    "sh",
    "cmd",
    "sql",
    "apply",
    "approve",
    "reject",
    "cancel",
    "close",
    "reopen",
    "drop",
    "truncate",
    "move",
    "rename",
    "copy",
    "fork",
    "clone",
    "grant",
    "revoke",
    "enable",
    "disable",
    "reset",
    "submit",
    "commit",
    "push",
    "merge",
    "rebase",
    "revert",
    "deploy",
    "rollback",
    "start",
    "stop",
    "restart",
    "kill",
    "terminate",
    "reboot",
    "assign",
    "unassign",
    "lock",
    "unlock",
    "ban",
    "unban",
    "archive",
    "unarchive",
    "restore",
    "sync",
    "save",
    "insert",
    "upsert",
    "modify",
    "edit",
    "replace",
    "clear",
    "purge",
    "flush",
    "wipe",
    "destroy",
    "trigger",
    "invoke",
    "dispatch",
    "mark",
    "append",
    "attach",
    "detach",
    "unlink",
    "install",
    "uninstall",
    "upgrade",
];

const READ_TOKENS: &[&str] = &[
    "get",
    "list",
    "read",
    "search",
    "find",
    "query",
    "fetch",
    "view",
    "show",
    "describe",
    "inspect",
    "count",
    "check",
    "status",
    "ping",
    "health",
    "lookup",
    "grep",
    "stat",
    "exists",
    "diff",
    "log",
    "logs",
    "history",
    "version",
    "help",
    "info",
    "whoami",
    "me",
    "echo",
    "cat",
    "head",
    "tail",
    "ls",
    "tree",
    "parse",
    "validate",
    "verify",
    "explain",
    "analyze",
    "summary",
    "summarize",
    "metrics",
    "audit",
    "browse",
    "watch",
    "poll",
];

pub fn name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_.-]{0,63}$").unwrap())
}

fn tokenize_tool_name(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for i in 0..chars.len() {
        let ch = chars[i];
        if !ch.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if !cur.is_empty() && ch.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_is_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_is_lower)
            {
                tokens.push(std::mem::take(&mut cur));
            }
        }
        cur.push(ch.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub fn tool_is_read_only(name: &str, annotations: Option<&Value>) -> bool {
    if let Some(Value::Object(ann)) = annotations {
        if ann.get("destructiveHint").and_then(Value::as_bool) == Some(true) {
            return false;
        }
        if let Some(hint) = ann.get("readOnlyHint").and_then(Value::as_bool) {
            return hint;
        }
    }
    let tokens = tokenize_tool_name(name);
    if tokens.is_empty() {
        return false;
    }
    if tokens.iter().any(|t| WRITE_TOKENS.contains(&t.as_str())) {
        return false;
    }
    let first = tokens[0].as_str();
    let last = tokens[tokens.len() - 1].as_str();
    READ_TOKENS.contains(&first) || READ_TOKENS.contains(&last)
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
    McpServerDef::from_map(spec).map(McpServerDef::into_map)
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
