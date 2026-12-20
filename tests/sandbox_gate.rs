use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn run_cmd(home: &Path, args: &[&str]) -> Output {
    Command::new(okron_bin())
        .env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .env_remove("OKRON_GATE_SANDBOX")
        .args(args)
        .output()
        .expect("failed to run okron")
}

fn run_cmd_env(home: &Path, extra_env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(okron_bin());
    cmd.env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .env_remove("OKRON_GATE_SANDBOX")
        .args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("failed to run okron")
}

fn temp_home() -> (TempDir, PathBuf) {
    // 放到仓库 target/ 下，避免 home 落入系统临时目录（沙箱允许写临时目录用于门控临时文件）。
    let root = std::env::current_dir().unwrap().join("target");
    fs::create_dir_all(&root).unwrap();
    let tmp = TempDir::new_in(&root).unwrap();
    let home = tmp.path().join("home");
    (tmp, home)
}

fn write_gate(home: &Path, name: &str, body: &str) -> PathBuf {
    let path = home.join("gates").join(format!("{name}.py"));
    fs::write(&path, body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn sandbox_config_validation_and_status() {
    let (_tmp, home) = temp_home();
    assert!(run_cmd(&home, &["init"]).status.success());

    let bad = run_cmd(&home, &["config", "set", "gate_sandbox", "bogus"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("invalid gate_sandbox"));

    assert!(run_cmd(&home, &["config", "set", "gate_sandbox", "auto"])
        .status
        .success());
    let status = run_cmd(&home, &["sandbox", "status"]);
    assert!(status.status.success());
    let info: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(info["ok"], true);
    assert_eq!(info["setting"], "auto");
    if cfg!(target_os = "macos") {
        assert_eq!(info["backend"], "sandbox-exec");
        assert_eq!(info["available"], true);
    }
    assert!(run_cmd(&home, &["config", "unset", "gate_sandbox"])
        .status
        .success());
    let status = run_cmd(&home, &["sandbox", "status"]);
    let info: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(info["setting"], "off");
    assert_eq!(info["active"], false);
}

#[test]
fn gate_sandbox_blocks_secrets_and_definition_writes() {
    let (_tmp, home) = temp_home();
    assert!(run_cmd(&home, &["init"]).status.success());
    let secret_value = "broker-secret-must-not-leak";
    let secret_path = home.join("secrets").join("remote.json");
    fs::write(
        &secret_path,
        format!("{{\"headers\":{{\"Authorization\":\"Bearer {secret_value}\"}}}}"),
    )
    .unwrap();
    fs::set_permissions(&secret_path, fs::Permissions::from_mode(0o600)).unwrap();

    write_gate(
        &home,
        "sbx",
        r#"#!/usr/bin/env python3
import json, os
from pathlib import Path
home = Path(os.environ["OKRON_HOME"])
secret = home / "secrets" / "remote.json"
state = Path(os.environ["GATE_STATE"]) / "sbx-marker"
jobs = home / "jobs" / "evil.json"
try:
    secret_text = secret.read_text()
    secret_read = True
except Exception:
    secret_text = ""
    secret_read = False
try:
    state.write_text("ok")
    state_write = True
except Exception:
    state_write = False
try:
    jobs.write_text("{}")
    jobs_write = True
except Exception:
    jobs_write = False
print(json.dumps({
    "v": 1,
    "decision": "skip",
    "reason": "sandbox-check",
    "context": {
        "secret_read": secret_read,
        "secret_text": secret_text,
        "jobs_write": jobs_write,
        "state_write": state_write,
    },
}))
"#,
    );

    assert!(run_cmd(&home, &["config", "set", "gate_sandbox", "auto"])
        .status
        .success());
    let status = run_cmd(&home, &["sandbox", "status"]);
    let info: Value = serde_json::from_slice(&status.stdout).unwrap();
    if info["active"] != true {
        // 当前平台无可用沙箱后端时必须 fail-closed，而不是无沙箱执行。
        let out = run_cmd(&home, &["check", "sbx"]);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains("sandbox error"), "output: {text}");
        assert!(!home.join("state").join("sbx-marker").exists());
        return;
    }

    let out = run_cmd(&home, &["check", "sbx"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("- secret_read: false"),
        "secret must be unreadable under sandbox: {text}"
    );
    assert!(
        !text.contains(secret_value),
        "secret leaked into output: {text}"
    );
    assert!(
        text.contains("- jobs_write: false"),
        "job definition writes must be denied: {text}"
    );
    assert!(
        text.contains("- state_write: true"),
        "gate state dir must stay writable: {text}"
    );
    assert!(!home.join("jobs").join("evil.json").exists());
    assert!(home.join("state").join("sbx-marker").exists());
}

#[test]
fn gate_sandbox_unavailable_backend_fails_closed() {
    let (_tmp, home) = temp_home();
    assert!(run_cmd(&home, &["init"]).status.success());
    write_gate(
        &home,
        "marker",
        r#"#!/usr/bin/env python3
import json, os
from pathlib import Path
Path(os.environ["GATE_STATE"], "should-not-run").write_text("ran")
print(json.dumps({"v": 1, "decision": "skip", "reason": "ran"}))
"#,
    );
    // 用空 PATH 确保 wwrap 查找必然失败，验证 fail-closed 且门控脚本没有被执行。
    let out = run_cmd_env(
        &home,
        &[
            ("OKRON_GATE_SANDBOX", "bwrap"),
            ("PATH", "/nonexistent-okron-sandbox-path"),
        ],
        &["check", "marker"],
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("sandbox error"),
        "expected sandbox error: {text}"
    );
    assert!(!home.join("state").join("should-not-run").exists());
}

#[test]
fn gate_sandbox_allows_okron_call_and_builtin_template() {
    let (_tmp, home) = temp_home();
    assert!(run_cmd(&home, &["init"]).status.success());
    let fake_mcp = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake_mcp.py");
    assert!(run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "fake",
            "--command",
            "python3",
            "--args",
            fake_mcp.to_str().unwrap(),
        ]
    )
    .status
    .success());
    assert!(run_cmd(&home, &["config", "set", "gate_sandbox", "auto"])
        .status
        .success());
    let status = run_cmd(&home, &["sandbox", "status"]);
    let info: Value = serde_json::from_slice(&status.stdout).unwrap();
    if info["active"] != true {
        return;
    }

    // 内置模板在沙箱内可正常执行子进程并写 GATE_STATE。
    assert!(
        run_cmd(&home, &["gate", "init", "basic", "--name", "basic-sbx"])
            .status
            .success()
    );
    let out = run_cmd(
        &home,
        &[
            "check",
            "basic-sbx",
            "--env",
            "CHECK_CMD=echo sandbox-template",
        ],
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("decision    : run") && text.contains("sandbox-template"),
        "template check failed under sandbox: {text}"
    );

    // 门控脚本内可以调用 `okron call`（写审计日志/locks、经 MCP 子进程取数）。
    write_gate(
        &home,
        "caller",
        r#"#!/usr/bin/env python3
import json, os, subprocess
run = subprocess.run(
    [os.environ["OKRON_BIN"], "call", "fake", "search", "--args", '{"q":"rust"}'],
    capture_output=True, text=True, timeout=30,
)
payload = {}
try:
    payload = json.loads(run.stdout)
except Exception as exc:
    payload = {"parse_error": str(exc), "stdout": run.stdout}
print(json.dumps({
    "v": 1,
    "decision": "skip",
    "reason": "call-check",
    "context": {
        "call_rc": run.returncode,
        "call_ok": payload.get("ok", False),
        "stderr": run.stderr[:200],
    },
}))
"#,
    );
    let bin = okron_bin();
    let env_arg = format!("OKRON_BIN={}", bin.display());
    let out = run_cmd(&home, &["check", "caller", "--env", &env_arg]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("- call_rc: 0") && text.contains("- call_ok: true"),
        "okron call inside sandbox failed: {text}"
    );
}
