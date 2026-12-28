//! 运维命令：初始化、环境体检、服务管理、补全安装、配置、Broker、沙箱、指标与审计。

use super::args::{
    AuditCommands, BrokerCommands, Cli, CompletionShell, ConfigCommands, SandboxCommands,
    ServiceCommands,
};
use crate::{agents, audit, broker, core, hub, jobs, mcp, metrics, sandbox, service, webhook};
use chrono::{DateTime, Local};
use clap::CommandFactory;
use clap_complete::generate;
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn detect_shell_from_env() -> Option<CompletionShell> {
    let sh = env::var("SHELL").ok()?;
    let base = Path::new(&sh).file_name()?.to_str()?;
    match base {
        "zsh" => Some(CompletionShell::Zsh),
        "bash" => Some(CompletionShell::Bash),
        "fish" => Some(CompletionShell::Fish),
        _ => None,
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let c_path = match std::ffi::CString::new(dir.to_string_lossy().as_bytes()) {
        Ok(c) => c,
        Err(_) => return false,
    };
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

fn default_completion_path(
    shell: CompletionShell,
    custom_dir: Option<&Path>,
) -> (PathBuf, Option<String>) {
    if let Some(dir) = custom_dir {
        let file = match shell {
            CompletionShell::Zsh => dir.join("_okron"),
            CompletionShell::Bash => dir.join("okron"),
            CompletionShell::Fish => dir.join("okron.fish"),
        };
        return (file, None);
    }

    let home = core::user_home_dir();
    match shell {
        CompletionShell::Zsh => {
            for candidate in [
                PathBuf::from("/opt/homebrew/share/zsh/site-functions"),
                PathBuf::from("/usr/local/share/zsh/site-functions"),
            ] {
                if is_dir_writable(&candidate) {
                    return (candidate.join("_okron"), None);
                }
            }
            let zfunc = home.join(".zfunc");
            let hint = format!(
                "提示: 若 ~/.zshrc 尚未包含 ~/.zfunc，请确保在 compinit 前添加: fpath=({} $fpath)",
                zfunc.display()
            );
            (zfunc.join("_okron"), Some(hint))
        }
        CompletionShell::Bash => {
            let base = env::var("XDG_DATA_HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/share"));
            (base.join("bash-completion/completions/okron"), None)
        }
        CompletionShell::Fish => {
            let base = env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"));
            (base.join("fish/completions/okron.fish"), None)
        }
    }
}

pub fn cmd_completions(
    pos_shell: Option<CompletionShell>,
    install: bool,
    opt_shell: Option<CompletionShell>,
    dir: Option<&Path>,
) -> i32 {
    let target_shell = opt_shell.or(pos_shell).or_else(|| {
        if install {
            detect_shell_from_env()
        } else {
            None
        }
    });

    let Some(shell) = target_shell else {
        eprintln!(
            "okron: 请指定目标 Shell（如 `okron completions zsh` 或 `okron completions --install --shell zsh`）"
        );
        return 2;
    };

    let mut cmd = Cli::command();
    let mut buf = Vec::new();
    generate(shell.to_clap_shell(), &mut cmd, "okron", &mut buf);

    if !install {
        let _ = io::Write::write_all(&mut io::stdout(), &buf);
        return 0;
    }

    let (dest, hint) = default_completion_path(shell, dir);
    if let Some(parent) = dest.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            eprintln!("okron: 无法创建补全目录 {}: {e}", parent.display());
            return 1;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    if let Err(e) = core::write_text_atomic(&dest, &text, 0o644) {
        eprintln!("okron: 无法写入补全脚本 {}: {e}", dest.display());
        return 1;
    }
    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o644));
    println!("completions installed ({:?}): {}", shell, dest.display());
    if let Some(h) = hint {
        println!("{h}");
    }
    0
}

fn binary_available(name: &str) -> bool {
    let Some(paths) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&paths).any(|dir| {
        let p = dir.join(name);
        fs::metadata(&p)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    })
}

