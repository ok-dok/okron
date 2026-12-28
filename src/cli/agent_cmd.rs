//! Agent 注册、查看、删除与测试命令。

use super::args::AgentCommands;
use crate::{acp, agents, core};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;

pub fn cmd_agent(cmd: AgentCommands) -> i32 {
    match cmd {
        AgentCommands::List => {
            let specs = agents::load_all();
            if specs.is_empty() {
                println!("no agents registered (okron agent add <name> --preset claude)");
                return 0;
            }
            println!("{:16} {:8} {:56} mcp", "name", "protocol", "command + args");
            for s in specs {
                let name = s.get("name").and_then(Value::as_str).unwrap_or("");
                let proto = s.get("protocol").and_then(Value::as_str).unwrap_or("cli");
                let command = s.get("command").and_then(Value::as_str).unwrap_or("");
                let args_str = s
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let line = core::truncate_head_chars(&format!("{command} {args_str}"), 56);
                let mcp_col = s
                    .get("mcp_hub")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("-");
                println!("{name:16} {proto:8} {line:56} {mcp_col}");
            }
            0
        }
        AgentCommands::Show { name } => match agents::load(&name) {
            Ok(spec) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&spec).unwrap_or_default()
                );
                0
            }
            Err(err) => {
                eprintln!("{err}");
                1
            }
        },
        AgentCommands::Remove { name } => {
            println!(
                "{}",
                if agents::remove(&name) {
                    "removed"
                } else {
                    "not found"
                }
            );
            0
        }
        AgentCommands::Add(a) => {
            let base = if let Some(ref p) = a.preset {
                let Some(preset_map) = agents::load_preset(p) else {
                    eprintln!("okron: unknown preset {p:?}");
                    return 1;
                };
                preset_map
            } else {
                let mut m = Map::new();
                m.insert("name".to_string(), json!(a.name));
                m
            };

            let mut allow: Vec<String> = Vec::new();
            if let Some(ref pa) = a.permission_allow {
                allow.extend(pa.iter().cloned());
            }
            if let Some(ref at) = a.allow_tool {
                allow.extend(at.iter().map(|i| format!("tool:{i}")));
            }
            if let Some(ref ac) = a.allow_command {
                allow.extend(ac.iter().map(|i| format!("command:{i}")));
            }
            let allow_specified =
                a.permission_allow.is_some() || a.allow_tool.is_some() || a.allow_command.is_some();

            let mut spec = Map::new();
            spec.insert("name".to_string(), json!(a.name));
            if let Some(cmd) = a.command.or_else(|| {
                base.get("command")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            }) {
                spec.insert("command".to_string(), json!(cmd));
            }
            if let Some(args_vec) = a.args {
                spec.insert("args".to_string(), json!(args_vec));
            } else if let Some(b_args) = base.get("args") {
                spec.insert("args".to_string(), b_args.clone());
            }
            if let Some(pm) = a.prompt_mode.or_else(|| {
                base.get("prompt_mode")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            }) {
                spec.insert("prompt_mode".to_string(), json!(pm));
            }
            if let Some(pr) = a.protocol.or_else(|| {
                base.get("protocol")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            }) {
                spec.insert("protocol".to_string(), json!(pr));
            }
            if let Some(pmode) = a.permission_mode.or_else(|| {
                base.get("permission_mode")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            }) {
                spec.insert("permission_mode".to_string(), json!(pmode));
            }
            if let Some(ppol) = a.permission_policy.or_else(|| {
                base.get("permission_policy")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            }) {
                spec.insert("permission_policy".to_string(), json!(ppol));
            }
            if allow_specified {
                spec.insert("permission_allow".to_string(), json!(allow));
            } else if let Some(b_allow) = base.get("permission_allow") {
                spec.insert("permission_allow".to_string(), b_allow.clone());
            }
            spec.insert("env".to_string(), json!(a.env));
            if let Some(cwd) = a.cwd {
                spec.insert("cwd".to_string(), json!(cwd));
            }
            if let Some(t) = a.timeout {
                spec.insert("timeout_s".to_string(), json!(t));
            }
            if let Some(mh) = a.mcp_hub {
                spec.insert("mcp_hub".to_string(), json!(mh));
            } else if let Some(b_mh) = base.get("mcp_hub") {
                spec.insert("mcp_hub".to_string(), b_mh.clone());
            }
            if let Some(desc) = a.description.or_else(|| {
                base.get("description")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            }) {
                spec.insert("description".to_string(), json!(desc));
            }

            match agents::add(&spec) {
                Ok(saved) => {
                    let sname = saved.get("name").and_then(Value::as_str).unwrap_or("");
                    println!(
                        "agent {sname} registered → {}",
                        agents::agent_path(sname).display()
                    );
                    0
                }
                Err(err) => {
                    eprintln!("{err}");
                    1
                }
            }
        }
        AgentCommands::Test {
            name,
            exec,
            prompt,
            stream,
        } => {
            let spec = match agents::load(&name) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("{err}");
                    return 1;
                }
            };
            let mut values = HashMap::new();
            for k in ["prompt", "job", "run_id", "gate_context"] {
                values.insert(k.to_string(), format!("<{k}>"));
            }
            let mut argv = vec![spec
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()];
            if let Some(Value::Array(arr)) = spec.get("args") {
                for item in arr {
                    argv.push(agents::expand(item.as_str().unwrap_or(""), &values));
                }
            }
            let preview = json!({
                "argv": argv,
                "protocol": spec.get("protocol").and_then(Value::as_str).unwrap_or("cli"),
                "prompt_mode": spec.get("prompt_mode"),
                "permission_mode": spec.get("permission_mode"),
                "permission_policy": spec.get("permission_policy"),
                "permission_allow": spec.get("permission_allow").cloned().unwrap_or_else(|| json!([])),
                "mcp_hub": spec.get("mcp_hub"),
                "timeout_s": spec.get("timeout_s"),
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&preview).unwrap_or_default()
            );
            if exec {
                let p = prompt.as_deref().unwrap_or("ping");
                let res = if stream && spec.get("protocol").and_then(Value::as_str) == Some("acp") {
                    let sink: acp::UpdateSink = Arc::new(|update: &Map<String, Value>| {
                        if let Some(line) = acp::update_summary_line(update) {
                            eprintln!("{line}");
                            let _ = std::io::stderr().flush();
                        }
                    });
                    let mut runner = acp::AcpRunner::new(None);
                    runner.call_with_sink(&spec, p, None, None, None, Some(sink))
                } else {
                    agents::spawn(&spec, p, None, None)
                };
                let summary = json!({
                    "status": res.get("status"),
                    "exit": res.get("exit"),
                    "ms": res.get("ms"),
                    "stdout": res.get("stdout"),
                    "stderr": res.get("stderr"),
                    "protocol": res.get("protocol"),
                    "session_id": res.get("session_id"),
                    "stop_reason": res.get("stop_reason"),
                    "attachments": res.get("attachments"),
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&summary).unwrap_or_default()
                );
            }
            0
        }
    }
}
