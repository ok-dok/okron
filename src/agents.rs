//! Agent Harness 注册表、强类型定义模型、内置预设、单遍占位符展开与 CLI / ACP 执行分发。

use crate::{acp, core, permissions};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDef {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_prompt_mode")]
    pub prompt_mode: String,
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default = "default_permission_policy")]
    pub permission_policy: String,
    #[serde(default)]
    pub permission_allow: Vec<String>,
    #[serde(default)]
    pub env: Map<String, Value>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default = "default_timeout_s")]
    pub timeout_s: i64,
    #[serde(default)]
    pub mcp_hub: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub description: String,
}

fn default_prompt_mode() -> String {
    "argv".to_string()
}

fn default_protocol() -> String {
    "cli".to_string()
}

fn default_permission_policy() -> String {
    "read".to_string()
}

fn default_timeout_s() -> i64 {
    1800
}

fn default_enabled() -> bool {
    true
}

impl AgentDef {
    pub fn from_map(spec: &Map<String, Value>) -> Result<Self, String> {
        let name = spec
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !name_re().is_match(&name) {
            return Err(format!(
                "okron: bad agent name {name:?} (lowercase letters, digits, - or _)"
            ));
        }
        let command = spec
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if command.is_empty() {
            return Err("okron: agent needs --command".to_string());
        }
        let protocol = check_protocol(spec.get("protocol"))?;
        check_hub(spec, &protocol)?;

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

        let prompt_mode = spec
            .get("prompt_mode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("argv")
            .to_string();
        if prompt_mode != "argv" && prompt_mode != "stdin" {
            return Err("okron: --prompt-mode must be argv or stdin".to_string());
        }
        if protocol == "cli"
            && prompt_mode == "argv"
            && !args.iter().any(|a| a.contains("{{prompt}}"))
        {
            return Err("okron: argv mode needs '{{prompt}}' somewhere in --args".to_string());
        }
        if protocol == "acp" && args.iter().any(|a| a.contains("{{prompt}}")) {
            return Err("okron: ACP prompt is sent via session/prompt, not --args".to_string());
        }

        let permission_mode = spec
            .get("permission_mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let permission_policy =
            permissions::normalize_policy(spec.get("permission_policy").and_then(Value::as_str))
                .map_err(|e| format!("okron: {e}"))?;
        let permission_allow = permissions::normalize_allow_value(spec.get("permission_allow"))
            .map_err(|e| format!("okron: {e}"))?;
        permissions::validate_allow_for_policy(&permission_policy, &permission_allow)
            .map_err(|e| format!("okron: {e}"))?;

        let mut env_map = Map::new();
        match spec.get("env") {
            Some(Value::Object(obj)) => {
                for (k, v) in obj {
                    let s = match v {
                        Value::String(st) => st.clone(),
                        other => other.to_string(),
                    };
                    env_map.insert(k.clone(), Value::String(s));
                }
            }
            Some(Value::Array(arr)) => {
                for item in arr {
                    if let Value::Object(obj) = item {
                        for (k, v) in obj {
                            let s = match v {
                                Value::String(st) => st.clone(),
                                other => other.to_string(),
                            };
                            env_map.insert(k.clone(), Value::String(s));
                        }
                    } else {
                        let text = item.as_str().unwrap_or("");
                        let Some((k, v)) = text.split_once('=') else {
                            return Err(format!("okron: bad --env {text:?} (want K=V)"));
                        };
                        if k.is_empty() {
                            return Err(format!("okron: bad --env {text:?} (want K=V)"));
                        }
                        env_map.insert(k.to_string(), Value::String(v.to_string()));
                    }
                }
            }
            _ => {}
        }

        let timeout_s = spec
            .get("timeout_s")
            .and_then(Value::as_i64)
            .filter(|&t| t > 0)
            .unwrap_or(1800);
        let cwd = spec
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let mcp_hub = spec
            .get("mcp_hub")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let enabled = spec.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let description = spec
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        Ok(Self {
            name,
            command,
            args,
            prompt_mode,
            protocol,
            permission_mode,
            permission_policy,
            permission_allow,
            env: env_map,
            cwd,
            timeout_s,
            mcp_hub,
            enabled,
            description,
        })
    }

    pub fn into_map(self) -> Map<String, Value> {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }
}

pub fn name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{0,63}$").unwrap())
}

pub fn preset_names() -> &'static [&'static str] {
    &[
        "claude",
        "codex",
        "echo",
        "hermes",
        "hermes-acp",
        "opencode-acp",
        "qoder-acp",
    ]
}

