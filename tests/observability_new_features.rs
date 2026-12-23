use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn run_cmd(home: &Path, args: &[&str]) -> Output {
    Command::new(okron_bin())
        .env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .env_remove("OKRON_BROKER_SOCKET")
        .env_remove("OKRON_GATE_SANDBOX")
        .args(args)
        .output()
        .expect("failed to run okron")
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

fn append_log_row(home: &Path, row: Value) {
    let path = home.join("log.jsonl");
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(f, "{row}").unwrap();
}

#[test]
fn doctor_and_metrics_cover_broker_sandbox_timezone_and_new_counters() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"])
            .status
            .success()
    );
    assert!(run_cmd(&home, &["config", "set", "gate_sandbox", "auto"])
        .status
        .success());
    let add = run_cmd(
        &home,
        &[
            "job",
            "add",
            "tzjob",
            "--schedule",
            "0 9 * * *",
            "--timezone",
            "Asia/Shanghai",
            "--agent",
            "echo",
            "--prompt",
            "hi",
        ],
    );
    assert!(add.status.success());

    let sbx_status = run_cmd(&home, &["sandbox", "status"]);
    let sbx_info: Value = serde_json::from_slice(&sbx_status.stdout).unwrap();
    let sbx_active = sbx_info["active"] == true;

    let doc = run_cmd(&home, &["doctor"]);
    assert!(doc.status.success());
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        doc_out.contains("jobs    : 1 (timezone=1)"),
        "doctor jobs/timezone missing: {doc_out}"
    );
    assert!(
        doc_out.contains("broker  : not configured"),
        "doctor broker default missing: {doc_out}"
    );
    if sbx_active {
        assert!(
            doc_out.contains("sandbox : auto via "),
            "doctor sandbox active missing: {doc_out}"
        );
    } else {
        assert!(
            doc_out.contains("sandbox : ⚠ auto unavailable"),
            "doctor sandbox unavailable missing: {doc_out}"
        );
    }

    // Broker 启动后 doctor 应显示 ok + 版本；停止后显示 unreachable。
    let socket = tmp.path().join("broker.sock");
    assert!(run_cmd(
        &home,
        &["config", "set", "broker_socket", socket.to_str().unwrap()]
    )
    .status
    .success());
    let mut broker = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(["broker", "serve", "--socket", socket.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "broker socket did not appear");
        thread::sleep(Duration::from_millis(25));
    }
    let doc = run_cmd(&home, &["doctor"]);
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        doc_out.contains("broker  : ok (unix://") && doc_out.contains(env!("CARGO_PKG_VERSION")),
        "doctor broker reachable missing: {doc_out}"
    );
    unsafe {
        libc::kill(broker.id() as i32, libc::SIGTERM);
    }
    assert!(wait_child_timeout(&mut broker, Duration::from_secs(5)).success());
    let doc = run_cmd(&home, &["doctor"]);
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        doc_out.contains("broker  : ⚠ configured but unreachable"),
        "doctor broker unreachable missing: {doc_out}"
    );

    // 审计日志写入各类动作，metrics 应输出对应计数器与 sandbox/broker gauge。
    append_log_row(
        &home,
        serde_json::json!({"kind":"webhook","action":"rate_limited"}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"webhook","action":"files_fetched"}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"webhook","action":"files_fetched"}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"webhook","action":"files_fetch_failed"}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"oauth","action":"discovered"}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"oauth","action":"discovery_failed"}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"broker","action":"http_mcp","ok":true}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"broker","action":"http_mcp","ok":true}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"broker","action":"http_mcp","ok":true}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"broker","action":"http_mcp","ok":false}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"hub","action":"sampling","ok":true}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"hub","action":"sampling","ok":true}),
    );
    append_log_row(
        &home,
        serde_json::json!({"kind":"hub","action":"sampling","ok":false}),
    );

    let metrics = run_cmd(&home, &["metrics"]);
    assert!(metrics.status.success());
    let text = String::from_utf8_lossy(&metrics.stdout);
    for needle in [
        "okron_webhook_rate_limited_total 1",
        "okron_webhook_files_fetched_total 2",
        "okron_webhook_file_fetch_failures_total 1",
        "okron_oauth_discoveries_total 1",
        "okron_oauth_discovery_failures_total 1",
        "okron_broker_http_mcp_requests_total 3",
        "okron_broker_http_mcp_failures_total 1",
        "okron_mcp_sampling_requests_total 2",
        "okron_mcp_sampling_failures_total 1",
        "okron_gate_sandbox_configured 1",
        "okron_broker_configured 1",
    ] {
        assert!(text.contains(needle), "metrics missing {needle:?}:\n{text}");
    }
    if sbx_active {
        assert!(
            text.contains("okron_gate_sandbox_active 1"),
            "metrics: {text}"
        );
        assert!(
            text.contains("okron_gate_sandbox_available 1"),
            "metrics: {text}"
        );
    }
}
