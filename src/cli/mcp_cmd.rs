//! MCP 上游管理、OAuth 登录、内置 Hub 服务与一次性工具调用命令。

use super::args::McpCommands;
use crate::{call, core, hub, mcp, oauth};
use serde_json::{json, Map, Value};

pub fn cmd_mcp(cmd: McpCommands) -> i32 {
    match cmd {
        McpCommands::List => {
            let specs = mcp::load_all(false);
            if specs.is_empty() {
                println!("no mcp servers registered (okron mcp add <name> --command ...)");
                return 0;
            }
            println!("{:20} {:10} {:40} ro", "name", "transport", "target");
            for s in specs {
                let name = s.get("name").and_then(Value::as_str).unwrap_or("");
                let tr = s.get("transport").and_then(Value::as_str).unwrap_or("");
                let target = if let Some(u) = s
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    u.to_string()
                } else {
                    let c = s.get("command").and_then(Value::as_str).unwrap_or("");
                    let a = s
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    format!("{c} {a}")
                };
                let target_col = core::truncate_head_chars(&target, 40);
                let ro = if s.get("read_only").and_then(Value::as_bool).unwrap_or(true) {
                    "yes"
                } else {
                    "no"
                };
                println!("{name:20} {tr:10} {target_col:40} {ro}");
            }
            0
        }
        McpCommands::Remove { name } => {
            println!(
                "{}",
                if mcp::remove(&name) {
                    "removed"
                } else {
                    "not found"
                }
            );
            0
        }
        McpCommands::Add {
            name,
            command,
            args,
            url,
            transport,
            env: env_vec,
            header,
            read_write,
            description,
            connect_timeout,
            call_timeout,
            oauth_token_url,
            oauth_authorization_url,
            oauth_issuer,
            oauth_client_id,
            oauth_scopes,
            oauth_redirect_uri,
        } => {
            let mut spec = Map::new();
            spec.insert("name".to_string(), json!(name));
            if let Some(c) = command {
                spec.insert("command".to_string(), json!(c));
            }
            if let Some(a) = args {
                spec.insert("args".to_string(), json!(a));
            }
            if let Some(u) = url {
                spec.insert("url".to_string(), json!(u));
            }
            if let Some(t) = transport {
                spec.insert("transport".to_string(), json!(t));
            }
            spec.insert("env".to_string(), json!(env_vec));
            spec.insert("headers".to_string(), json!(header));
            spec.insert("read_only".to_string(), json!(!read_write));
            if let Some(d) = description {
                spec.insert("description".to_string(), json!(d));
            }
            if let Some(t) = connect_timeout {
                spec.insert("connect_timeout".to_string(), json!(t));
            }
            if let Some(t) = call_timeout {
                spec.insert("call_timeout".to_string(), json!(t));
            }
            let mut oauth_map = Map::new();
            if let Some(v) = oauth_token_url {
                oauth_map.insert("token_url".to_string(), json!(v));
            }
            if let Some(v) = oauth_authorization_url {
                oauth_map.insert("authorization_url".to_string(), json!(v));
            }
            if let Some(v) = oauth_issuer {
                oauth_map.insert("issuer".to_string(), json!(v));
            }
            if let Some(v) = oauth_client_id {
                oauth_map.insert("client_id".to_string(), json!(v));
            }
            if let Some(v) = oauth_scopes {
                oauth_map.insert("scopes".to_string(), json!(v));
            }
            if let Some(v) = oauth_redirect_uri {
                oauth_map.insert("redirect_uri".to_string(), json!(v));
            }
            if !oauth_map.is_empty() {
                spec.insert("oauth".to_string(), Value::Object(oauth_map));
            }
            match mcp::add(&spec) {
                Ok(saved) => {
                    println!(
                        "mcp {} registered ({})",
                        saved.get("name").and_then(Value::as_str).unwrap_or(""),
                        saved.get("transport").and_then(Value::as_str).unwrap_or("")
                    );
                    0
                }
                Err(err) => {
                    eprintln!("{err}");
                    1
                }
            }
        }
        McpCommands::OAuth {
            name,
            client_secret,
            refresh_token,
            no_browser,
        } => {
            let spec = match mcp::load(&name) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("{err}");
                    return 1;
                }
            };
            let opts = oauth::LoginOptions {
                client_secret,
                refresh_token,
                no_browser,
            };
            match oauth::login(&name, &spec, &opts) {
                Ok(summary) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&summary).unwrap_or_default()
                    );
                    0
                }
                Err(err) => {
                    eprintln!("okron: {err}");
                    1
                }
            }
        }
        McpCommands::Serve {
            profile,
            servers,
            require,
        } => hub::serve_with_options(&profile, servers.as_deref(), require.as_deref()),
    }
}

pub fn cmd_call(
    server: &str,
    tool: &str,
    args: Option<&str>,
    allow_write: bool,
    timeout: Option<f64>,
    output: Option<&std::path::Path>,
    max_output: Option<i64>,
) -> i32 {
    if let Some(t) = timeout {
        if t <= 0.0 {
            eprintln!("okron: --timeout must be > 0");
            return 2;
        }
    }
    let max_output_bytes = match max_output {
        Some(n)
            if !(call::MIN_MAX_OUTPUT_BYTES as i64..=call::MAX_MAX_OUTPUT_BYTES as i64)
                .contains(&n) =>
        {
            eprintln!(
                "okron: --max-output must be between {} and {} bytes",
                call::MIN_MAX_OUTPUT_BYTES,
                call::MAX_MAX_OUTPUT_BYTES
            );
            return 2;
        }
        Some(n) => Some(n as usize),
        None => None,
    };
    call::execute_with_options(
        server,
        tool,
        args,
        allow_write,
        timeout,
        output,
        max_output_bytes,
    )
}