pub fn load_preset(name: &str) -> Option<Map<String, Value>> {
    let val = match name {
        "claude" => json!({
            "name": "claude",
            "command": "claude",
            "args": ["-p", "{{prompt}}"],
            "prompt_mode": "argv",
            "description": "Claude Code headless (-p)"
        }),
        "codex" => json!({
            "name": "codex",
            "command": "codex",
            "args": ["exec", "{{prompt}}"],
            "prompt_mode": "argv",
            "description": "Codex CLI exec"
        }),
        "hermes" => json!({
            "name": "hermes",
            "command": "hermes",
            "args": ["chat", "-q", "{{prompt}}"],
            "prompt_mode": "argv",
            "description": "Hermes Agent one-shot"
        }),
        "hermes-acp" => json!({
            "name": "hermes-acp",
            "protocol": "acp",
            "command": "hermes",
            "args": ["acp"],
            "permission_policy": "read",
            "description": "Hermes Agent ACP"
        }),
        "opencode-acp" => json!({
            "name": "opencode-acp",
            "protocol": "acp",
            "command": "opencode",
            "args": ["acp"],
            "permission_policy": "read",
            "description": "OpenCode ACP"
        }),
        "qoder-acp" => json!({
            "name": "qoder-acp",
            "protocol": "acp",
            "command": "qodercli",
            "args": ["--acp"],
            "permission_policy": "read",
            "description": "Qoder CLI ACP"
        }),
        "echo" => json!({
            "name": "echo",
            "command": "/bin/cat",
            "args": [],
            "prompt_mode": "stdin",
            "description": "测试用：把提示词原样输出"
        }),
        _ => return None,
    };
    val.as_object().cloned()
}

pub fn agent_path(name: &str) -> PathBuf {
    core::home().join("agents").join(format!("{name}.json"))
}

fn check_protocol(value: Option<&Value>) -> Result<String, String> {
    let raw = value
        .and_then(Value::as_str)
        .unwrap_or("cli")
        .trim()
        .to_lowercase();
    let proto = if raw.is_empty() {
        "cli".to_string()
    } else {
        raw
    };
    if proto != "cli" && proto != "acp" {
        return Err("okron: agent protocol must be cli or acp".to_string());
    }
    Ok(proto)
}

fn check_hub(spec: &Map<String, Value>, protocol: &str) -> Result<(), String> {
    let Some(hub_val) = spec.get("mcp_hub") else {
        return Ok(());
    };
    if hub_val.is_null() {
        return Ok(());
    }
    let hub_str = hub_val.as_str().unwrap_or("");
    if protocol != "acp" || (hub_str != "gate" && hub_str != "agent") {
        return Err("okron: --mcp-hub requires ACP and a gate or agent profile".to_string());
    }
    Ok(())
}

pub fn load(name: &str) -> Result<Map<String, Value>, String> {
    if !name_re().is_match(name) {
        return Err(format!("okron: bad agent name {name:?}"));
    }
    let path = agent_path(name);
    if !path.exists() {
        return Err(format!("okron: unknown agent {name:?} (okron agent list)"));
    }
    let data = core::load_definition(&path)
        .map_err(|e| format!("okron: agent {name:?} is invalid: {e}"))?;
    let def =
        AgentDef::from_map(&data).map_err(|e| format!("okron: agent {name:?} is invalid: {e}"))?;
    let _ = def;
    Ok(data)
}

pub fn load_all() -> Vec<Map<String, Value>> {
    let mut out = Vec::new();
    let dir = core::home().join("agents");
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
                core::note_problem("agent", &stem, &err);
                continue;
            }
        };
        if let Err(err) = AgentDef::from_map(&data) {
            core::note_problem("agent", &stem, err.trim_start_matches("okron: "));
            continue;
        }
        core::clear_problem("agent", &stem);
        out.push(data);
    }
    out
}

pub fn validate(spec: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    AgentDef::from_map(spec).map(AgentDef::into_map)
}

pub fn add(spec: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let _ = core::ensure_dirs();
    let validated = validate(spec)?;
    let name = validated["name"].as_str().unwrap();
    core::write_json(&agent_path(name), &validated)
        .map_err(|e| format!("okron: failed to write agent: {e}"))?;
    core::append_log(json!({"kind": "agent", "action": "add", "agent": name}));
    Ok(validated)
}

pub fn remove(name: &str) -> bool {
    if !name_re().is_match(name) {
        return false;
    }
    let path = agent_path(name);
    let existed = path.exists();
    let _ = fs::remove_file(&path);
    if existed {
        core::append_log(json!({"kind": "agent", "action": "remove", "agent": name}));
    }
    existed
}

