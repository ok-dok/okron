use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn run_cmd(home: &Path, args: &[&str]) -> Output {
    Command::new(okron_bin())
        .env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(args)
        .output()
        .expect("failed to run okron")
}

fn run_cmd_env(home: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(okron_bin());
    cmd.env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("failed to run okron")
}

#[test]
fn config_alert_metrics_and_gate_templates() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());

    let alert_file = tmp.path().join("alerts.jsonl");
    let hook = format!("cat >> '{}'", alert_file.display());
    assert!(run_cmd(&home, &["config", "set", "alert_command", &hook])
        .status
        .success());
    assert!(run_cmd(&home, &["config", "set", "runs_keep", "2"])
        .status
        .success());
    let show = run_cmd(&home, &["config", "show"]);
    assert!(show.status.success());
    let show_out = String::from_utf8_lossy(&show.stdout);
    assert!(show_out.contains("alert_command"), "show: {show_out}");
    assert!(show_out.contains("\"runs_keep\": 2"), "show: {show_out}");
    let mode = fs::metadata(home.join("config.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    // 配置错误键必须失败
    assert!(!run_cmd(&home, &["config", "set", "unknown", "x"])
        .status
        .success());

    // 3 次错误触发断路器并同步调用 alert_command
    let gate_path = home.join("gates").join("broken.sh");
    fs::write(&gate_path, "#!/bin/sh\necho boom >&2\nexit 1\n").unwrap();
    fs::set_permissions(&gate_path, fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..3 {
        let out = run_cmd_env(&home, &["run", "broken"], &[("OKRON_MAX_ERRORS", "3")]);
        assert!(out.status.success());
    }
    let alerts = fs::read_to_string(&alert_file).unwrap_or_default();
    assert!(
        alerts.contains("\"code\":\"circuit_open\""),
        "hook did not receive circuit_open: {alerts}"
    );
    assert!(alerts.contains("\"gate\":\"broken\""), "alerts: {alerts}");

    // 指标输出包含 gate/job/webhook 指标
    let metrics = run_cmd(&home, &["metrics"]);
    assert!(metrics.status.success());
    let m = String::from_utf8_lossy(&metrics.stdout);
    for needle in [
        "okron_gate_runs_total{gate=\"broken\"}",
        "okron_gate_circuit_open{gate=\"broken\"} 1",
        "okron_job_enabled",
        "okron_webhook_queue_events{status=\"queued\"}",
        "# TYPE okron_webhook_events gauge",
        "okron_webhook_dead_events 0",
        "okron_alert_hook_dropped_total 0",
        "okron_mcp_upstream_failures_total 0",
        "okron_oauth_refresh_failures_total 0",
        "okron_webhook_service_running",
    ] {
        assert!(m.contains(needle), "metrics missing {needle:?}:\n{m}");
    }

    // doctor 新增体检项
    let doc = run_cmd(&home, &["doctor"]);
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    for needle in [
        "alerts  : configured",
        "runs    :",
        "services:",
        "providers",
        "oauth   : none",
    ] {
        assert!(
            doc_out.contains(needle),
            "doctor missing {needle:?}: {doc_out}"
        );
    }
    let probe_doc = run_cmd(&home, &["doctor", "--probe"]);
    assert!(probe_doc.status.success());
    assert!(String::from_utf8_lossy(&probe_doc.stdout).contains("oauth   : none"));

    // 三个内置门控模板
    for (tpl, name) in [
        ("basic", "my-check"),
        ("git-changes", "repo-watch"),
        ("http-json", "site-watch"),
    ] {
        let out = run_cmd(&home, &["gate", "init", tpl, "--name", name]);
        assert!(
            out.status.success(),
            "gate init {tpl} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let path = home.join("gates").join(format!("{name}.py"));
        assert!(path.is_file());
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_ne!(mode & 0o111, 0, "template not executable: {mode:o}");
    }
    // 已存在时不加 --force 必须拒绝，--force 才覆盖
    assert!(
        !run_cmd(&home, &["gate", "init", "basic", "--name", "my-check"])
            .status
            .success()
    );
    assert!(run_cmd(
        &home,
        &["gate", "init", "basic", "--name", "my-check", "--force"]
    )
    .status
    .success());

    // 未配置环境变量时模板应正常输出 skip 裁决
    let chk = run_cmd(&home, &["check", "my-check"]);
    assert!(chk.status.success());
    assert!(String::from_utf8_lossy(&chk.stdout).contains("decision    : skip"));
    let chk2 = run_cmd(&home, &["check", "site-watch"]);
    assert!(chk2.status.success());
    assert!(String::from_utf8_lossy(&chk2.stdout).contains("decision    : skip"));

    // v1 清理：mcp export 已移除
    let export = run_cmd(&home, &["mcp", "export", "--target", "claude"]);
    assert!(!export.status.success());
}

#[test]
fn job_retry_notify_env_and_auto_prune_runs() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());

    let marker = tmp.path().join("marker");
    let script = tmp.path().join("flaky.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ ! -f '{}' ]; then touch '{}'; echo first-fail >&2; exit 1; fi\ncat\n",
            marker.display(),
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let notify_file = tmp.path().join("notify.txt");
    let notify_cmd = format!(
        "printf '%s\\n' \"$OKRON_STATUS\" >> '{}'; cat >> '{}'",
        notify_file.display(),
        notify_file.display()
    );

    assert!(run_cmd(
        &home,
        &[
            "agent",
            "add",
            "flaky",
            "--command",
            script.to_str().unwrap(),
            "--prompt-mode",
            "stdin",
        ]
    )
    .status
    .success());
    let add = run_cmd(
        &home,
        &[
            "job",
            "add",
            "retryjob",
            "--schedule",
            "every 1h",
            "--agent",
            "flaky",
            "--prompt",
            "hello",
            "--max-retries",
            "1",
            "--retry-backoff",
            "0",
            "--notify-cmd",
            &notify_cmd,
        ],
    );
    assert!(
        add.status.success(),
        "job add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let excluded = run_cmd(
        &home,
        &[
            "job",
            "add",
            "hookf",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "flaky",
            "--prompt",
            "handle",
            "--filter-branch",
            "main",
            "--exclude-branch",
            "wip/*",
            "--exclude-label",
            "skip-ci",
        ],
    );
    assert!(
        excluded.status.success(),
        "job add exclude flags failed: {}",
        String::from_utf8_lossy(&excluded.stderr)
    );
    let shown: Value =
        serde_json::from_slice(&run_cmd(&home, &["job", "show", "hookf"]).stdout).unwrap();
    assert_eq!(
        shown["webhook_filter"]["exclude_branches"],
        serde_json::json!(["wip/*"])
    );
    assert_eq!(
        shown["webhook_filter"]["exclude_labels"],
        serde_json::json!(["skip-ci"])
    );

    let run = run_cmd(&home, &["job", "run", "retryjob"]);
    assert!(
        run.status.success(),
        "job run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let runs_dir = home.join("runs").join("retryjob");
    let mut files: Vec<PathBuf> = fs::read_dir(&runs_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    let rec: Value = serde_json::from_str(&fs::read_to_string(&files[0]).unwrap()).unwrap();
    assert_eq!(rec["status"], "ok");
    assert_eq!(rec["attempts"], 2);
    assert_eq!(rec["stdout_tail"], "hello");

    // notify_command 必须收到环境变量与 JSON 载荷
    let notify_out = fs::read_to_string(&notify_file).unwrap_or_default();
    assert!(notify_out.starts_with("ok\n"), "notify: {notify_out}");
    assert!(
        notify_out.contains("\"status\":\"ok\""),
        "notify: {notify_out}"
    );

    // 自动裁剪：runs_keep=2 时 tick 保留最新 2 条记录
    assert!(run_cmd(&home, &["config", "set", "runs_keep", "2"])
        .status
        .success());
    for i in 0..4 {
        thread::sleep(Duration::from_millis(25));
        fs::write(
            runs_dir.join(format!("dummy-{i}.json")),
            format!("{{\"i\":{i}}}\n"),
        )
        .unwrap();
    }
    let tick = run_cmd(&home, &["tick", "--now", "2020-01-01T00:00:00", "--quiet"]);
    assert!(
        tick.status.success(),
        "tick failed: {}",
        String::from_utf8_lossy(&tick.stderr)
    );
    let remaining = fs::read_dir(&runs_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
        .count();
    assert_eq!(remaining, 2, "auto prune should keep 2 runs");
}
