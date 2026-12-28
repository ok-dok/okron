//! 可选的门控与钩子执行沙箱（macOS `sandbox-exec` / Linux `bwrap`）。
//!
//! 默认关闭（`gate_sandbox=off` / `hook_sandbox=off`）保持完全兼容；启用后进程
//! 只能读取普通文件、写入临时目录与 `$OKRON_HOME/state|locks|run|log.jsonl`，
//! 无法读取 `$OKRON_HOME/secrets`（含 OAuth 缓存），也无法改写任务/门控/MCP
//! 定义与配置。后端不可用时 fail-closed，不会静默回退为无沙箱执行。

use crate::core;
use serde_json::{json, Value};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Gate,
    Hook,
}

impl Scope {
    fn env_key(self) -> &'static str {
        match self {
            Scope::Gate => "OKRON_GATE_SANDBOX",
            Scope::Hook => "OKRON_HOOK_SANDBOX",
        }
    }
    fn config_key(self) -> &'static str {
        match self {
            Scope::Gate => "gate_sandbox",
            Scope::Hook => "hook_sandbox",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off,
    Auto,
    SandboxExec,
    Bwrap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    SandboxExec,
    Bwrap,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Auto => "auto",
            Mode::SandboxExec => "sandbox-exec",
            Mode::Bwrap => "bwrap",
        }
    }
}

impl Backend {
    fn as_str(self) -> &'static str {
        match self {
            Backend::SandboxExec => "sandbox-exec",
            Backend::Bwrap => "bwrap",
        }
    }
}

fn parse_mode(raw: &str, key: &str) -> Result<Mode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "disabled" | "none" => Ok(Mode::Off),
        "auto" => Ok(Mode::Auto),
        "sandbox-exec" | "sandbox_exec" => Ok(Mode::SandboxExec),
        "bwrap" | "bubblewrap" => Ok(Mode::Bwrap),
        other => Err(format!(
            "invalid {key} {other:?} (supported: off, auto, sandbox-exec, bwrap)"
        )),
    }
}

fn configured_mode_name_for(scope: Scope) -> Result<String, String> {
    let key = scope.config_key();
    let raw = match env::var(scope.env_key()) {
        Ok(v) if !v.trim().is_empty() => v,
        _ => core::config_load()
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("off")
            .to_string(),
    };
    parse_mode(&raw, key).map(|m| m.as_str().to_string())
}

pub fn configured_mode_name() -> Result<String, String> {
    configured_mode_name_for(Scope::Gate)
}

fn configured_mode(scope: Scope) -> Result<Mode, String> {
    configured_mode_name_for(scope).and_then(|s| parse_mode(&s, scope.config_key()))
}

fn which(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        let cand = dir.join(name);
        if let Ok(meta) = fs::metadata(&cand) {
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return Some(cand);
            }
        }
    }
    None
}

fn resolve_backend(scope: Scope, mode: Mode) -> Result<Option<Backend>, String> {
    let key = scope.config_key();
    match mode {
        Mode::Off => Ok(None),
        Mode::Auto => {
            #[cfg(target_os = "macos")]
            {
                if Path::new("/usr/bin/sandbox-exec").is_file() {
                    return Ok(Some(Backend::SandboxExec));
                }
                Err(format!(
                    "{key}=auto: /usr/bin/sandbox-exec is not available"
                ))
            }
            #[cfg(target_os = "linux")]
            {
                if which("bwrap").is_some() {
                    return Ok(Some(Backend::Bwrap));
                }
                Err(format!(
                    "{key}=auto: bubblewrap (bwrap) not found in PATH; install bubblewrap or set {key}=off"
                ))
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            {
                let _ = key;
                Err(format!("{key}=auto: unsupported OS (only macOS/Linux)"))
            }
        }
        Mode::SandboxExec => {
            if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file() {
                Ok(Some(Backend::SandboxExec))
            } else {
                Err(format!(
                    "{key}=sandbox-exec requires macOS /usr/bin/sandbox-exec"
                ))
            }
        }
        Mode::Bwrap => match which("bwrap") {
            Some(_) => Ok(Some(Backend::Bwrap)),
            None => Err(format!("{key}=bwrap: bwrap not found in PATH")),
        },
    }
}

fn backend_path(backend: Backend) -> Result<PathBuf, String> {
    match backend {
        Backend::SandboxExec => {
            let p = PathBuf::from("/usr/bin/sandbox-exec");
            if p.is_file() {
                Ok(p)
            } else {
                Err("/usr/bin/sandbox-exec not found".to_string())
            }
        }
        Backend::Bwrap => which("bwrap").ok_or_else(|| "bwrap not found in PATH".to_string()),
    }
}

fn status_for(scope: Scope) -> Value {
    let setting = match configured_mode_name_for(scope) {
        Ok(s) => s,
        Err(err) => return json!({"ok": false, "error": err}),
    };
    match configured_mode(scope) {
        Err(err) => json!({"ok": false, "setting": setting, "error": err}),
        Ok(mode) => match resolve_backend(scope, mode) {
            Ok(backend) => json!({
                "ok": true,
                "setting": setting,
                "backend": backend.map(Backend::as_str),
                "available": backend.is_some(),
                "active": backend.is_some(),
            }),
            Err(err) => json!({
                "ok": true,
                "setting": setting,
                "backend": Value::Null,
                "available": false,
                "active": false,
                "error": err,
            }),
        },
    }
}

/// `okron sandbox status` 输出：顶层保留 gate 字段（兼容），新增 `hook` 对象；顶层 `ok` 为两者逻辑与。
pub fn status_json() -> Value {
    let gate = status_for(Scope::Gate);
    let hook = status_for(Scope::Hook);
    let gate_ok = gate.get("ok").and_then(Value::as_bool) == Some(true);
    let hook_ok = hook.get("ok").and_then(Value::as_bool) == Some(true);
    let mut map = match gate {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    map.insert("ok".to_string(), json!(gate_ok && hook_ok));
    map.insert("hook".to_string(), hook);
    Value::Object(map)
}

fn validate_no_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("sandbox refused symlink path {}", path.display()))
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("cannot inspect {}: {err}", path.display())),
    }
}

