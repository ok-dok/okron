use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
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

fn wait_for<F: FnMut() -> bool>(mut probe: F, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if probe() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("condition not reached within {timeout:?}");
}

struct WebhookProc {
    child: Child,
    port: u16,
}

impl WebhookProc {
    fn start(home: &Path) -> Self {
        let mut child = Command::new(okron_bin())
            .env("OKRON_HOME", home)
            .env_remove("OKCRON_HOME")
            .env_remove("OKDO_HOME")
            .args(["webhook", "serve", "--port", "0", "--workers", "2"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(
            line.contains("listening on http://127.0.0.1:"),
            "unexpected startup line: {line}"
        );
        let port: u16 = line.trim().rsplit(':').next().unwrap().parse().unwrap();
        thread::spawn(move || {
            let mut sink = String::new();
            let _ = reader.read_to_string(&mut sink);
        });
        Self { child, port }
    }

    fn stop(mut self) {
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        let status = self.child.wait().unwrap();
        assert!(status.success());
    }
}

fn http_request(
    port: u16,
    method: &str,
    path: &str,
    body: &[u8],
    headers: &[(&str, &str)],
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    if !body.is_empty() {
        stream.write_all(body).unwrap();
    }
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let code: u16 = resp
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse()
        .unwrap();
    let body = resp
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (code, body)
}

fn signed_post(port: u16, job: &str, event_id: &str, key: &[u8], body: &[u8]) -> (u16, String) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .to_string();
    let mut signed = format!("{ts}.{job}.{event_id}.").into_bytes();
    signed.extend_from_slice(body);
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(&signed);
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let path = format!("/webhook/{job}");
    http_request(
        port,
        "POST",
        &path,
        body,
        &[
            ("X-Okron-Id", event_id),
            ("X-Okron-Timestamp", &ts),
            ("X-Okron-Signature", &sig),
        ],
    )
}

#[test]
fn webhook_filter_extracts_platform_payload_fields() {
    use okron::webhook_http::event_matches_filter;
    let payload: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
        "action": "created",
        "comment": {"body": "/okron please review"},
        "pull_request": {
            "base": {"ref": "main"},
            "labels": [{"name": "needs-review"}]
        },
        "commits": [{"modified": ["src/lib.rs"]}]
    }))
    .unwrap();
    let filter = serde_json::json!({
        "actions": ["created"],
        "branches": ["main"],
        "paths": ["src/*.rs"],
        "labels": ["needs-*"],
        "comment_contains": ["/okron"]
    });
    assert!(event_matches_filter(
        Some(&filter),
        Some("issue_comment"),
        &payload
    ));

    let no_comment: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
        "action": "created",
        "comment": {"body": "thanks"},
        "pull_request": {
            "base": {"ref": "main"},
            "labels": [{"name": "needs-review"}]
        },
        "commits": [{"modified": ["src/lib.rs"]}]
    }))
    .unwrap();
    assert!(!event_matches_filter(
        Some(&filter),
        Some("issue_comment"),
        &no_comment
    ));

    let wrong_branch: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
        "action": "created",
        "comment": {"body": "/okron please review"},
        "pull_request": {
            "base": {"ref": "develop"},
            "labels": [{"name": "needs-review"}]
        },
        "commits": [{"modified": ["src/lib.rs"]}]
    }))
    .unwrap();
    assert!(!event_matches_filter(
        Some(&filter),
        Some("issue_comment"),
        &wrong_branch
    ));

    // 排除规则：任一命中即过滤，且可与正向规则叠加
    let excluded_label = serde_json::json!({
        "actions": ["created"],
        "branches": ["main"],
        "paths": ["src/*.rs"],
        "labels": ["needs-*"],
        "exclude_labels": ["needs-review"],
        "comment_contains": ["/okron"]
    });
    assert!(!event_matches_filter(
        Some(&excluded_label),
        Some("issue_comment"),
        &payload
    ));
    let excluded_comment = serde_json::json!({
        "actions": ["created"],
        "comment_contains": ["/okron"],
        "exclude_comment_contains": ["please review"]
    });
    assert!(!event_matches_filter(
        Some(&excluded_comment),
        Some("issue_comment"),
        &payload
    ));
    let allowed_label = serde_json::json!({
        "actions": ["created"],
        "branches": ["main"],
        "paths": ["src/*.rs"],
        "labels": ["needs-*"],
        "exclude_labels": ["wip"],
        "comment_contains": ["/okron"]
    });
    assert!(event_matches_filter(
        Some(&allowed_label),
        Some("issue_comment"),
        &payload
    ));
    let excluded_event = serde_json::json!({"exclude_events": ["issue*"]});
    assert!(!event_matches_filter(
        Some(&excluded_event),
        Some("issue_comment"),
        &payload
    ));
}

