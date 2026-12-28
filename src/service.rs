//! 系统服务自启与生命周期管理：原生支持 Linux `systemd`（unit + timer）与 macOS `launchd`。

use crate::core;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceBackend {
    Systemd,
    Launchd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceTarget {
    Auto,
    All,
    Tick,
    Webhook,
}

#[derive(Debug, Clone)]
pub struct ServiceOptions {
    pub target: ServiceTarget,
    pub backend: Option<ServiceBackend>,
    pub system_scope: bool,
    pub port: u16,
    pub workers: usize,
    pub unit_dir: Option<PathBuf>,
    pub dry_run: bool,
    pub remove_files: bool,
}

pub fn detect_backend(explicit: Option<ServiceBackend>) -> ServiceBackend {
    if let Some(b) = explicit {
        return b;
    }
    if cfg!(target_os = "macos") {
        ServiceBackend::Launchd
    } else {
        ServiceBackend::Systemd
    }
}

fn webhook_configured(home: &Path) -> bool {
    let secrets = home.join("secrets");
    if let Ok(entries) = fs::read_dir(&secrets) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "webhook.key" || (name.starts_with("webhook-") && name.ends_with(".key")) {
                return true;
            }
        }
    }
    let jobs_dir = home.join("jobs");
    if let Ok(entries) = fs::read_dir(&jobs_dir) {
        for entry in entries.flatten() {
            if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
                if let Some(val) = core::read_json(&entry.path()) {
                    if val
                        .get("schedule")
                        .and_then(|s| s.get("kind"))
                        .and_then(|k| k.as_str())
                        == Some("webhook")
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn resolve_components(
    target: ServiceTarget,
    action: &str,
    backend: ServiceBackend,
    dir: &Path,
    home: &Path,
) -> (bool, bool) {
    match target {
        ServiceTarget::All => (true, true),
        ServiceTarget::Tick => (true, false),
        ServiceTarget::Webhook => (false, true),
        ServiceTarget::Auto => {
            let has_installed_wh = matches!(action, "status" | "stop" | "disable" | "restart")
                && match backend {
                    ServiceBackend::Systemd => dir.join("okron-webhook.service").exists(),
                    ServiceBackend::Launchd => dir.join("com.okron.webhook.plist").exists(),
                };
            (true, webhook_configured(home) || has_installed_wh)
        }
    }
}

fn current_exe_path() -> PathBuf {
    env::current_exe().unwrap_or_else(|_| PathBuf::from("okron"))
}

fn default_unit_dir(backend: ServiceBackend, system_scope: bool) -> PathBuf {
    match backend {
        ServiceBackend::Systemd => {
            if system_scope {
                PathBuf::from("/etc/systemd/system")
            } else if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
                if !xdg.is_empty() {
                    return PathBuf::from(xdg).join("systemd/user");
                }
                core::user_home_dir().join(".config/systemd/user")
            } else {
                core::user_home_dir().join(".config/systemd/user")
            }
        }
        ServiceBackend::Launchd => {
            if system_scope {
                PathBuf::from("/Library/LaunchDaemons")
            } else {
                core::user_home_dir().join("Library/LaunchAgents")
            }
        }
    }
}

fn systemd_escape_dq(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$")
}

pub fn render_systemd_tick_service(exe: &Path, home: &Path) -> String {
    let exe_s = systemd_escape_dq(&exe.to_string_lossy());
    let home_s = systemd_escape_dq(&home.to_string_lossy());
    format!(
        "[Unit]\n\
         Description=Okron gate-first scheduled job runner (one-shot tick)\n\
         Documentation=https://codeup.aliyun.com/65f3c291694f425d2772acd1/okron\n\n\
         [Service]\n\
         Type=oneshot\n\
         Environment=\"OKRON_HOME={home_s}\"\n\
         ExecStart=\"{exe_s}\" --home \"{home_s}\" tick --quiet\n"
    )
}

pub fn render_systemd_tick_timer() -> String {
    "[Unit]\n\
     Description=Run Okron scheduled job tick every minute\n\n\
     [Timer]\n\
     OnCalendar=*-*-* *:*:00\n\
     AccuracySec=5s\n\
     Persistent=true\n\
     Unit=okron-tick.service\n\n\
     [Install]\n\
     WantedBy=timers.target\n"
        .to_string()
}

pub fn render_systemd_webhook_service(
    exe: &Path,
    home: &Path,
    port: u16,
    workers: usize,
    system_scope: bool,
) -> String {
    let exe_s = systemd_escape_dq(&exe.to_string_lossy());
    let home_s = systemd_escape_dq(&home.to_string_lossy());
    let wanted_by = if system_scope {
        "multi-user.target"
    } else {
        "default.target"
    };
    format!(
        "[Unit]\n\
         Description=Okron loopback webhook ingress and ACP dispatcher\n\
         Documentation=https://codeup.aliyun.com/65f3c291694f425d2772acd1/okron\n\
         After=network.target\n\n\
         [Service]\n\
         Type=simple\n\
         Environment=\"OKRON_HOME={home_s}\"\n\
         ExecStart=\"{exe_s}\" --home \"{home_s}\" webhook serve --port {port} --workers {workers}\n\
         Restart=on-failure\n\
         RestartSec=3\n\n\
         [Install]\n\
         WantedBy={wanted_by}\n"
    )
}

pub fn render_launchd_tick_plist(exe: &Path, home: &Path) -> String {
    let exe_s = xml_escape(&exe.to_string_lossy());
    let home_s = xml_escape(&home.to_string_lossy());
    let path_env = xml_escape(
        &env::var("PATH")
            .unwrap_or_else(|_| "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin".to_string()),
    );
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>Label</key><string>com.okron.tick</string>\n\
           <key>ProgramArguments</key>\n\
           <array>\n\
             <string>{exe_s}</string>\n\
             <string>--home</string>\n\
             <string>{home_s}</string>\n\
             <string>tick</string>\n\
             <string>--quiet</string>\n\
           </array>\n\
           <key>StartCalendarInterval</key>\n\
           <dict>\n\
             <key>Second</key><integer>0</integer>\n\
           </dict>\n\
           <key>RunAtLoad</key><false/>\n\
           <key>EnvironmentVariables</key>\n\
           <dict>\n\
             <key>OKRON_HOME</key><string>{home_s}</string>\n\
             <key>PATH</key><string>{path_env}</string>\n\
           </dict>\n\
           <key>StandardOutPath</key><string>{home_s}/tick.log</string>\n\
           <key>StandardErrorPath</key><string>{home_s}/tick.err.log</string>\n\
         </dict>\n\
         </plist>\n"
    )
}

pub fn render_launchd_webhook_plist(exe: &Path, home: &Path, port: u16, workers: usize) -> String {
    let exe_s = xml_escape(&exe.to_string_lossy());
    let home_s = xml_escape(&home.to_string_lossy());
    let path_env = xml_escape(
        &env::var("PATH")
            .unwrap_or_else(|_| "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin".to_string()),
    );
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>Label</key><string>com.okron.webhook</string>\n\
           <key>ProgramArguments</key>\n\
           <array>\n\
             <string>{exe_s}</string>\n\
             <string>--home</string>\n\
             <string>{home_s}</string>\n\
             <string>webhook</string>\n\
             <string>serve</string>\n\
             <string>--port</string>\n\
             <string>{port}</string>\n\
             <string>--workers</string>\n\
             <string>{workers}</string>\n\
           </array>\n\
           <key>KeepAlive</key><true/>\n\
           <key>RunAtLoad</key><true/>\n\
           <key>EnvironmentVariables</key>\n\
           <dict>\n\
             <key>OKRON_HOME</key><string>{home_s}</string>\n\
             <key>PATH</key><string>{path_env}</string>\n\
           </dict>\n\
           <key>StandardOutPath</key><string>{home_s}/webhook.log</string>\n\
           <key>StandardErrorPath</key><string>{home_s}/webhook.err.log</string>\n\
         </dict>\n\
         </plist>\n"
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn write_unit_files(
    backend: ServiceBackend,
    dir: &Path,
    exe: &Path,
    home: &Path,
    want_tick: bool,
    want_webhook: bool,
    opts: &ServiceOptions,
) -> Result<Vec<PathBuf>, String> {
    let mut written = Vec::new();
    let mut files: Vec<(PathBuf, String)> = Vec::new();
    match backend {
        ServiceBackend::Systemd => {
            if want_tick {
                files.push((
                    dir.join("okron-tick.service"),
                    render_systemd_tick_service(exe, home),
                ));
                files.push((dir.join("okron-tick.timer"), render_systemd_tick_timer()));
            }
            if want_webhook {
                files.push((
                    dir.join("okron-webhook.service"),
                    render_systemd_webhook_service(
                        exe,
                        home,
                        opts.port,
                        opts.workers,
                        opts.system_scope,
                    ),
                ));
            }
        }
        ServiceBackend::Launchd => {
            if want_tick {
                files.push((
                    dir.join("com.okron.tick.plist"),
                    render_launchd_tick_plist(exe, home),
                ));
            }
            if want_webhook {
                files.push((
                    dir.join("com.okron.webhook.plist"),
                    render_launchd_webhook_plist(exe, home, opts.port, opts.workers),
                ));
            }
        }
    }

    if !opts.dry_run {
        fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create unit directory {}: {e}", dir.display()))?;
    }
    for (path, content) in files {
        if opts.dry_run {
            println!("# --- {} ---\n{}", path.display(), content.trim_end());
        } else {
            fs::write(&path, content)
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            println!("wrote {}", path.display());
        }
        written.push(path);
    }
    Ok(written)
}

fn run_systemctl(system_scope: bool, args: &[&str], dry_run: bool) -> Result<(), String> {
    let mut cmd_args: Vec<&str> = Vec::new();
    if !system_scope {
        cmd_args.push("--user");
    }
    cmd_args.extend_from_slice(args);
    if dry_run {
        println!("+ systemctl {}", cmd_args.join(" "));
        return Ok(());
    }
    let status = Command::new("systemctl")
        .args(&cmd_args)
        .status()
        .map_err(|e| format!("failed to invoke systemctl (is systemd available?): {e}"))?;
    if !status.success() {
        return Err(format!(
            "systemctl {} exited with {}",
            cmd_args.join(" "),
            status.code().unwrap_or(1)
        ));
    }
    Ok(())
}

fn launchd_domain(system_scope: bool) -> String {
    if system_scope {
        "system".to_string()
    } else {
        let uid = unsafe { libc::geteuid() };
        format!("gui/{uid}")
    }
}

fn run_launchctl(args: &[String], dry_run: bool, ignore_failure: bool) -> Result<(), String> {
    if dry_run {
        println!("+ launchctl {}", args.join(" "));
        return Ok(());
    }
    let out = Command::new("launchctl")
        .args(args)
        .output()
        .map_err(|e| format!("failed to invoke launchctl: {e}"))?;
    if !out.status.success() && !ignore_failure {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "launchctl {} failed: {}",
            args.join(" "),
            if stderr.is_empty() {
                format!("exit {}", out.status.code().unwrap_or(1))
            } else {
                stderr
            }
        ));
    }
    Ok(())
}