fn runs_footprint(home: &Path) -> (usize, u64) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    if let Ok(jobs) = fs::read_dir(home.join("runs")) {
        for job in jobs.flatten() {
            if let Ok(entries) = fs::read_dir(job.path()) {
                for item in entries.flatten() {
                    if item.path().extension().and_then(|s| s.to_str()) == Some("json") {
                        if let Ok(meta) = item.metadata() {
                            count += 1;
                            bytes += meta.len();
                        }
                    }
                }
            }
        }
    }
    (count, bytes)
}

fn provider_version(name: &str) -> Option<String> {
    let out = Command::new(name)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(first.chars().take(80).collect())
}

fn service_units_status() -> String {
    let user_home = core::user_home_dir();
    if cfg!(target_os = "macos") {
        let user_dir = user_home.join("Library/LaunchAgents");
        let system_dir = PathBuf::from("/Library/LaunchDaemons");
        let find = |file: &str| {
            if user_dir.join(file).is_file() {
                Some("user")
            } else if system_dir.join(file).is_file() {
                Some("system")
            } else {
                None
            }
        };
        let tick = find("com.okron.tick.plist");
        let webhook = find("com.okron.webhook.plist");
        format!(
            "launchd tick={} webhook={}",
            tick.unwrap_or("missing"),
            webhook.unwrap_or("missing")
        )
    } else {
        let user_dir = env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join(".config"))
            .join("systemd/user");
        let system_dir = PathBuf::from("/etc/systemd/system");
        let find = |file: &str| {
            if user_dir.join(file).is_file() {
                Some("user")
            } else if system_dir.join(file).is_file() {
                Some("system")
            } else {
                None
            }
        };
        let tick = find("okron-tick.timer");
        let webhook = find("okron-webhook.service");
        format!(
            "systemd tick={} webhook={}",
            tick.unwrap_or("missing"),
            webhook.unwrap_or("missing")
        )
    }
}

fn oauth_cache_summary(home: &Path) -> String {
    let mut total = 0usize;
    let mut valid = 0usize;
    let mut refreshable = 0usize;
    let mut expired = 0usize;
    let mut invalid = Vec::new();
    let Ok(entries) = fs::read_dir(home.join("secrets")) else {
        return "none".to_string();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.ends_with(".oauth.json"))
        })
        .collect();
    paths.sort();
    for path in paths {
        total += 1;
        let parsed = core::read_json(&path);
        let Some(obj) = parsed.as_ref().and_then(Value::as_object) else {
            invalid.push(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("?")
                    .to_string(),
            );
            continue;
        };
        let has_access = obj
            .get("access_token")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        let expires_at = obj.get("expires_at").and_then(Value::as_i64).unwrap_or(0);
        let has_refresh = obj
            .get("refresh_token")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if has_access && (expires_at == 0 || expires_at > now + 30) {
            valid += 1;
        } else if has_refresh {
            refreshable += 1;
        } else {
            expired += 1;
        }
    }
    if total == 0 {
        return "none".to_string();
    }
    let mut parts = Vec::new();
    if valid > 0 {
        parts.push(format!("{valid} valid"));
    }
    if refreshable > 0 {
        parts.push(format!("{refreshable} expired (refreshable)"));
    }
    if expired > 0 {
        parts.push(format!("⚠ {expired} expired (login required)"));
    }
    if !invalid.is_empty() {
        parts.push(format!("⚠ invalid cache: {}", invalid.join(", ")));
    }
    parts.join(", ")
}

fn broker_doctor_summary() -> String {
    match core::broker_socket() {
        None => "not configured (HTTP MCP credentials read directly)".to_string(),
        Some(path) => match broker::ping(&path) {
            Ok(info) => format!(
                "ok (unix://{} version {})",
                path.display(),
                info.get("version").and_then(Value::as_str).unwrap_or("?")
            ),
            Err(err) => format!(
                "⚠ configured but unreachable: {}",
                core::truncate_head_chars(&err, 180)
            ),
        },
    }
}