#[test]
fn webhook_filter_dead_retry_health_and_metrics() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());

    let marker = tmp.path().join("fail.marker");
    let fail_script = tmp.path().join("fail.sh");
    fs::write(
        &fail_script,
        format!(
            "#!/bin/sh\nif [ ! -f '{}' ]; then touch '{}'; echo fail >&2; exit 1; fi\ncat\n",
            marker.display(),
            marker.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&fail_script, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"])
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
            fail_script.to_str().unwrap(),
            "--prompt-mode",
            "stdin",
        ]
    )
    .status
    .success());

    assert!(run_cmd(&home, &["webhook", "init", "--job", "filtered"])
        .status
        .success());
    let add_filtered = run_cmd(
        &home,
        &[
            "job",
            "add",
            "filtered",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "echo",
            "--prompt",
            "handle",
            "--filter-branch",
            "main",
            "--filter-action",
            "opened",
        ],
    );
    assert!(
        add_filtered.status.success(),
        "job add filtered failed: {}",
        String::from_utf8_lossy(&add_filtered.stderr)
    );
    assert!(run_cmd(&home, &["webhook", "init", "--job", "deadjob"])
        .status
        .success());
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "deadjob",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "failer",
            "--prompt",
            "handle",
            "--webhook-max-retries",
            "0",
        ]
    )
    .status
    .success());

    let marker2 = tmp.path().join("auto.marker");
    let auto_script = tmp.path().join("autoflaky.sh");
    fs::write(
        &auto_script,
        format!(
            "#!/bin/sh\nif [ ! -f '{}' ]; then touch '{}'; echo fail >&2; exit 1; fi\ncat\n",
            marker2.display(),
            marker2.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&auto_script, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(run_cmd(
        &home,
        &[
            "agent",
            "add",
            "autoflaky",
            "--command",
            auto_script.to_str().unwrap(),
            "--prompt-mode",
            "stdin",
        ]
    )
    .status
    .success());
    assert!(run_cmd(&home, &["webhook", "init", "--job", "autojob"])
        .status
        .success());
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "autojob",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "autoflaky",
            "--prompt",
            "handle",
            "--webhook-max-retries",
            "2",
            "--webhook-retry-backoff",
            "0",
        ]
    )
    .status
    .success());

    let key_filtered = fs::read(home.join("secrets/webhook-filtered.key")).unwrap();
    let key_filtered: Vec<u8> = String::from_utf8(key_filtered)
        .unwrap()
        .trim()
        .as_bytes()
        .to_vec();
    let key_dead = fs::read(home.join("secrets/webhook-deadjob.key")).unwrap();
    let key_dead: Vec<u8> = String::from_utf8(key_dead)
        .unwrap()
        .trim()
        .as_bytes()
        .to_vec();
    let key_auto = fs::read(home.join("secrets/webhook-autojob.key")).unwrap();
    let key_auto: Vec<u8> = String::from_utf8(key_auto)
        .unwrap()
        .trim()
        .as_bytes()
        .to_vec();

    let srv = WebhookProc::start(&home);

    // 健康与指标端点
    let (code, body) = http_request(srv.port, "GET", "/healthz", &[], &[]);
    assert_eq!(code, 200);
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["queued"], 0);
    let (code, body) = http_request(srv.port, "GET", "/metrics", &[], &[]);
    assert_eq!(code, 200);
    assert!(body.contains("okron_webhook_queue_events{status=\"queued\"} 0"));
    assert!(body.contains("okron_webhook_service_up 1"));

    // 过滤不匹配：branch=dev / action=closed，返回 202 filtered 且不入队
    let body = br#"{"ref":"refs/heads/dev","action":"closed"}"#;
    let (code, resp) = signed_post(srv.port, "filtered", "ev-f1", &key_filtered, body);
    assert_eq!(code, 202);
    assert!(resp.contains("filtered"), "resp: {resp}");
    let (code, resp) = signed_post(srv.port, "filtered", "ev-f2", &key_filtered, body);
    assert_eq!(code, 202);
    assert!(resp.contains("filtered"), "resp: {resp}");
    let events = run_cmd(
        &home,
        &["webhook", "events", "--job", "filtered", "--limit", "10"],
    );
    let rows: Vec<Value> = serde_json::from_slice(&events.stdout).unwrap_or_default();
    assert!(
        rows.is_empty(),
        "filtered events should not enqueue: {rows:?}"
    );

    // 匹配的 main + opened 正常入队并执行
    let ok_body = br#"{"ref":"refs/heads/main","action":"opened"}"#;
    let (code, resp) = signed_post(srv.port, "filtered", "ev-ok", &key_filtered, ok_body);
    assert_eq!(code, 202);
    assert!(resp.contains("queued"), "resp: {resp}");
    wait_for(
        || {
            let ev = run_cmd(
                &home,
                &["webhook", "events", "--job", "filtered", "--limit", "10"],
            );
            let rows: Vec<Value> = serde_json::from_slice(&ev.stdout).unwrap_or_default();
            rows.iter()
                .any(|r| r["id"] == "ev-ok" && r["status"] == "ok")
        },
        Duration::from_secs(5),
    );

    // 失败事件进入 dead 并保留 payload / last_error / attempts
    let body = br#"{"hello":"world"}"#;
    let (code, resp) = signed_post(srv.port, "deadjob", "dead-1", &key_dead, body);
    assert_eq!(code, 202, "resp: {resp}");
    wait_for(
        || {
            let ev = run_cmd(
                &home,
                &["webhook", "events", "--job", "deadjob", "--limit", "10"],
            );
            let rows: Vec<Value> = serde_json::from_slice(&ev.stdout).unwrap_or_default();
            rows.iter()
                .any(|r| r["id"] == "dead-1" && r["status"] == "dead")
        },
        Duration::from_secs(6),
    );
    let ev = run_cmd(
        &home,
        &["webhook", "events", "--job", "deadjob", "--limit", "10"],
    );
    let rows: Vec<Value> = serde_json::from_slice(&ev.stdout).unwrap();
    let dead = rows.iter().find(|r| r["id"] == "dead-1").unwrap();
    assert_eq!(dead["attempts"], 1);
    assert!(
        dead["last_error"].as_str().unwrap_or("").contains("error"),
        "dead row: {dead}"
    );

    // 修复 agent 后重放 dead 事件：重入队执行成功，attempts=2
    fs::remove_file(&marker).unwrap();
    // 让脚本成功：移除 marker 后第一次又会失败，因此直接删掉重试失败分支不行；
    // 改写脚本为成功版本后再重放。
    fs::write(&fail_script, "#!/bin/sh\ncat\n").unwrap();
    let retry = run_cmd(&home, &["webhook", "retry", "dead-1", "--job", "deadjob"]);
    assert!(
        retry.status.success(),
        "retry failed: stdout={} stderr={}",
        String::from_utf8_lossy(&retry.stdout),
        String::from_utf8_lossy(&retry.stderr)
    );
    wait_for(
        || {
            let ev = run_cmd(
                &home,
                &["webhook", "events", "--job", "deadjob", "--limit", "10"],
            );
            let rows: Vec<Value> = serde_json::from_slice(&ev.stdout).unwrap_or_default();
            rows.iter()
                .any(|r| r["id"] == "dead-1" && r["status"] == "ok")
        },
        Duration::from_secs(6),
    );
    let ev = run_cmd(
        &home,
        &["webhook", "events", "--job", "deadjob", "--limit", "10"],
    );
    let rows: Vec<Value> = serde_json::from_slice(&ev.stdout).unwrap();
    let ok = rows.iter().find(|r| r["id"] == "dead-1").unwrap();
    assert_eq!(ok["attempts"], 2);
    assert_eq!(ok["status"], "ok");

    // 自动退避重试：首次失败自动重新入队，第二次成功，无需 manual retry
    let (code, resp) = signed_post(srv.port, "autojob", "auto-1", &key_auto, br#"{"x":1}"#);
    assert_eq!(code, 202, "resp: {resp}");
    wait_for(
        || {
            let ev = run_cmd(
                &home,
                &["webhook", "events", "--job", "autojob", "--limit", "10"],
            );
            let rows: Vec<Value> = serde_json::from_slice(&ev.stdout).unwrap_or_default();
            rows.iter()
                .any(|r| r["id"] == "auto-1" && r["status"] == "ok")
        },
        Duration::from_secs(6),
    );
    let ev = run_cmd(
        &home,
        &["webhook", "events", "--job", "autojob", "--limit", "10"],
    );
    let rows: Vec<Value> = serde_json::from_slice(&ev.stdout).unwrap();
    let auto = rows.iter().find(|r| r["id"] == "auto-1").unwrap();
    assert_eq!(auto["attempts"], 2, "auto retry row: {auto}");

    srv.stop();
}