fn validate_home_paths(home: &Path) -> Result<(), String> {
    validate_no_symlink(home)?;
    for name in [
        "state",
        "secrets",
        "internal",
        "run",
        "locks",
        "log.jsonl",
        "log.jsonl.1",
        "log.jsonl.2",
        "log.jsonl.3",
    ] {
        validate_no_symlink(&home.join(name))?;
    }
    Ok(())
}

fn canonical_ish(path: &Path) -> PathBuf {
    if let Ok(p) = fs::canonicalize(path) {
        return p;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(p) = fs::canonicalize(parent) {
            return p.join(name);
        }
    }
    path.to_path_buf()
}

fn sbpl_escape(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn broker_socket_if_present() -> Option<PathBuf> {
    let sock = core::broker_socket().unwrap_or_else(crate::broker::default_socket_path);
    match fs::symlink_metadata(&sock) {
        Ok(meta) if meta.file_type().is_socket() => Some(sock),
        _ => None,
    }
}

fn macos_profile(home: &Path) -> String {
    let raw_home = core::home();
    let home = canonical_ish(home);
    let state = canonical_ish(&home.join("state"));
    let log = canonical_ish(&home.join("log.jsonl"));
    let secrets = canonical_ish(&home.join("secrets"));
    let raw_secrets = raw_home.join("secrets");
    let internal = canonical_ish(&home.join("internal"));
    let raw_internal = raw_home.join("internal");
    let tmp = canonical_ish(Path::new("/tmp"));
    let var_tmp = canonical_ish(&env::temp_dir());

    let mut home_deny = vec![format!("(subpath \"{}\")", sbpl_escape(&home))];
    if raw_home != home {
        home_deny.push(format!("(subpath \"{}\")", sbpl_escape(&raw_home)));
    }

    let mut write_rules = vec![
        format!("(subpath \"{}\")", sbpl_escape(&state)),
        format!("(literal \"{}\")", sbpl_escape(&log)),
    ];
    for idx in 1..=3 {
        write_rules.push(format!(
            "(literal \"{}\")",
            sbpl_escape(&home.join(format!("log.jsonl.{idx}")))
        ));
    }
    if let Some(sock) = broker_socket_if_present() {
        let canon_sock = canonical_ish(&sock);
        write_rules.push(format!("(literal \"{}\")", sbpl_escape(&canon_sock)));
        if sock != canon_sock {
            write_rules.push(format!("(literal \"{}\")", sbpl_escape(&sock)));
        }
    }

    let mut deny_rules = vec![
        format!("(subpath \"{}\")", sbpl_escape(&secrets)),
        format!("(subpath \"{}\")", sbpl_escape(&internal)),
    ];
    if raw_secrets != secrets {
        deny_rules.push(format!("(subpath \"{}\")", sbpl_escape(&raw_secrets)));
    }
    if raw_internal != internal {
        deny_rules.push(format!("(subpath \"{}\")", sbpl_escape(&raw_internal)));
    }
    let deny = deny_rules.join(" ");

    format!(
        "(version 1)\n\
(deny default)\n\
(allow process*)\n\
(allow signal (target self))\n\
(allow sysctl-read)\n\
(allow mach-lookup)\n\
(deny mach-lookup\n  \
  (global-name \"com.apple.xpc.launchd\")\n  \
  (global-name \"com.apple.coreservices.launchservicesd\")\n  \
  (global-name \"com.apple.SecurityServer\")\n  \
  (global-name \"com.apple.securityd.xpc\")\n  \
  (global-name-prefix \"com.apple.lsd.\")\n)\n\
(allow network*)\n\
(allow file-read*)\n\
(allow file-write*\n  (subpath \"/dev\")\n  (subpath \"{tmp}\")\n  (subpath \"{var_tmp}\")\n)\n\
(deny file-write* {home_deny})\n\
(allow file-write*\n  {writes}\n)\n\
(deny file-read* {deny})\n\
(deny file-read-metadata {deny})\n",
        tmp = sbpl_escape(&tmp),
        var_tmp = sbpl_escape(&var_tmp),
        home_deny = home_deny.join(" "),
        writes = write_rules.join("\n  "),
        deny = deny,
    )
}

fn touch_log(home: &Path) -> Result<(), String> {
    let path = home.join("log.jsonl");
    validate_no_symlink(&path)?;
    let f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| format!("cannot prepare {} for sandbox bind: {e}", path.display()))?;
    let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
    Ok(())
}

