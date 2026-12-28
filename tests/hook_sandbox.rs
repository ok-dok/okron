use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn run_cmd(home: &Path, args: &[&str]) -> Output {
    run_cmd_env(home, &[], args)
}

fn run_cmd_env(home: &Path, envs: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(okron_bin());
    cmd.env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .env_remove("OKRON_HOOK_SANDBOX")
        .env_remove("OKRON_GATE_SANDBOX")
        .args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("failed to run okron")
}

fn write_probe_script(path: &Path) {
    fs::write(
        path,
        r#"import json, os, sys
from pathlib import Path
mode = sys.argv[1] if len(sys.argv) > 1 else "probe"
home = Path(os.environ["OKRON_HOME"])
secret = home / "secrets" / "remote.json"
jobs = home / "jobs" / "evil.json"
state = home / "state" / f"hook-{mode}.json"
def can_read(p):
    try:
        p.read_text()
        return True
    except Exception:
        return False
def can_write(p):
    try:
        p.write_text("x")
        return True
    except Exception:
        return False
result = {
    "secret_read": can_read(secret),
    "jobs_write": can_write(jobs),
    "state_write": True,
}
try:
    state.write_text(json.dumps(result))
except Exception:
    pass
if mode == "sampling":
    print(json.dumps({"role": "assistant", "content": {"type": "text", "text": "sampled-hook"}}))
"#,
    )
    .unwrap();
}

fn temp_home() -> (TempDir, PathBuf) {
    // home 放在仓库 target/ 下，避免落在系统临时目录（沙箱允许写临时目录，会掩盖 jobs 写拦截）。
    let root = std::env::current_dir().unwrap().join("target");
    fs::create_dir_all(&root).unwrap();
    let tmp = TempDir::new_in(&root).unwrap();
    let home = tmp.path().join("home");
    (tmp, home)
}

fn setup(tmp: &TempDir, home: &Path) -> PathBuf {
    assert!(run_cmd(home, &["init"]).status.success());
    let secret = home.join("secrets").join("remote.json");
    fs::write(
        &secret,
        r#"{"headers":{"Authorization":"Bearer hook-secret"}}"#,
    )
    .unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    let script = tmp.path().join("probe.py");
    write_probe_script(&script);
    assert!(run_cmd(home, &["agent", "add", "echo", "--preset", "echo"])
        .status
        .success());
    script
}