fn sandbox_scope_summary(info: &Value) -> String {
    let setting = info.get("setting").and_then(Value::as_str).unwrap_or("?");
    if info.get("ok").and_then(Value::as_bool) != Some(true) {
        return format!(
            "⚠ {}",
            info.get("error")
                .and_then(Value::as_str)
                .unwrap_or("invalid configuration")
        );
    }
    if setting == "off" {
        return "off".to_string();
    }
    if info.get("active").and_then(Value::as_bool) == Some(true) {
        format!(
            "{setting} via {}",
            info.get("backend").and_then(Value::as_str).unwrap_or("?")
        )
    } else {
        format!(
            "⚠ {setting} unavailable: {}",
            info.get("error")
                .and_then(Value::as_str)
                .unwrap_or("no sandbox backend")
        )
    }
}

fn sandbox_doctor_summary() -> String {
    let info = sandbox::status_json();
    let gate = sandbox_scope_summary(&info);
    let hook = info
        .get("hook")
        .map(sandbox_scope_summary)
        .unwrap_or_else(|| "?".to_string());
    format!("{gate}; hook={hook}")
}

pub fn cmd_doctor(probe_mcp: bool) -> i32 {
    let _ = core::ensure_dirs();
    let home = core::home();
    let exe = env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "okron".to_string());
    println!("okron  : {}", env!("CARGO_PKG_VERSION"));
    println!("home    : {}", home.display());
    println!("binary  : {exe} (rust native)");
    let gate_paths: Vec<String> = core::gate_dirs()
        .into_iter()
        .map(|p| p.display().to_string())
        .collect();
    println!("gates   : {}", gate_paths.join(", "));
    println!("agents  : {}", agents::load_all().len());
    println!("mcp     : {}", mcp::load_all(false).len());
    let all_jobs = jobs::load_all(false);
    let tz_jobs = all_jobs
        .iter()
        .filter(|j| {
            j.get("timezone")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
        .count();
    println!("jobs    : {} (timezone={})", all_jobs.len(), tz_jobs);

    let probe = home.join(".doctor-write");
    match fs::write(&probe, "ok").and_then(|_| fs::remove_file(&probe)) {
        Ok(()) => println!("writable: yes"),
        Err(exc) => println!("writable: NO — {exc}"),
    }

    let mut secret_files = Vec::new();
    if let Ok(entries) = fs::read_dir(home.join("secrets")) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if p.is_file() && !fname.starts_with('.') {
                secret_files.push(p);
            }
        }
    }
    let mut loose = Vec::new();
    for path in &secret_files {
        if let Ok(meta) = fs::metadata(path) {
            if (meta.permissions().mode() & 0o077) != 0 {
                if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                    loose.push(name.to_string());
                }
            }
        }
    }
    if !loose.is_empty() {
        println!(
            "secrets : ⚠ world/group-readable: {} (chmod 600)",
            loose.join(", ")
        );
    } else {
        println!(
            "secrets : {}",
            if secret_files.is_empty() {
                "none"
            } else {
                "ok"
            }
        );
    }

    println!("hub sdk : built-in (stdio + streamable http)");

    let tick_log = home.join("tick.log");
    if let Ok(meta) = fs::metadata(&tick_log) {
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let now_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let age = now_s.saturating_sub(mtime);
        let suffix = if age > 300 { " ⚠ looks stopped" } else { "" };
        println!("timer   : last tick {age}s ago{suffix}");
    } else {
        println!("timer   : no tick.log (not scheduled yet)");
    }

    println!("webhook : {}", webhook::doctor_summary());
    println!("oauth   : {}", oauth_cache_summary(&home));
    println!("broker  : {}", broker_doctor_summary());
    println!("sandbox : {}", sandbox_doctor_summary());
    if probe_mcp {
        for spec in mcp::load_all(false) {
            let Some(name) = spec.get("name").and_then(Value::as_str) else {
                continue;
            };
            match hub::probe_server(name, Some(3.0)) {
                Ok(info) => println!(
                    "mcp-probe: {name} ok tools={} resources={} prompts={}",
                    info.get("tools").and_then(Value::as_u64).unwrap_or(0),
                    info.get("resources").and_then(Value::as_u64).unwrap_or(0),
                    info.get("prompts").and_then(Value::as_u64).unwrap_or(0),
                ),
                Err(err) => println!("mcp-probe: {name} ⚠ {err}"),
            }
        }
    }
    let alert_cmd = core::alert_command();
    let alert_source = if env::var("OKRON_ALERT_COMMAND")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        " (from env)"
    } else {
        ""
    };
    println!(
        "alerts  : {}",
        if alert_cmd.is_some() {
            format!("configured{alert_source}")
        } else {
            "not configured (okron config set alert_command ...)".to_string()
        }
    );
    let (run_count, run_bytes) = runs_footprint(&home);
    println!(
        "runs    : {run_count} record(s), {} KB (runs_keep={})",
        run_bytes / 1024,
        core::runs_keep()
    );
    println!("services: {}", service_units_status());
    let providers: Vec<String> = ["hermes", "opencode", "claude", "codex", "qodercli"]
        .iter()
        .map(|name| {
            if !binary_available(name) {
                format!("{name}=missing")
            } else if let Some(version) = provider_version(name) {
                format!("{name}={version}")
            } else {
                format!("{name}=ok")
            }
        })
        .collect();
    println!("agents  : providers {}", providers.join(" | "));

    let mut defect_count = 0usize;
    if let Ok(kinds) = fs::read_dir(home.join("internal").join("defects")) {
        for k in kinds.flatten() {
            if let Ok(items) = fs::read_dir(k.path()) {
                for item in items.flatten() {
                    if item.path().extension().and_then(|s| s.to_str()) == Some("json") {
                        defect_count += 1;
                    }
                }
            }
        }
    }
    if defect_count > 0 {
        println!(
            "defects : ⚠ {defect_count} invalid definition(s) — see *_invalid alerts in log.jsonl"
        );
    }
    0
}

