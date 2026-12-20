use okron::webhook_queue::{RetryPolicy, WebhookQueue};
use serde_json::{json, Map, Value};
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
        .args(args)
        .output()
        .expect("failed to run okron")
}

fn make_dead(q: &WebhookQueue, job: &str, id: &str) {
    let payload: Map<String, Value> = serde_json::from_value(json!({"id": id})).unwrap();
    assert!(q.enqueue(job, id, &payload, Some("push")).unwrap());
    let claimed = q.claim(job, false).unwrap();
    assert_eq!(claimed.len(), 1);
    q.fail_event(
        job,
        &[id.to_string()],
        "error",
        Some("run-1"),
        "executor boom",
        RetryPolicy {
            auto_retries: 0,
            backoff_s: 0.0,
            jitter_s: 0.0,
        },
    )
    .unwrap();
}

#[test]
fn webhook_dead_filter_batch_retry_and_jitter_policy() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let queue = WebhookQueue::open(&home.join("webhook.sqlite3")).unwrap();

    make_dead(&queue, "j", "d1");
    make_dead(&queue, "j", "d2");
    make_dead(&queue, "j", "d3");

    let dead = queue
        .recent_with_status(Some("j"), Some("dead"), 10)
        .unwrap();
    assert_eq!(dead.len(), 3);
    assert_eq!(dead[0]["id"], "d3");
    assert_eq!(dead[0]["attempts"], 1);
    assert!(dead[0]["last_error"]
        .as_str()
        .unwrap_or("")
        .contains("executor boom"));

    // CLI 状态过滤
    let out = run_cmd(
        &home,
        &[
            "webhook", "events", "--job", "j", "--status", "dead", "--limit", "10",
        ],
    );
    assert!(out.status.success());
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| r["status"] == "dead"));
    let out = run_cmd(
        &home,
        &[
            "webhook", "events", "--job", "j", "--status", "ok", "--limit", "10",
        ],
    );
    assert!(out.status.success());
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(rows.is_empty());

    // 单个重放
    let one = run_cmd(&home, &["webhook", "retry", "d2", "--job", "j"]);
    assert!(one.status.success());
    let parsed: Value = serde_json::from_slice(&one.stdout).unwrap();
    assert_eq!(parsed["retried"], 1);
    let counts = queue.status_counts().unwrap();
    assert_eq!(counts.get("dead").copied().unwrap_or(0), 2);
    assert_eq!(counts.get("queued").copied().unwrap_or(0), 1);

    // 批量重放，limit 生效且按 seq 顺序
    let batch1 = run_cmd(
        &home,
        &[
            "webhook",
            "retry",
            "--all-dead",
            "--job",
            "j",
            "--limit",
            "1",
        ],
    );
    assert!(batch1.status.success());
    let parsed: Value = serde_json::from_slice(&batch1.stdout).unwrap();
    assert_eq!(parsed["retried"], 1);
    assert_eq!(parsed["all_dead"], true);
    let queued = queue
        .recent_with_status(Some("j"), Some("queued"), 10)
        .unwrap();
    assert!(queued.iter().any(|r| r["id"] == "d1"));
    assert_eq!(
        queue
            .status_counts()
            .unwrap()
            .get("dead")
            .copied()
            .unwrap_or(0),
        1
    );

    let batch2 = run_cmd(
        &home,
        &[
            "webhook",
            "retry",
            "--all-dead",
            "--job",
            "j",
            "--limit",
            "10",
        ],
    );
    assert!(batch2.status.success());
    let parsed: Value = serde_json::from_slice(&batch2.stdout).unwrap();
    assert_eq!(parsed["retried"], 1);
    assert_eq!(
        queue
            .status_counts()
            .unwrap()
            .get("dead")
            .copied()
            .unwrap_or(0),
        0
    );

    // 非法参数组合
    let bad = run_cmd(
        &home,
        &["webhook", "retry", "d1", "--all-dead", "--job", "j"],
    );
    assert!(!bad.status.success());

    // 指数退避 + 随机抖动：0 退避 + 30s 抖动落在 [now, now+30]
    let before = okron::core::now_epoch_f64();
    let payload: Map<String, Value> = serde_json::from_value(json!({"x": 1})).unwrap();
    assert!(queue.enqueue("jit", "e1", &payload, None).unwrap());
    assert_eq!(queue.claim("jit", false).unwrap().len(), 1);
    queue
        .fail_event(
            "jit",
            &["e1".to_string()],
            "timeout",
            None,
            "slow",
            RetryPolicy {
                auto_retries: 1,
                backoff_s: 0.0,
                jitter_s: 30.0,
            },
        )
        .unwrap();
    let retried = queue
        .recent_with_status(Some("jit"), Some("queued"), 5)
        .unwrap();
    assert_eq!(retried.len(), 1);
    let next = retried[0]["next_retry_at"].as_f64().unwrap();
    assert!(next >= before, "next={next} before={before}");
    assert!(next <= before + 30.5, "next={next} before={before}");
    assert_eq!(retried[0]["last_error"], "timeout: slow");

    // job CLI 字段校验
    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"])
            .status
            .success()
    );
    let add = run_cmd(
        &home,
        &[
            "job",
            "add",
            "jitjob",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--webhook-retry-jitter",
            "5",
        ],
    );
    assert!(
        add.status.success(),
        "job add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let shown: Value =
        serde_json::from_slice(&run_cmd(&home, &["job", "show", "jitjob"]).stdout).unwrap();
    assert_eq!(shown["webhook_retry_jitter_s"], 5);
    let bad_jitter = run_cmd(
        &home,
        &[
            "job",
            "add",
            "bad",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--webhook-retry-jitter",
            "9999",
        ],
    );
    assert!(!bad_jitter.status.success());
}
