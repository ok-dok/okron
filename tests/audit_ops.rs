use chrono::{Duration as ChronoDuration, Local};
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
        .env("OKRON_LOG_BACKUPS", "3")
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(args)
        .output()
        .expect("failed to run okron")
}

fn ts(dt: chrono::DateTime<Local>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%z").to_string()
}

#[test]
fn audit_export_filters_time_rotations_and_fields() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());

    let now = Local::now();
    let old = json!({"ts": ts(now - ChronoDuration::hours(2)), "kind": "gate", "gate": "old", "decision": "run"});
    let alert1 = json!({"ts": ts(now - ChronoDuration::minutes(5)), "kind": "alert", "code": "circuit_open", "gate": "inbox"});
    let runrow = json!({"ts": ts(now - ChronoDuration::minutes(1)), "kind": "run", "job": "j1", "status": "error"});
    let alert2 = json!({"ts": ts(now), "kind": "alert", "code": "webhook_failed", "job": "j1"});

    fs::write(home.join("log.jsonl.1"), format!("{}\n{}\n", old, alert1)).unwrap();
    fs::write(home.join("log.jsonl"), format!("{}\n{}\n", runrow, alert2)).unwrap();

    let alerts = run_cmd(
        &home,
        &["audit", "export", "--since", "1h", "--kind", "alert"],
    );
    assert!(
        alerts.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&alerts.stderr)
    );
    let rows: Vec<Value> = String::from_utf8_lossy(&alerts.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["code"], "circuit_open");
    assert_eq!(rows[1]["code"], "webhook_failed");

    let by_job = run_cmd(&home, &["audit", "export", "--job", "j1"]);
    assert!(by_job.status.success());
    let rows: Vec<Value> = String::from_utf8_lossy(&by_job.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["kind"], "run");

    let limited = run_cmd(
        &home,
        &[
            "audit",
            "export",
            "--code",
            "webhook_failed",
            "--limit",
            "1",
        ],
    );
    assert!(limited.status.success());
    assert_eq!(String::from_utf8_lossy(&limited.stdout).lines().count(), 1);

    let pretty = run_cmd(&home, &["audit", "export", "--pretty"]);
    assert!(pretty.status.success());
    let arr: Vec<Value> = serde_json::from_slice(&pretty.stdout).unwrap();
    assert_eq!(arr.len(), 4);
    assert_eq!(arr[0]["gate"], "old");

    let summary = run_cmd(&home, &["audit", "summary", "--since", "1h"]);
    assert!(
        summary.status.success(),
        "audit summary failed: {}",
        String::from_utf8_lossy(&summary.stderr)
    );
    let sum: Value = serde_json::from_slice(&summary.stdout).unwrap();
    assert_eq!(sum["total"], 3);
    assert_eq!(sum["by_kind"]["alert"], 2);
    assert_eq!(sum["by_kind"]["run"], 1);
    assert_eq!(sum["alerts_by_code"]["circuit_open"], 1);
    assert_eq!(sum["alerts_by_code"]["webhook_failed"], 1);
    assert_eq!(sum["jobs"]["j1"]["error"], 1);
    assert!(sum["since"].as_str().is_some());
    assert!(sum["until"].as_str().is_some());

    let bad = run_cmd(&home, &["audit", "export", "--since", "not-a-time"]);
    assert_eq!(bad.status.code(), Some(2));
    let bad_job = run_cmd(&home, &["audit", "export", "--job", "../escape"]);
    assert_eq!(bad_job.status.code(), Some(2));
}