pub fn cmd_service(cmd: ServiceCommands) -> i32 {
    let (action, opts_res) = match cmd {
        ServiceCommands::Enable { common } => ("enable", common.into_options(false)),
        ServiceCommands::Disable { common, remove } => ("disable", common.into_options(remove)),
        ServiceCommands::Start { common } => ("start", common.into_options(false)),
        ServiceCommands::Stop { common } => ("stop", common.into_options(false)),
        ServiceCommands::Restart { common } => ("restart", common.into_options(false)),
        ServiceCommands::Status { common } => ("status", common.into_options(false)),
    };
    match opts_res.and_then(|opts| service::execute(action, &opts)) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("okron: {err}");
            1
        }
    }
}

pub fn cmd_init() -> i32 {
    if let Err(err) = core::ensure_dirs() {
        eprintln!("okron: {err}");
        return 1;
    }
    let home = core::home();
    println!("home: {}", home.display());
    if let Ok(entries) = fs::read_dir(&home) {
        let mut subs: Vec<String> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        subs.sort();
        for sub in subs {
            println!("  {sub}/");
        }
    }
    0
}

pub fn cmd_config(cmd: ConfigCommands) -> i32 {
    match cmd {
        ConfigCommands::Show => {
            let cfg = core::config_load();
            println!(
                "{}",
                serde_json::to_string_pretty(&Value::Object(cfg)).unwrap_or_default()
            );
            0
        }
        ConfigCommands::Set { key, value } => match core::config_set(&key, &value) {
            Ok(_) => {
                println!("config {key} updated");
                0
            }
            Err(err) => {
                eprintln!("okron: {err}");
                2
            }
        },
        ConfigCommands::Unset { key } => match core::config_unset(&key) {
            Ok(_) => {
                println!("config {key} removed");
                0
            }
            Err(err) => {
                eprintln!("okron: {err}");
                2
            }
        },
    }
}

