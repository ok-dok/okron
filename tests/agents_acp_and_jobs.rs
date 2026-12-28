use okron::{acp, permissions};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn fake_acp_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake_acp.py")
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
fn permission_safety_rules_and_title_spoofing_protection() {
    let empty: Vec<String> = Vec::new();
    for policy in ["read", "auto"] {
        for title in [
            "update budget",
            "prepare a read operation",
            "read and update settings",
        ] {
            assert_eq!(
                permissions::decide_permission(policy, "", title, &empty, "", "").unwrap(),
                (false, None)
            );
        }
    }
    assert_eq!(
        permissions::decide_permission("read", "", "get_notes", &empty, "", "").unwrap(),
        (true, Some("read:title".to_string()))
    );

    // command: rule only applies to kind=execute
    let cmd_allow = vec!["command:git *".to_string()];
    assert_eq!(
        permissions::decide_permission("auto", "edit", "Edit notes", &cmd_allow, "git status", "")
            .unwrap(),
        (false, None)
    );
    assert_eq!(
        permissions::decide_permission(
            "auto",
            "execute",
            "Git status",
            &cmd_allow,
            "git status",
            "shell"
        )
        .unwrap(),
        (true, Some("auto:command:git *".to_string()))
    );

    // Explicit toolCall.name prevents filename title from spoofing tool allowlist
    for allow_entry in ["tool:apply_patch", "apply_patch"] {
        let allow = vec![allow_entry.to_string()];
        assert_eq!(
            permissions::decide_permission("auto", "edit", "apply_patch", &allow, "", "write")
                .unwrap(),
            (false, None)
        );
        assert_eq!(
            permissions::decide_permission("auto", "edit", "note.txt", &allow, "", "apply_patch")
                .unwrap(),
            (true, Some(format!("auto:{allow_entry}")))
        );
        assert_eq!(
            permissions::decide_permission("auto", "edit", "apply_patch", &allow, "", "").unwrap(),
            (true, Some(format!("auto:{allow_entry}")))
        );
    }
}

#[test]
fn stop_process_reaps_sigterm_ignoring_descendant() {
    let descendant = "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); print('ready', flush=True); time.sleep(8)";
    let leader = "import subprocess, sys, time\nsubprocess.Popen([sys.executable, '-c', sys.argv[1]], stdin=subprocess.DEVNULL)\ntime.sleep(8)\n";
    let argv = vec![
        "python3".to_string(),
        "-c".to_string(),
        leader.to_string(),
        descendant.to_string(),
    ];
    let mut child = acp::start_process(&argv, None, None).unwrap();
    let stdin_slot = Mutex::new(child.stdin.take());
    let mut stdout = child.stdout.take().unwrap();
    use std::io::{BufRead, BufReader, Read};
    let mut reader = BufReader::new(&mut stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "ready");

    acp::stop_process(&mut child, &stdin_slot, 0.1);
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty());
}