/// 单遍替换 `{{placeholder}}`，未知占位符展开为空，不二次扫描注入值。
pub fn expand(template: &str, values: &HashMap<String, String>) -> String {
    static PLACEHOLDER_RE: OnceLock<Regex> = OnceLock::new();
    let re = PLACEHOLDER_RE.get_or_init(|| Regex::new(r"\{\{([a-z0-9_]+)\}\}").unwrap());
    re.replace_all(template, |caps: &regex::Captures| {
        values.get(&caps[1]).cloned().unwrap_or_default()
    })
    .into_owned()
}

pub fn spawn(
    agent: &Map<String, Value>,
    prompt: &str,
    values: Option<&HashMap<String, String>>,
    timeout_s: Option<f64>,
) -> Map<String, Value> {
    spawn_interruptible(agent, prompt, values, timeout_s, None)
}

pub fn spawn_interruptible(
    agent: &Map<String, Value>,
    prompt: &str,
    values: Option<&HashMap<String, String>>,
    timeout_s: Option<f64>,
    should_interrupt: Option<&dyn Fn() -> Option<String>>,
) -> Map<String, Value> {
    let _ = core::ensure_dirs();
    let mut vals = values.cloned().unwrap_or_default();
    vals.entry("prompt".to_string())
        .or_insert_with(|| prompt.to_string());

    if agent.get("protocol").and_then(Value::as_str) == Some("acp") {
        return acp::run_acp(agent, prompt, Some(&vals), timeout_s);
    }

    let command = expand(
        agent.get("command").and_then(Value::as_str).unwrap_or(""),
        &vals,
    )
    .trim()
    .to_string();
    let mut argv = vec![command.clone()];
    if let Some(Value::Array(args)) = agent.get("args") {
        for a in args {
            let s = a.as_str().unwrap_or("");
            argv.push(expand(s, &vals));
        }
    }
    let stdin_data = if agent.get("prompt_mode").and_then(Value::as_str) == Some("stdin") {
        Some(prompt.as_bytes().to_vec())
    } else {
        None
    };

    let mut cmd = Command::new(&command);
    if argv.len() > 1 {
        cmd.args(&argv[1..]);
    }
    if let Some(cwd) = agent
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        cmd.current_dir(expand(cwd, &vals));
    }
    if let Some(Value::Object(env_obj)) = agent.get("env") {
        for (k, v) in env_obj {
            cmd.env(k, expand(v.as_str().unwrap_or(""), &vals));
        }
    }
    let job = vals.get("job").cloned().unwrap_or_default();
    let run_id = vals.get("run_id").cloned().unwrap_or_default();
    cmd.env("OKRON_JOB", &job);
    cmd.env("OKRON_RUN_ID", &run_id);
    if let Some(mcp_srvs) = vals.get("mcp_servers").filter(|s| !s.is_empty()) {
        cmd.env("OKRON_MCP_SERVERS", mcp_srvs);
    }

    let timeout = timeout_s
        .or_else(|| agent.get("timeout_s").and_then(Value::as_f64))
        .unwrap_or(1800.0)
        .max(0.1);

    let out = match crate::process::run_command(
        cmd,
        stdin_data,
        Duration::from_secs_f64(timeout),
        crate::process::DEFAULT_MAX_CAPTURE_BYTES,
        true,
        should_interrupt,
    ) {
        Ok(o) => o,
        Err(exc) => {
            return json!({
                "status": "error",
                "exit": -1,
                "ms": 0,
                "stdout": "",
                "stderr": exc.to_string(),
                "argv": argv,
                "truncated": false,
                "protocol": "cli",
            })
            .as_object()
            .cloned()
            .unwrap()
        }
    };

    let (status, rc) = if let Some(ref reason) = out.interrupted {
        (reason.as_str(), -15)
    } else if out.timed_out {
        ("timeout", 124)
    } else {
        (
            if out.returncode == 0 { "ok" } else { "error" },
            out.returncode,
        )
    };
    let (stdout, out_trunc) = core::truncate_tail_chars(&out.stdout, 8000);
    let (stderr, err_trunc) = core::truncate_tail_chars(&out.stderr, 4000);

    json!({
        "status": status,
        "exit": rc,
        "ms": out.ms,
        "stdout": stdout,
        "stderr": stderr,
        "argv": argv,
        "truncated": out.stdout_truncated || out.stderr_truncated || out_trunc || err_trunc,
        "cleanup_unconfirmed": out.cleanup_unconfirmed,
        "protocol": "cli",
    })
    .as_object()
    .cloned()
    .unwrap()
}