pub fn cmd_broker(cmd: BrokerCommands) -> i32 {
    match cmd {
        BrokerCommands::Serve { socket } => {
            let path = socket
                .or_else(core::broker_socket)
                .unwrap_or_else(broker::default_socket_path);
            match broker::serve(&path) {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("okron: {err}");
                    1
                }
            }
        }
        BrokerCommands::Status { socket } => {
            let path = socket
                .or_else(core::broker_socket)
                .unwrap_or_else(broker::default_socket_path);
            match broker::ping(&path) {
                Ok(info) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "socket": path,
                            "version": info.get("version").cloned().unwrap_or(Value::Null),
                        }))
                        .unwrap_or_default()
                    );
                    0
                }
                Err(err) => {
                    eprintln!("okron: {err}");
                    1
                }
            }
        }
    }
}

pub fn cmd_sandbox(cmd: SandboxCommands) -> i32 {
    match cmd {
        SandboxCommands::Status => {
            let info = sandbox::status_json();
            println!(
                "{}",
                serde_json::to_string_pretty(&info).unwrap_or_default()
            );
            if info.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                2
            }
        }
    }
}

pub fn cmd_metrics() -> i32 {
    print!("{}", metrics::render_prometheus());
    0
}

pub fn cmd_audit(cmd: AuditCommands) -> i32 {
    match cmd {
        AuditCommands::Summary { since, until } => {
            let now = Local::now();
            let parse_bound = |raw: Option<String>| -> Result<Option<DateTime<Local>>, String> {
                match raw {
                    Some(text) => audit::parse_time_bound(&text, now).map(Some),
                    None => Ok(None),
                }
            };
            let since_dt = match parse_bound(since) {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("okron: {err}");
                    return 2;
                }
            };
            let until_dt = match parse_bound(until) {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("okron: {err}");
                    return 2;
                }
            };
            let filter = audit::AuditFilter {
                since: since_dt,
                until: until_dt,
                ..audit::AuditFilter::default()
            };
            match audit::summary(&filter) {
                Ok(value) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_default()
                    );
                    0
                }
                Err(err) => {
                    eprintln!("okron: {err}");
                    1
                }
            }
        }
        AuditCommands::Export {
            since,
            until,
            kind,
            job,
            gate,
            code,
            limit,
            pretty,
        } => {
            if limit < 0 {
                eprintln!("okron: --limit must be >= 0");
                return 2;
            }
            let now = Local::now();
            let since_dt = match since {
                Some(raw) => match audit::parse_time_bound(&raw, now) {
                    Ok(dt) => Some(dt),
                    Err(err) => {
                        eprintln!("okron: {err}");
                        return 2;
                    }
                },
                None => None,
            };
            let until_dt = match until {
                Some(raw) => match audit::parse_time_bound(&raw, now) {
                    Ok(dt) => Some(dt),
                    Err(err) => {
                        eprintln!("okron: {err}");
                        return 2;
                    }
                },
                None => None,
            };
            if let Some(ref j) = job {
                if !agents::name_re().is_match(j) {
                    eprintln!("okron: bad job name {j:?}");
                    return 2;
                }
            }
            let filter = audit::AuditFilter {
                since: since_dt,
                until: until_dt,
                kind: kind.filter(|s| !s.is_empty()),
                job: job.filter(|s| !s.is_empty()),
                gate: gate.filter(|s| !s.is_empty()),
                code: code.filter(|s| !s.is_empty()),
                limit: if limit > 0 {
                    Some(limit as usize)
                } else {
                    None
                },
            };
            match audit::export(&filter) {
                Ok(rows) => {
                    if pretty {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&Value::Array(rows)).unwrap_or_default()
                        );
                    } else {
                        for row in rows {
                            println!("{}", serde_json::to_string(&row).unwrap_or_default());
                        }
                    }
                    0
                }
                Err(err) => {
                    eprintln!("okron: {err}");
                    1
                }
            }
        }
    }
}