#[test]
fn presets_hyphen_args_single_pass_template_and_acp_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    // Register opencode-acp preset & custom fake ACP with --args starting with '--'
    let add_oc = run_cmd(
        &home,
        &[
            "agent",
            "add",
            "oc",
            "--preset",
            "opencode-acp",
            "--mcp-hub",
            "gate",
        ],
    );
    assert!(add_oc.status.success());
    let show_oc = run_cmd(&home, &["agent", "show", "oc"]);
    let oc_val: Value = serde_json::from_slice(&show_oc.stdout).unwrap();
    assert_eq!(oc_val["command"], "opencode");
    assert_eq!(oc_val["args"], json!(["acp"]));
    assert_eq!(oc_val["protocol"], "acp");
    assert_eq!(oc_val["mcp_hub"], "gate");

    // Single-pass placeholder expansion prevents prompt containing {{job}} from re-expanding
    let mut vals = std::collections::HashMap::new();
    vals.insert("prompt".to_string(), "literal {{job}}".to_string());
    vals.insert("job".to_string(), "INJECTED".to_string());
    assert_eq!(
        okron::agents::expand("run={{prompt}}", &vals),
        "run=literal {{job}}"
    );

    // Fake ACP lifecycle: session/new -> reused -> session/load -> unconfirmed cancel -> fallback
    let trace = tmp.path().join("acp.trace");
    let fake = fake_acp_script();
    let add_fake = run_cmd(
        &home,
        &[
            "agent",
            "add",
            "peer",
            "--protocol",
            "acp",
            "--command",
            "python3",
            "--args",
            fake.to_str().unwrap(),
            "--args",
            "--acp-flag",
            "--permission-policy",
            "auto",
            "--allow-command",
            "git *",
            "--env",
            &format!("FAKE_ACP_TRACE={}", trace.display()),
            "--env",
            "FAKE_ACP_LOAD=yes",
            "--timeout",
            "2",
        ],
    );
    assert!(
        add_fake.status.success(),
        "{}",
        String::from_utf8_lossy(&add_fake.stderr)
    );

    okron::core::set_home_override(Some(home.clone()));
    let spec = okron::agents::load("peer").unwrap();
    let state_path = home.join("state/webhook/peer.json");

    {
        let mut runner = acp::AcpRunner::new(Some(state_path.clone()));
        let r1 = runner.call(&spec, "argv", None, None, None);
        assert_eq!(r1["status"], "ok", "r1: {r1:?}");
        assert_eq!(r1["session_action"], "new");
        assert!(r1["stdout"].as_str().unwrap().contains("\"--acp-flag\""));

        let r2 = runner.call(&spec, "permission-command", None, None, None);
        assert_eq!(r2["status"], "ok", "r2: {r2:?}");
        assert_eq!(r2["session_action"], "reused");
        assert!(r2["stdout"].as_str().unwrap().contains("approved"));

        let r3 = runner.call(&spec, "permission-tool", None, None, None);
        assert_eq!(r3["status"], "ok", "r3: {r3:?}");
        assert!(r3["stdout"].as_str().unwrap().contains("denied"));

        let r_missing = runner.call(&spec, "missing-reason", None, None, None);
        assert_eq!(r_missing["status"], "error");
    }

    // Reopen runner from persisted state -> session/load
    {
        let mut runner = acp::AcpRunner::new(Some(state_path.clone()));
        let r_loaded = runner.call(&spec, "check", None, None, None);
        assert_eq!(r_loaded["status"], "ok");
        assert_eq!(r_loaded["session_action"], "loaded");
        assert_eq!(r_loaded["session_id"], "s1");

        // Unconfirmed cancel (provider ignores session/cancel until grace expires) -> "interrupted", checkpoint deleted!
        let r_unconfirmed = runner.call(
            &spec,
            "ignore-cancel",
            None,
            Some(5.0),
            Some(&|| Some("replaced".to_string())),
        );
        assert_eq!(r_unconfirmed["status"], "interrupted");
        assert!(!state_path.exists());
    }
}

#[test]
fn jobs_cron_tick_isolation_and_runs_prune() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"])
            .status
            .success()
    );
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "hello",
            "--schedule",
            "every 5m",
            "--agent",
            "echo",
            "--prompt",
            "--home is just prompt text"
        ]
    )
    .status
    .success());

    // Corrupt a second job JSON -> tick must isolate it, record defect once, and still run `hello`
    fs::write(home.join("jobs/corrupt.json"), "{not-valid-json").unwrap();

    let tick1 = run_cmd(&home, &["tick", "--now", "2026-06-01T10:05:00"]);
    assert!(tick1.status.success());
    let tick1_out = String::from_utf8_lossy(&tick1.stdout);
    assert!(tick1_out.contains("hello: ok"), "got: {tick1_out}");
    assert!(home.join("internal/defects/job/corrupt.json").is_file());

    // Same minute slot is deduplicated
    let tick_dup = run_cmd(&home, &["tick", "--now", "2026-06-01T10:05:30"]);
    assert!(String::from_utf8_lossy(&tick_dup.stdout).contains("no due jobs"));

    // Next slot runs again
    let tick2 = run_cmd(&home, &["tick", "--now", "2026-06-01T10:10:00"]);
    assert!(String::from_utf8_lossy(&tick2.stdout).contains("hello: ok"));

    // Prune negative --keep exits with code 2; --keep 1 removes 1 old run
    let bad_prune = run_cmd(&home, &["runs", "prune", "--keep", "-1"]);
    assert_eq!(bad_prune.status.code(), Some(2));

    let prune = run_cmd(&home, &["runs", "prune", "--keep", "1"]);
    assert!(prune.status.success());
    let p_val: Value = serde_json::from_slice(&prune.stdout).unwrap();
    assert_eq!(p_val["kept"], 1);
    assert_eq!(p_val["removed"], 1);
}