fn bwrap_command(
    bwrap: &Path,
    program: &OsStr,
    args: &[&str],
    home: &Path,
) -> Result<Command, String> {
    core::ensure_dirs().map_err(|e| format!("cannot prepare okron home: {e}"))?;
    validate_home_paths(home)?;
    let home = canonical_ish(home);
    let state = canonical_ish(&home.join("state"));
    let log = canonical_ish(&home.join("log.jsonl"));
    let secrets = canonical_ish(&home.join("secrets"));
    let internal = canonical_ish(&home.join("internal"));
    touch_log(&home)?;

    let tmp = canonical_ish(Path::new("/tmp"));
    let mut cmd = Command::new(bwrap);
    cmd.args([
        "--die-with-parent",
        "--unshare-pid",
        "--unshare-ipc",
        "--new-session",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
    ])
    .args(["--proc", "/proc"])
    .arg("--bind")
    .arg(&tmp)
    .arg(&tmp);
    let env_tmp = canonical_ish(&env::temp_dir());
    if env_tmp != tmp && env_tmp.is_dir() {
        cmd.arg("--bind").arg(&env_tmp).arg(&env_tmp);
    }
    cmd.arg("--ro-bind")
        .arg(&home)
        .arg(&home)
        .arg("--tmpfs")
        .arg(&secrets)
        .arg("--tmpfs")
        .arg(&internal)
        .arg("--bind")
        .arg(&state)
        .arg(&state)
        .arg("--bind")
        .arg(&log)
        .arg(&log);
    for idx in 1..=3 {
        let rot = home.join(format!("log.jsonl.{idx}"));
        if rot.exists() {
            cmd.arg("--bind").arg(&rot).arg(&rot);
        }
    }
    if let Some(sock) = broker_socket_if_present() {
        let canon_sock = canonical_ish(&sock);
        cmd.arg("--bind").arg(&canon_sock).arg(&canon_sock);
    }
    cmd.arg("--").arg(program);
    for arg in args {
        cmd.arg(arg);
    }
    Ok(cmd)
}

fn wrap_command(scope: Scope, program: &OsStr, args: &[&str]) -> Result<Command, String> {
    let mode = configured_mode(scope)?;
    let Some(backend) = resolve_backend(scope, mode)? else {
        let mut cmd = Command::new(program);
        for arg in args {
            cmd.arg(arg);
        }
        return Ok(cmd);
    };
    let home = core::home();
    validate_home_paths(&home)?;
    core::ensure_dirs().map_err(|e| format!("cannot prepare okron home: {e}"))?;
    match backend {
        Backend::SandboxExec => {
            let bin = backend_path(Backend::SandboxExec)?;
            touch_log(&home)?;
            let profile = macos_profile(&home);
            let mut cmd = Command::new(bin);
            cmd.arg("-p").arg(profile).arg(program);
            for arg in args {
                cmd.arg(arg);
            }
            Ok(cmd)
        }
        Backend::Bwrap => {
            let bin = backend_path(Backend::Bwrap)?;
            bwrap_command(&bin, program, args, &home)
        }
    }
}

/// 构造执行门控脚本的 Command（已按 gate_sandbox 配置包裹沙箱）。
pub fn gate_command(gate: &Path) -> Result<Command, String> {
    wrap_command(Scope::Gate, gate.as_os_str(), &[])
}

/// 构造执行钩子命令（alert/notify/sampling）的 Command（按 hook_sandbox 配置包裹沙箱）。
pub fn hook_command(program: &str, args: &[&str]) -> Result<Command, String> {
    wrap_command(Scope::Hook, OsStr::new(program), args)
}
