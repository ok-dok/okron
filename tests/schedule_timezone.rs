use chrono::{DateTime, Local};
use okron::core::{cron_matches_tz, job_is_due, parse_cron, schedule_slot};
use serde_json::{json, Value};
use std::fs;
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

fn local_at(rfc3339: &str) -> DateTime<Local> {
    DateTime::parse_from_rfc3339(rfc3339)
        .unwrap()
        .with_timezone(&Local)
}

fn ts(rfc3339: &str) -> f64 {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().timestamp() as f64
}

#[test]
fn timezone_config_validation_and_cli_tick_dst() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"])
            .status
            .success()
    );

    let bad_tz = run_cmd(
        &home,
        &[
            "job",
            "add",
            "badtz",
            "--schedule",
            "0 9 * * *",
            "--timezone",
            "Mars/Olympus",
            "--agent",
            "echo",
            "--prompt",
            "hi",
        ],
    );
    assert!(!bad_tz.status.success());
    assert!(String::from_utf8_lossy(&bad_tz.stderr).contains("timezone"));
    let interval_tz = run_cmd(
        &home,
        &[
            "job",
            "add",
            "itv",
            "--schedule",
            "every 5m",
            "--timezone",
            "Asia/Shanghai",
            "--agent",
            "echo",
            "--prompt",
            "hi",
        ],
    );
    assert!(!interval_tz.status.success());
    assert!(String::from_utf8_lossy(&interval_tz.stderr).contains("only applies to cron"));
    let webhook_tz = run_cmd(
        &home,
        &[
            "job",
            "add",
            "wh",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--timezone",
            "UTC",
            "--agent",
            "echo",
            "--prompt",
            "hi",
        ],
    );
    assert!(!webhook_tz.status.success());

    let add = run_cmd(
        &home,
        &[
            "job",
            "add",
            "tz9",
            "--schedule",
            "0 9 * * *",
            "--timezone",
            "Asia/Shanghai",
            "--agent",
            "echo",
            "--prompt",
            "morning",
        ],
    );
    assert!(
        add.status.success(),
        "job add timezone failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(home.join("jobs/tz9.json")).unwrap()).unwrap();
    assert_eq!(saved["timezone"], "Asia/Shanghai");

    // 00:59 UTC = 08:59 Asia/Shanghai -> 未到 9 点
    let out = run_cmd(&home, &["tick", "--now", "2026-06-01T00:59:00+00:00"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("no due jobs"));
    // 01:00 UTC = 09:00 Asia/Shanghai -> 到期并成功执行
    let out = run_cmd(&home, &["tick", "--now", "2026-06-01T01:00:00+00:00"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("tz9: ok"),
        "tick stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    // 同一墙上分钟重复 tick 被 last_slot 去重
    let out = run_cmd(&home, &["tick", "--now", "2026-06-01T01:00:30+00:00"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("no due jobs"));

    // DST 回拨：America/New_York 2026-11-01 01:30 出现两次（05:30 UTC EDT 与 06:30 UTC EST）
    let add = run_cmd(
        &home,
        &[
            "job",
            "add",
            "ny1",
            "--schedule",
            "30 1 * * *",
            "--timezone",
            "America/New_York",
            "--agent",
            "echo",
            "--prompt",
            "fallback",
        ],
    );
    assert!(add.status.success());
    let out = run_cmd(&home, &["tick", "--now", "2026-11-01T05:30:00+00:00"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("ny1: ok"),
        "first 01:30 tick: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = run_cmd(&home, &["tick", "--now", "2026-11-01T06:30:00+00:00"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("ny1: ok"),
        "second 01:30 tick after DST fallback should run again: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // DST 前跳：America/New_York 2026-03-08 02:30 不存在，当天不触发；次日 02:30 正常触发
    let add = run_cmd(
        &home,
        &[
            "job",
            "add",
            "ny2",
            "--schedule",
            "30 2 * * *",
            "--timezone",
            "America/New_York",
            "--agent",
            "echo",
            "--prompt",
            "spring",
        ],
    );
    assert!(add.status.success());
    let out = run_cmd(&home, &["tick", "--now", "2026-03-08T07:30:00+00:00"]);
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("ny2:"),
        "nonexistent 02:30 must not run: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = run_cmd(&home, &["tick", "--now", "2026-03-09T06:30:00+00:00"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("ny2: ok"),
        "next day 02:30 should run: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn timezone_cron_matching_and_dst_dedupe_helpers() {
    // Asia/Shanghai 固定 +08:00
    let sh =
        json!({"schedule": {"kind": "cron", "expr": "0 9 * * *"}, "timezone": "Asia/Shanghai"});
    assert!(!job_is_due(
        sh.as_object().unwrap(),
        &local_at("2026-06-01T00:59:00+00:00")
    )
    .unwrap());
    assert!(job_is_due(
        sh.as_object().unwrap(),
        &local_at("2026-06-01T01:00:00+00:00")
    )
    .unwrap());

    // 春季前跳不存在的 02:30 不匹配
    let spring =
        json!({"schedule": {"kind": "cron", "expr": "30 2 * * *"}, "timezone": "America/New_York"});
    assert!(!job_is_due(
        spring.as_object().unwrap(),
        &local_at("2026-03-08T07:30:00+00:00")
    )
    .unwrap());
    assert!(job_is_due(
        spring.as_object().unwrap(),
        &local_at("2026-03-09T06:30:00+00:00")
    )
    .unwrap());

    // 秋季回拨：同一墙上时间 01:30 两次匹配；同一分钟重复 tick 跳过；相隔一小时第二次允许
    let mut fall =
        json!({"schedule": {"kind": "cron", "expr": "30 1 * * *"}, "timezone": "America/New_York"});
    let first = local_at("2026-11-01T05:30:00+00:00");
    let second = local_at("2026-11-01T06:30:00+00:00");
    assert!(job_is_due(fall.as_object().unwrap(), &first).unwrap());
    assert_eq!(
        schedule_slot(fall.as_object().unwrap(), &first).unwrap(),
        "2026-11-01T01:30"
    );
    assert_eq!(
        schedule_slot(fall.as_object().unwrap(), &second).unwrap(),
        "2026-11-01T01:30"
    );
    {
        let obj = fall.as_object_mut().unwrap();
        obj.insert("last_slot".to_string(), json!("2026-11-01T01:30"));
        obj.insert(
            "last_run_at".to_string(),
            json!(ts("2026-11-01T05:30:00+00:00")),
        );
    }
    assert!(!job_is_due(
        fall.as_object().unwrap(),
        &local_at("2026-11-01T05:30:30+00:00")
    )
    .unwrap());
    assert!(job_is_due(fall.as_object().unwrap(), &second).unwrap());

    // 直接校验 cron_matches_tz 对跨日/星期字段
    let parsed = parse_cron("0 9 * * 1-5").unwrap();
    let tz: chrono_tz::Tz = "Asia/Shanghai".parse().unwrap();
    let monday = DateTime::parse_from_rfc3339("2026-06-01T01:00:00+00:00")
        .unwrap()
        .with_timezone(&tz);
    let saturday = DateTime::parse_from_rfc3339("2026-06-06T01:00:00+00:00")
        .unwrap()
        .with_timezone(&tz);
    assert!(cron_matches_tz(&parsed, &monday));
    assert!(!cron_matches_tz(&parsed, &saturday));

    // 非 cron 定义校验会拒绝时区
    let bad_val = json!({
        "name": "itv",
        "schedule": {"kind": "interval", "seconds": 60},
        "timezone": "UTC",
        "agent": "echo",
        "prompt": "hi"
    });
    let bad = okron::jobs::definition_problem(bad_val.as_object().unwrap());
    assert!(bad.unwrap_or_default().contains("timezone"));
}