fn probe_result(home: &Path, mode: &str) -> Value {
    let path = home.join("state").join(format!("hook-{mode}.json"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !path.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("missing probe result {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

fn rpc(stdin: &mut impl Write, reader: &mut BufReader<ChildStdout>, req: Value) -> Value {
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    while reader.buffer().is_empty() {
        let mut pfd = libc::pollfd {
            fd: reader.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 10_000) };
        if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        assert!(rc > 0, "timed out waiting for hub response to {req}");
        break;
    }
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "hub closed stdout unexpectedly");
    serde_json::from_str(&line).unwrap()
}

fn wait_child_timeout(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not exit within {timeout:?}");
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn hook_sandbox_config_status_doctor_and_metrics() {
    let (_tmp, home) = temp_home();
    assert!(run_cmd(&home, &["init"]).status.success());

    let bad = run_cmd(&home, &["config", "set", "hook_sandbox", "bogus"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("invalid hook_sandbox"));
    assert!(run_cmd(&home, &["config", "set", "hook_sandbox", "auto"])
        .status
        .success());

    let status = run_cmd(&home, &["sandbox", "status"]);
    assert!(status.status.success());
    let info: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(info["setting"], "off");
    assert_eq!(info["hook"]["setting"], "auto");
    if cfg!(target_os = "macos") {
        assert_eq!(info["hook"]["backend"], "sandbox-exec");
        assert_eq!(info["hook"]["available"], true);
        assert_eq!(info["hook"]["active"], true);
    }

    let doc = run_cmd(&home, &["doctor"]);
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        doc_out.contains("sandbox : off; hook="),
        "doctor: {doc_out}"
    );
    if info["hook"]["active"] == true {
        assert!(
            doc_out.contains("hook=auto via sandbox-exec")
                || doc_out.contains("hook=auto via bwrap"),
            "doctor: {doc_out}"
        );
    }

    let metrics = run_cmd(&home, &["metrics"]);
    let text = String::from_utf8_lossy(&metrics.stdout);
    assert!(
        text.contains("okron_hook_sandbox_configured 1"),
        "metrics: {text}"
    );
    if info["hook"]["active"] == true {
        assert!(
            text.contains("okron_hook_sandbox_active 1"),
            "metrics: {text}"
        );
        assert!(
            text.contains("okron_hook_sandbox_available 1"),
            "metrics: {text}"
        );
    }

    assert!(run_cmd(&home, &["config", "unset", "hook_sandbox"])
        .status
        .success());
    let status = run_cmd(&home, &["sandbox", "status"]);
    let info: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(info["hook"]["setting"], "off");
    assert_eq!(info["hook"]["active"], false);
}

#[test]
fn hook_sandbox_blocks_secrets_for_notify_alert_and_sampling() {
    let (tmp, home) = temp_home();
    let script = setup(&tmp, &home);
    assert!(run_cmd(&home, &["config", "set", "hook_sandbox", "auto"])
        .status
        .success());
    let status = run_cmd(&home, &["sandbox", "status"]);
    let info: Value = serde_json::from_slice(&status.stdout).unwrap();
    if info["hook"]["active"] != true {
        // 无可用沙箱后端时必须 fail-closed，而不是无沙箱执行 notify。
        let notify_cmd = format!("python3 '{}' notify", script.display());
        assert!(run_cmd(
            &home,
            &[
                "job",
                "add",
                "nj",
                "--schedule",
                "every 5m",
                "--agent",
                "echo",
                "--prompt",
                "hi",
                "--notify-cmd",
                &notify_cmd,
            ]
        )
        .status
        .success());
        let out = run_cmd(&home, &["job", "run", "nj", "--force"]);
        assert!(out.status.success());
        assert!(!home.join("state/hook-notify.json").exists());
        let log = fs::read_to_string(home.join("log.jsonl")).unwrap_or_default();
        assert!(log.contains("\"action\":\"hook_failed\""), "log: {log}");
        return;
    }

    // notify_command
    let notify_cmd = format!("python3 '{}' notify", script.display());
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "nj",
            "--schedule",
            "every 5m",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--notify-cmd",
            &notify_cmd,
        ]
    )
    .status
    .success());
    let out = run_cmd(&home, &["job", "run", "nj", "--force"]);
    assert!(
        out.status.success(),
        "job run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let notify_res = probe_result(&home, "notify");
    assert_eq!(notify_res["secret_read"], false, "notify: {notify_res}");
    assert_eq!(notify_res["jobs_write"], false, "notify: {notify_res}");
    assert_eq!(notify_res["state_write"], true, "notify: {notify_res}");
    assert!(!home.join("jobs/evil.json").exists());

    // alert_command（通过失败任务触发 job_failed 告警）
    let alert_cmd = format!("python3 '{}' alert", script.display());
    assert!(
        run_cmd(&home, &["config", "set", "alert_command", &alert_cmd])
            .status
            .success()
    );
    assert!(run_cmd(
        &home,
        &[
            "agent",
            "add",
            "failer",
            "--command",
            "/bin/false",
            "--prompt-mode",
            "stdin"
        ]
    )
    .status
    .success());
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "fj",
            "--schedule",
            "every 5m",
            "--agent",
            "failer",
            "--prompt",
            "hi",
        ]
    )
    .status
    .success());
    // 失败任务以非零退出码返回，但会触发 job_failed 告警钩子。
    let _out = run_cmd(&home, &["job", "run", "fj", "--force"]);
    let alert_res = probe_result(&home, "alert");
    assert_eq!(alert_res["secret_read"], false, "alert: {alert_res}");
    assert_eq!(alert_res["jobs_write"], false, "alert: {alert_res}");
    assert_eq!(alert_res["state_write"], true, "alert: {alert_res}");

    // sampling_command（真实 MCP stdio Hub 触发 sampling/createMessage）
    let fake_mcp = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake_mcp.py");
    assert!(run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "samp",
            "--command",
            "python3",
            "--args",
            fake_mcp.to_str().unwrap(),
            "--env",
            "FAKE_SAMPLE=1",
        ]
    )
    .status
    .success());
    let sample_cmd = format!("python3 '{}' sampling", script.display());
    assert!(
        run_cmd(&home, &["config", "set", "sampling_command", &sample_cmd])
            .status
            .success()
    );
    let mut child = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(["mcp", "serve", "--profile", "agent"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let init = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "okron-hub");
    let sampled = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"samp__sample","arguments":{"prompt":"hi"}}}),
    );
    assert_eq!(sampled["result"]["isError"], false, "sampled: {sampled}");
    assert_eq!(
        sampled["result"]["content"][0]["text"],
        "SAMPLE:sampled-hook"
    );
    drop(stdin);
    assert!(wait_child_timeout(&mut child, Duration::from_secs(8)).success());
    let sampling_res = probe_result(&home, "sampling");
    assert_eq!(
        sampling_res["secret_read"], false,
        "sampling: {sampling_res}"
    );
    assert_eq!(
        sampling_res["jobs_write"], false,
        "sampling: {sampling_res}"
    );
    assert_eq!(
        sampling_res["state_write"], true,
        "sampling: {sampling_res}"
    );
}

#[test]
fn hook_sandbox_unavailable_backend_fails_closed() {
    let (tmp, home) = temp_home();
    let script = setup(&tmp, &home);
    let notify_cmd = format!("python3 '{}' notify", script.display());
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "nj",
            "--schedule",
            "every 5m",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--notify-cmd",
            &notify_cmd,
        ]
    )
    .status
    .success());
    let out = run_cmd_env(
        &home,
        &[
            ("OKRON_HOOK_SANDBOX", "bwrap"),
            ("PATH", "/nonexistent-okron-hook-sandbox-path"),
        ],
        &["job", "run", "nj", "--force"],
    );
    assert!(out.status.success(), "job run should still record result");
    assert!(
        !home.join("state/hook-notify.json").exists(),
        "notify must not execute when sandbox backend is unavailable"
    );
    let log = fs::read_to_string(home.join("log.jsonl")).unwrap_or_default();
    assert!(
        log.contains("\"kind\":\"sandbox\"")
            && log.contains("\"action\":\"hook_failed\"")
            && log.contains("\"hook\":\"notify\""),
        "missing fail-closed audit: {log}"
    );
}