pub fn execute(action: &str, opts: &ServiceOptions) -> Result<(), String> {
    if !opts.dry_run {
        let _ = core::ensure_dirs();
    }
    let home = fs::canonicalize(core::home()).unwrap_or_else(|_| core::home());
    let exe = current_exe_path();
    let backend = detect_backend(opts.backend);
    let dir = opts
        .unit_dir
        .clone()
        .unwrap_or_else(|| default_unit_dir(backend, opts.system_scope));
    let (want_tick, want_webhook) = resolve_components(opts.target, action, backend, &dir, &home);
    if !want_tick && !want_webhook {
        return Err("nothing selected for service action".to_string());
    }

    // Custom `--unit-dir` without `--dry-run` in tests or staging writes/removes unit files only
    // when the native service manager shouldn't touch global OS state, unless unit_dir is None.
    let skip_os_ctl = opts.unit_dir.is_some() && !opts.dry_run;

    match (backend, action) {
        (ServiceBackend::Systemd, "enable") => {
            write_unit_files(backend, &dir, &exe, &home, want_tick, want_webhook, opts)?;
            if !skip_os_ctl {
                run_systemctl(opts.system_scope, &["daemon-reload"], opts.dry_run)?;
                if want_tick {
                    run_systemctl(
                        opts.system_scope,
                        &["enable", "--now", "okron-tick.timer"],
                        opts.dry_run,
                    )?;
                }
                if want_webhook {
                    run_systemctl(
                        opts.system_scope,
                        &["enable", "--now", "okron-webhook.service"],
                        opts.dry_run,
                    )?;
                }
            }
            println!("okron service enabled (backend=systemd)");
        }
        (ServiceBackend::Systemd, "disable") => {
            if !skip_os_ctl {
                if want_tick {
                    let _ = run_systemctl(
                        opts.system_scope,
                        &["disable", "--now", "okron-tick.timer"],
                        opts.dry_run,
                    );
                }
                if want_webhook {
                    let _ = run_systemctl(
                        opts.system_scope,
                        &["disable", "--now", "okron-webhook.service"],
                        opts.dry_run,
                    );
                }
            }
            if opts.remove_files && !opts.dry_run {
                for name in [
                    "okron-tick.timer",
                    "okron-tick.service",
                    "okron-webhook.service",
                ] {
                    if (name.contains("tick") && want_tick)
                        || (name.contains("webhook") && want_webhook)
                    {
                        let p = dir.join(name);
                        if p.exists() {
                            let _ = fs::remove_file(&p);
                            println!("removed {}", p.display());
                        }
                    }
                }
                if !skip_os_ctl {
                    let _ = run_systemctl(opts.system_scope, &["daemon-reload"], opts.dry_run);
                }
            }
            println!("okron service disabled (backend=systemd)");
        }
        (ServiceBackend::Systemd, "start" | "stop" | "restart") => {
            if action == "start"
                && !opts.dry_run
                && ((want_tick && !dir.join("okron-tick.timer").exists())
                    || (want_webhook && !dir.join("okron-webhook.service").exists()))
            {
                write_unit_files(backend, &dir, &exe, &home, want_tick, want_webhook, opts)?;
                if !skip_os_ctl {
                    run_systemctl(opts.system_scope, &["daemon-reload"], opts.dry_run)?;
                }
            }
            if !skip_os_ctl {
                if want_tick {
                    run_systemctl(
                        opts.system_scope,
                        &[action, "okron-tick.timer"],
                        opts.dry_run,
                    )?;
                }
                if want_webhook {
                    run_systemctl(
                        opts.system_scope,
                        &[action, "okron-webhook.service"],
                        opts.dry_run,
                    )?;
                }
            }
            println!("okron service {action} complete (backend=systemd)");
        }
        (ServiceBackend::Systemd, "status") => {
            println!("backend : systemd (dir: {})", dir.display());
            for (flag, unit) in [
                (want_tick, "okron-tick.timer"),
                (want_webhook, "okron-webhook.service"),
            ] {
                if !flag {
                    continue;
                }
                let unit_path = dir.join(unit);
                let installed = if unit_path.exists() {
                    "installed"
                } else {
                    "not installed"
                };
                if opts.dry_run || skip_os_ctl {
                    println!("{unit:24} {installed} ({})", unit_path.display());
                    continue;
                }
                let mut cmd_args = Vec::new();
                if !opts.system_scope {
                    cmd_args.push("--user");
                }
                let active = Command::new("systemctl")
                    .args([cmd_args.as_slice(), &["is-active", unit]].concat())
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_else(|_| "systemctl-unavailable".to_string());
                let enabled = Command::new("systemctl")
                    .args([cmd_args.as_slice(), &["is-enabled", unit]].concat())
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_else(|_| "unknown".to_string());
                println!(
                    "{unit:24} active={active:12} enabled={enabled:12} ({installed}: {})",
                    unit_path.display()
                );
            }
        }
        (ServiceBackend::Launchd, "enable") => {
            write_unit_files(backend, &dir, &exe, &home, want_tick, want_webhook, opts)?;
            let domain = launchd_domain(opts.system_scope);
            if !skip_os_ctl {
                for (flag, label, file) in [
                    (want_tick, "com.okron.tick", "com.okron.tick.plist"),
                    (want_webhook, "com.okron.webhook", "com.okron.webhook.plist"),
                ] {
                    if !flag {
                        continue;
                    }
                    let plist = dir.join(file).to_string_lossy().to_string();
                    let service_id = format!("{domain}/{label}");
                    let _ = run_launchctl(
                        &["enable".to_string(), service_id.clone()],
                        opts.dry_run,
                        true,
                    );
                    let _ = run_launchctl(&["bootout".to_string(), service_id], opts.dry_run, true);
                    run_launchctl(
                        &["bootstrap".to_string(), domain.clone(), plist],
                        opts.dry_run,
                        false,
                    )?;
                }
            }
            println!("okron service {action} complete (backend=launchd)");
        }
        (ServiceBackend::Launchd, "start") => {
            let missing_any = (want_tick && !dir.join("com.okron.tick.plist").exists())
                || (want_webhook && !dir.join("com.okron.webhook.plist").exists());
            if missing_any && !opts.dry_run {
                write_unit_files(backend, &dir, &exe, &home, want_tick, want_webhook, opts)?;
            }
            let domain = launchd_domain(opts.system_scope);
            if !skip_os_ctl {
                for (flag, label, file) in [
                    (want_tick, "com.okron.tick", "com.okron.tick.plist"),
                    (want_webhook, "com.okron.webhook", "com.okron.webhook.plist"),
                ] {
                    if !flag {
                        continue;
                    }
                    let plist = dir.join(file).to_string_lossy().to_string();
                    let service_id = format!("{domain}/{label}");
                    let loaded = opts.dry_run
                        || Command::new("launchctl")
                            .args(["print", &service_id])
                            .output()
                            .map(|o| o.status.success())
                            .unwrap_or(false);
                    if !loaded {
                        run_launchctl(
                            &["bootstrap".to_string(), domain.clone(), plist],
                            opts.dry_run,
                            false,
                        )?;
                    }
                    run_launchctl(&["kickstart".to_string(), service_id], opts.dry_run, false)?;
                }
            }
            println!("okron service {action} complete (backend=launchd)");
        }
        (ServiceBackend::Launchd, "disable" | "stop") => {
            let domain = launchd_domain(opts.system_scope);
            if !skip_os_ctl {
                for (flag, label) in [
                    (want_tick, "com.okron.tick"),
                    (want_webhook, "com.okron.webhook"),
                ] {
                    if flag {
                        let service_id = format!("{domain}/{label}");
                        if action == "disable" && !opts.remove_files {
                            let _ = run_launchctl(
                                &["disable".to_string(), service_id.clone()],
                                opts.dry_run,
                                true,
                            );
                        }
                        let _ =
                            run_launchctl(&["bootout".to_string(), service_id], opts.dry_run, true);
                    }
                }
            }
            if action == "disable" && opts.remove_files && !opts.dry_run {
                for (flag, file) in [
                    (want_tick, "com.okron.tick.plist"),
                    (want_webhook, "com.okron.webhook.plist"),
                ] {
                    if flag {
                        let p = dir.join(file);
                        if p.exists() {
                            let _ = fs::remove_file(&p);
                            println!("removed {}", p.display());
                        }
                    }
                }
            }
            println!("okron service {action} complete (backend=launchd)");
        }
        (ServiceBackend::Launchd, "restart") => {
            let domain = launchd_domain(opts.system_scope);
            let missing_any = (want_tick && !dir.join("com.okron.tick.plist").exists())
                || (want_webhook && !dir.join("com.okron.webhook.plist").exists());
            if missing_any && !opts.dry_run {
                write_unit_files(backend, &dir, &exe, &home, want_tick, want_webhook, opts)?;
            }
            if !skip_os_ctl {
                for (flag, label, file) in [
                    (want_tick, "com.okron.tick", "com.okron.tick.plist"),
                    (want_webhook, "com.okron.webhook", "com.okron.webhook.plist"),
                ] {
                    if !flag {
                        continue;
                    }
                    let plist_path = dir.join(file);
                    let service_id = format!("{domain}/{label}");
                    let loaded = opts.dry_run
                        || Command::new("launchctl")
                            .args(["print", &service_id])
                            .output()
                            .map(|o| o.status.success())
                            .unwrap_or(false);
                    if !loaded {
                        run_launchctl(
                            &[
                                "bootstrap".to_string(),
                                domain.clone(),
                                plist_path.to_string_lossy().to_string(),
                            ],
                            opts.dry_run,
                            false,
                        )?;
                    }
                    run_launchctl(
                        &["kickstart".to_string(), "-k".to_string(), service_id],
                        opts.dry_run,
                        false,
                    )?;
                }
            }
            println!("okron service restart complete (backend=launchd)");
        }
        (ServiceBackend::Launchd, "status") => {
            let domain = launchd_domain(opts.system_scope);
            println!("backend : launchd (dir: {})", dir.display());
            for (flag, label, file) in [
                (want_tick, "com.okron.tick", "com.okron.tick.plist"),
                (want_webhook, "com.okron.webhook", "com.okron.webhook.plist"),
            ] {
                if !flag {
                    continue;
                }
                let plist = dir.join(file);
                let installed = if plist.exists() {
                    "installed"
                } else {
                    "not installed"
                };
                if opts.dry_run || skip_os_ctl {
                    println!("{label:22} {installed} ({})", plist.display());
                    continue;
                }
                let loaded = Command::new("launchctl")
                    .args(["print", &format!("{domain}/{label}")])
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                println!(
                    "{label:22} state={:10} ({installed}: {})",
                    if loaded { "loaded" } else { "unloaded" },
                    plist.display()
                );
            }
        }
        _ => return Err(format!("unknown service action {action:?}")),
    }
    Ok(())
}
