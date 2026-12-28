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

#[test]
fn cron_macros_and_gate_check_env_with_rss_template() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());

    // Cron 宏解析
    let daily = okron::core::parse_cron("@daily").unwrap();
    assert!(daily.minutes.contains(&0) && daily.hours.contains(&0));
    assert!(daily.doms.contains(&1));
    let hourly = okron::core::parse_cron("@hourly").unwrap();
    assert!(hourly.minutes.contains(&0));
    assert_eq!(hourly.hours.len(), 24);
    let weekly = okron::core::parse_cron("@weekly").unwrap();
    assert_eq!(weekly.dows.len(), 1);
    assert!(weekly.dows.contains(&0));

    let add = run_cmd(
        &home,
        &[
            "job",
            "add",
            "daily",
            "--schedule",
            "@daily",
            "--prompt",
            "hi",
        ],
    );
    assert!(
        add.status.success(),
        "job add @daily failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let bad = run_cmd(
        &home,
        &[
            "job",
            "add",
            "bad",
            "--schedule",
            "@sometimes",
            "--prompt",
            "hi",
        ],
    );
    assert!(!bad.status.success());

    // rss-atom 模板配合 check --env
    let init = run_cmd(&home, &["gate", "init", "rss-atom", "--name", "feed-watch"]);
    assert!(
        init.status.success(),
        "gate init rss-atom failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let feed = tmp.path().join("feed.xml");
    fs::write(
        &feed,
        r#"<?xml version="1.0"?><rss version="2.0"><channel><title>T</title>
<item><title>One</title><link>https://example.com/1</link><pubDate>Mon, 01 Jan 2024 00:00:00 GMT</pubDate></item>
</channel></rss>"#,
    )
    .unwrap();
    let feed_arg = format!("FEED_URL=file://{}", feed.display());
    // 连续两次 okron check（GATE_DRY_RUN=1）均不得写盘污染模板状态
    let first = run_cmd(&home, &["check", "feed-watch", "--env", &feed_arg]);
    assert!(first.status.success());
    let first_out = String::from_utf8_lossy(&first.stdout);
    assert!(
        first_out.contains("decision    : run"),
        "first check output: {first_out}"
    );
    let second_dry = run_cmd(&home, &["check", "feed-watch", "--env", &feed_arg]);
    assert!(second_dry.status.success());
    let second_dry_out = String::from_utf8_lossy(&second_dry.stdout);
    assert!(
        second_dry_out.contains("decision    : run"),
        "dry-run check should not write template digest: {second_dry_out}"
    );
    // 真实执行 okron run 推进模板摘要后，下次 check 应返回 skip
    let real_run = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .env("FEED_URL", format!("file://{}", feed.display()))
        .args(["run", "feed-watch", "-p", "json"])
        .output()
        .expect("failed to run okron run");
    assert!(real_run.status.success());
    let second = run_cmd(&home, &["check", "feed-watch", "--env", &feed_arg]);
    assert!(second.status.success());
    let second_out = String::from_utf8_lossy(&second.stdout);
    assert!(
        second_out.contains("decision    : skip"),
        "second check output: {second_out}"
    );

    // 非法 --env 报用法错误
    let bad_env = run_cmd(&home, &["check", "feed-watch", "--env", "NO_EQUALS"]);
    assert_eq!(bad_env.status.code(), Some(2));
}

#[test]
fn runs_max_age_and_notify_retry_success() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());

    // 旧记录按年龄裁剪
    let runs_dir = home.join("runs").join("j1");
    fs::create_dir_all(&runs_dir).unwrap();
    let old_file = runs_dir.join("old.json");
    let new_file = runs_dir.join("new.json");
    fs::write(&old_file, "{\"old\":true}\n").unwrap();
    fs::write(&new_file, "{\"new\":true}\n").unwrap();
    let touch = Command::new("touch")
        .args(["-t", "202001010000", old_file.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(touch.success());
    assert!(run_cmd(&home, &["config", "set", "runs_keep", "10"])
        .status
        .success());
    assert!(run_cmd(&home, &["config", "set", "runs_max_age_days", "1"])
        .status
        .success());
    let prune = run_cmd(&home, &["runs", "prune", "--keep", "10"]);
    assert!(
        prune.status.success(),
        "runs prune failed: {}",
        String::from_utf8_lossy(&prune.stderr)
    );
    let out: Value = serde_json::from_slice(&prune.stdout).unwrap();
    assert_eq!(out["removed"], 1, "prune: {out}");
    assert_eq!(out["kept"], 1, "prune: {out}");
    assert!(!old_file.exists() && new_file.exists());

    // notify_command 首次失败后自动重试成功
    let marker = tmp.path().join("notify.marker");
    let out_file = tmp.path().join("notify.txt");
    let notify_cmd = format!(
        "if [ ! -f '{m}' ]; then touch '{m}'; exit 1; fi; cat >> '{o}'",
        m = marker.display(),
        o = out_file.display()
    );
    let script = tmp.path().join("ok.sh");
    fs::write(&script, "#!/bin/sh\ncat\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(run_cmd(
        &home,
        &[
            "agent",
            "add",
            "ok",
            "--command",
            script.to_str().unwrap(),
            "--prompt-mode",
            "stdin",
        ]
    )
    .status
    .success());
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "notifyjob",
            "--schedule",
            "every 1h",
            "--agent",
            "ok",
            "--prompt",
            "hi",
            "--notify-cmd",
            &notify_cmd,
        ]
    )
    .status
    .success());
    let run = run_cmd(&home, &["job", "run", "notifyjob"]);
    assert!(
        run.status.success(),
        "job run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    // 重试在后台/同一路径完成；日志中应出现 notify retry
    let log = fs::read_to_string(home.join("log.jsonl")).unwrap_or_default();
    assert!(log.contains("\"kind\":\"notify\""), "log: {log}");
    assert!(log.contains("\"action\":\"retry\""), "log: {log}");
    // 等 notify 文件落盘（最多 1s）
    for _ in 0..20 {
        if fs::read_to_string(&out_file)
            .unwrap_or_default()
            .contains("\"status\":\"ok\"")
        {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let notify_out = fs::read_to_string(&out_file).unwrap_or_default();
    assert!(
        notify_out.contains("\"status\":\"ok\""),
        "notify output: {notify_out}"
    );
}
