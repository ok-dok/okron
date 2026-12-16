//! Agent Harness 注册表、内置预设、单遍占位符展开与 CLI / ACP 执行分发。

use crate::{acp, core, permissions};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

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
            "mcp_target": "claude",
            "description": "Claude Code headless (-p)"
        }),
        "codex" => json!({
            "name": "codex",
            "command": "codex",
            "args": ["exec", "{{prompt}}"],
            "prompt_mode": "argv",
            "mcp_target": "codex",
            "description": "Codex CLI exec"
        }),
        "hermes" => json!({
            "name": "hermes",
            "command": "hermes",
            "args": ["chat", "-q", "{{prompt}}"],
            "prompt_mode": "argv",
            "mcp_target": "hermes",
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
            "mcp_target": null,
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
    if spec
        .get("mcp_target")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return Err("okron: choose either --mcp-hub or --mcp-target".to_string());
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
    let Some(agent_name) = data.get("name").and_then(Value::as_str) else {
        return Err(format!(
            "okron: agent {name:?} is invalid: name missing or invalid"
        ));
    };
    if !name_re().is_match(agent_name) {
        return Err(format!(
            "okron: agent {name:?} is invalid: name missing or invalid"
        ));
    }
    if data
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .is_empty()
    {
        return Err(format!("okron: agent {name:?} is invalid: command missing"));
    }
    let proto = check_protocol(data.get("protocol"))
        .map_err(|e| format!("okron: agent {name:?} is invalid: {e}"))?;
    check_hub(&data, &proto).map_err(|e| format!("okron: agent {name:?} is invalid: {e}"))?;
    let policy =
        permissions::normalize_policy(data.get("permission_policy").and_then(Value::as_str))
            .map_err(|e| format!("okron: agent {name:?} is invalid: {e}"))?;
    let allow = permissions::normalize_allow_value(data.get("permission_allow"))
        .map_err(|e| format!("okron: agent {name:?} is invalid: {e}"))?;
    permissions::validate_allow_for_policy(&policy, &allow)
        .map_err(|e| format!("okron: agent {name:?} is invalid: {e}"))?;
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
        let Some(name) = data.get("name").and_then(Value::as_str) else {
            core::note_problem("agent", &stem, "name missing or invalid");
            continue;
        };
        if !name_re().is_match(name) {
            core::note_problem("agent", &stem, "name missing or invalid");
            continue;
        }
        if data
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            core::note_problem("agent", &stem, "command missing");
            continue;
        }
        let valid = check_protocol(data.get("protocol")).and_then(|proto| {
            check_hub(&data, &proto)?;
            let policy = permissions::normalize_policy(
                data.get("permission_policy").and_then(Value::as_str),
            )
            .map_err(|e| format!("okron: {e}"))?;
            let allow = permissions::normalize_allow_value(data.get("permission_allow"))
                .map_err(|e| format!("okron: {e}"))?;
            permissions::validate_allow_for_policy(&policy, &allow)
                .map_err(|e| format!("okron: {e}"))
        });
        if let Err(err) = valid {
            core::note_problem("agent", &stem, err.trim_start_matches("okron: "));
            continue;
        }
        core::clear_problem("agent", &stem);
        out.push(data);
    }
    out
}

pub fn validate(spec: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let name = spec.get("name").and_then(Value::as_str).unwrap_or("");
    if !name_re().is_match(name) {
        return Err(format!(
            "okron: bad agent name {name:?} (lowercase letters, digits, - or _)"
        ));
    }
    let command = spec
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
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

    let mode = spec
        .get("prompt_mode")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("argv");
    if mode != "argv" && mode != "stdin" {
        return Err("okron: --prompt-mode must be argv or stdin".to_string());
    }
    if protocol == "cli" && mode == "argv" && !args.iter().any(|a| a.contains("{{prompt}}")) {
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
        .map(Value::from)
        .unwrap_or(Value::Null);
    let mcp_target = spec
        .get("mcp_target")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(Value::from)
        .unwrap_or(Value::Null);
    let mcp_hub = spec
        .get("mcp_hub")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(Value::from)
        .unwrap_or(Value::Null);
    let enabled = spec.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let description = spec
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");

    let val = json!({
        "name": name,
        "command": command,
        "args": args,
        "prompt_mode": mode,
        "protocol": protocol,
        "permission_mode": permission_mode,
        "permission_policy": permission_policy,
        "permission_allow": permission_allow,
        "env": env_map,
        "cwd": cwd,
        "timeout_s": timeout_s,
        "mcp_target": mcp_target,
        "mcp_hub": mcp_hub,
        "enabled": enabled,
        "description": description,
    });
    Ok(val.as_object().cloned().unwrap())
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
        Some(prompt.to_string())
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
    for k in ["OKRON_JOB", "OKCRON_JOB", "OKDO_JOB"] {
        cmd.env(k, &job);
    }
    for k in ["OKRON_RUN_ID", "OKCRON_RUN_ID", "OKDO_RUN_ID"] {
        cmd.env(k, &run_id);
    }
    if let Some(mcp_cfg) = vals.get("mcp_config").filter(|s| !s.is_empty()) {
        for k in ["OKRON_MCP_CONFIG", "OKCRON_MCP_CONFIG", "OKDO_MCP_CONFIG"] {
            cmd.env(k, mcp_cfg);
        }
    }

    cmd.stdin(if stdin_data.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    let timeout = timeout_s
        .or_else(|| agent.get("timeout_s").and_then(Value::as_f64))
        .unwrap_or(1800.0)
        .max(0.1);
    let started = Instant::now();

    let mut child = match cmd.spawn() {
        Ok(c) => c,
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

    if let Some(input) = stdin_data {
        if let Some(mut stdin_pipe) = child.stdin.take() {
            thread::spawn(move || {
                let _ = stdin_pipe.write_all(input.as_bytes());
            });
        }
    }

    let pid = child.id() as i32;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stdout_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stderr_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = started + Duration::from_secs_f64(timeout);
    let mut timed_out = false;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    unsafe {
                        libc::killpg(pid, libc::SIGKILL);
                    }
                    let _ = child.kill();
                    break child.wait().ok();
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break None,
        }
    };

    let out_raw = out_handle.join().unwrap_or_default();
    let err_raw = err_handle.join().unwrap_or_default();
    let ms = started.elapsed().as_millis() as u64;
    let (status, rc) = if timed_out {
        ("timeout", 124)
    } else {
        let code = exit_status.and_then(|s| s.code()).unwrap_or(-1);
        (if code == 0 { "ok" } else { "error" }, code)
    };
    let (stdout, out_trunc) = core::truncate_tail_chars(&out_raw, 8000);
    let (stderr, err_trunc) = core::truncate_tail_chars(&err_raw, 4000);

    json!({
        "status": status,
        "exit": rc,
        "ms": ms,
        "stdout": stdout,
        "stderr": stderr,
        "argv": argv,
        "truncated": out_trunc || err_trunc,
        "protocol": "cli",
    })
    .as_object()
    .cloned()
    .unwrap()
}
