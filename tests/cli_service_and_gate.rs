use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn run_cmd(home: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(okron_bin());
    cmd.env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("failed to run okron binary")
}

#[test]
fn help_version_and_completions_install_work() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    let ver = run_cmd(&home, &["--version"], &[]);
    assert!(ver.status.success());
    let ver_out = String::from_utf8_lossy(&ver.stdout);
    assert!(
        ver_out.contains(concat!("okron ", env!("CARGO_PKG_VERSION"))),
        "got: {ver_out}"
    );

    let help = run_cmd(&home, &["-h"], &[]);
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    for expected in [
        "门控（Gate）",
        "service",
        "completions",
        "webhook",
        "典型工作流示例",
        "okron service enable",
        "okron completions --install",
    ] {
        assert!(
            help_out.contains(expected),
            "help missing {expected:?}:\n{help_out}"
        );
    }

    // Generate completion scripts to stdout
    for (sh, marker) in [
        ("zsh", "#compdef okron"),
        ("bash", "_okron()"),
        ("fish", "complete -c okron"),
    ] {
        let out = run_cmd(&home, &["completions", sh], &[]);
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(marker), "{sh} completion missing {marker:?}");
    }

    // Install completions into custom directory for all 3 shells
    let comp_dir = tmp.path().join("completions");
    for (sh, file_name) in [("zsh", "_okron"), ("bash", "okron"), ("fish", "okron.fish")] {
        let out = run_cmd(
            &home,
            &[
                "completions",
                "--install",
                "--shell",
                sh,
                "--dir",
                comp_dir.to_str().unwrap(),
            ],
            &[],
        );
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let installed = comp_dir.join(file_name);
        assert!(installed.is_file(), "expected {}", installed.display());
        let mode = fs::metadata(&installed).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }
}

#[test]
fn service_systemd_and_launchd_unit_generation_and_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let sysd_dir = tmp.path().join("systemd-user");
    let launchd_dir = tmp.path().join("launch-agents");

    assert!(run_cmd(&home, &["init"], &[]).status.success());

    // 1. Auto target without webhook configured -> only tick timer/service written
    let en1 = run_cmd(
        &home,
        &[
            "service",
            "enable",
            "--backend",
            "systemd",
            "--unit-dir",
            sysd_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        en1.status.success(),
        "{}",
        String::from_utf8_lossy(&en1.stderr)
    );
    assert!(sysd_dir.join("okron-tick.service").is_file());
    assert!(sysd_dir.join("okron-tick.timer").is_file());
    assert!(!sysd_dir.join("okron-webhook.service").exists());

    let tick_svc = fs::read_to_string(sysd_dir.join("okron-tick.service")).unwrap();
    assert!(tick_svc.contains("tick --quiet"));
    assert!(tick_svc.contains("Type=oneshot"));

    // 2. Initialize webhook key -> auto target now includes okron-webhook.service!
    assert!(run_cmd(&home, &["webhook", "init"], &[]).status.success());
    let en2 = run_cmd(
        &home,
        &[
            "service",
            "enable",
            "--backend",
            "systemd",
            "--port",
            "9876",
            "--workers",
            "6",
            "--unit-dir",
            sysd_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(en2.status.success());
    let wh_svc = fs::read_to_string(sysd_dir.join("okron-webhook.service")).unwrap();
    assert!(wh_svc.contains("webhook serve --port 9876 --workers 6"));
    assert!(wh_svc.contains("Restart=on-failure"));

    let st = run_cmd(
        &home,
        &[
            "service",
            "status",
            "--backend",
            "systemd",
            "--unit-dir",
            sysd_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(st.status.success());
    let st_out = String::from_utf8_lossy(&st.stdout);
    assert!(st_out.contains("okron-tick.timer") && st_out.contains("installed"));
    assert!(st_out.contains("okron-webhook.service") && st_out.contains("installed"));

    // Dry-run start/stop/restart with systemd backend prints systemctl commands without touching host
    for action in ["start", "restart", "stop"] {
        let dry = run_cmd(
            &home,
            &[
                "service",
                action,
                "--backend",
                "systemd",
                "--unit-dir",
                sysd_dir.to_str().unwrap(),
                "--dry-run",
            ],
            &[],
        );
        assert!(dry.status.success());
        let dry_out = String::from_utf8_lossy(&dry.stdout);
        assert!(
            dry_out.contains(&format!("systemctl --user {action} okron-tick.timer")),
            "got: {dry_out}"
        );
    }

    // Disable --remove cleans up unit files
    let dis = run_cmd(
        &home,
        &[
            "service",
            "disable",
            "--remove",
            "--backend",
            "systemd",
            "--unit-dir",
            sysd_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(dis.status.success());
    assert!(!sysd_dir.join("okron-tick.timer").exists());
    assert!(!sysd_dir.join("okron-webhook.service").exists());

    // 3. macOS launchd plist generation & removal
    let l_en = run_cmd(
        &home,
        &[
            "service",
            "enable",
            "--backend",
            "launchd",
            "--target",
            "all",
            "--unit-dir",
            launchd_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(l_en.status.success());
    let tick_plist = fs::read_to_string(launchd_dir.join("com.okron.tick.plist")).unwrap();
    let wh_plist = fs::read_to_string(launchd_dir.join("com.okron.webhook.plist")).unwrap();
    assert!(tick_plist.contains("<string>com.okron.tick</string>"));
    assert!(tick_plist.contains("<key>StartCalendarInterval</key>"));
    assert!(tick_plist.contains("<key>Second</key><integer>0</integer>"));
    assert!(wh_plist.contains("<string>com.okron.webhook</string>"));
    assert!(wh_plist.contains("<key>KeepAlive</key>"));

    let l_dis = run_cmd(
        &home,
        &[
            "service",
            "disable",
            "--remove",
            "--backend",
            "launchd",
            "--target",
            "all",
            "--unit-dir",
            launchd_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(l_dis.status.success());
    assert!(!launchd_dir.join("com.okron.tick.plist").exists());
    assert!(!launchd_dir.join("com.okron.webhook.plist").exists());
}

#[test]
fn home_override_legacy_env_and_doctor_status() {
    let tmp = TempDir::new().unwrap();
    let default_home = tmp.path().join("default-home");
    let explicit_home = tmp.path().join("explicit-home");

    // --home before subcommand wins over OKRON_HOME
    let init = run_cmd(
        &default_home,
        &["--home", explicit_home.to_str().unwrap(), "init"],
        &[],
    );
    assert!(init.status.success());
    assert!(explicit_home.join("jobs").is_dir());
    assert!(!default_home.exists());

    // --home after subcommand is rejected as unknown flag (unless passed as value to --prompt)
    let bad = run_cmd(
        &explicit_home,
        &["init", "--home", default_home.to_str().unwrap()],
        &[],
    );
    assert!(!bad.status.success());

    // Legacy ~/.okcron directory MUST be ignored when OKRON_HOME is unset
    let fake_user = tmp.path().join("user");
    let legacy_okcron = fake_user.join(".okcron");
    let expected_home = fake_user.join(".okron");
    fs::create_dir_all(&legacy_okcron).unwrap();
    let doc = Command::new(okron_bin())
        .env("HOME", &fake_user)
        .env_remove("OKRON_HOME")
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .arg("doctor")
        .output()
        .unwrap();
    assert!(doc.status.success());
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        doc_out.contains(&expected_home.to_string_lossy().to_string()),
        "expected ~/.okron in doctor output: {doc_out}"
    );
    assert!(
        !doc_out.contains(&legacy_okcron.to_string_lossy().to_string()),
        "legacy ~/.okcron must be ignored: {doc_out}"
    );
    for label in [
        "writable:",
        "secrets :",
        "hub sdk :",
        "timer   :",
        "webhook :",
    ] {
        assert!(doc_out.contains(label), "doctor missing {label}: {doc_out}");
    }
}

#[test]
fn gate_protocols_watermark_skip_budget_and_circuit_breaker() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let gates = home.join("gates");
    fs::create_dir_all(&gates).unwrap();

    // 1. Watermark + protocols (hermes, exit, json)
    let wm_gate = gates.join("wm.sh");
    fs::write(
        &wm_gate,
        "#!/bin/sh\n\
         if [ \"$OKRON_CURSOR\" = \"v2\" ]; then\n\
           echo '{\"decision\":\"skip\",\"reason\":\"up to date\"}'\n\
         else\n\
           echo '{\"decision\":\"run\",\"reason\":\"new data\",\"context\":{\"rev\":\"v2\"}}'\n\
         fi\n",
    )
    .unwrap();
    fs::set_permissions(&wm_gate, fs::Permissions::from_mode(0o755)).unwrap();

    // Dry-run check writes no state
    let chk = run_cmd(&home, &["check", "wm"], &[]);
    assert!(chk.status.success());
    let chk_out = String::from_utf8_lossy(&chk.stdout);
    assert!(chk_out.contains("decision    : run"));
    assert!(!home.join("state/wm.json").exists());

    // Protocol hermes
    let r_hermes = run_cmd(&home, &["run", "wm", "--protocol", "hermes"], &[]);
    assert!(r_hermes.status.success());
    assert!(String::from_utf8_lossy(&r_hermes.stdout).contains("{\"wakeAgent\":true}"));

    // Commit cursor=v2 -> next exit protocol returns code 10 (skip)
    let cm = run_cmd(&home, &["commit", "wm", "--cursor", "v2"], &[]);
    assert!(cm.status.success());
    let r_exit = run_cmd(&home, &["run", "wm", "--protocol", "exit"], &[]);
    assert_eq!(r_exit.status.code(), Some(10));

    // Legacy OKDO_PROTOCOL env is ignored; OKRON_PROTOCOL=json is respected
    let r_legacy = run_cmd(&home, &["run", "wm"], &[("OKDO_PROTOCOL", "json")]);
    assert!(r_legacy.status.success());
    assert!(String::from_utf8_lossy(&r_legacy.stdout).contains("{\"wakeAgent\":false}"));

    let r_json = run_cmd(&home, &["run", "wm"], &[("OKRON_PROTOCOL", "json")]);
    assert!(r_json.status.success());
    let v_json: Value = serde_json::from_slice(&r_json.stdout).unwrap();
    assert_eq!(v_json["decision"], "skip");

    // 2. Failing gate + fail_closed + circuit breaker + commit --admit reset
    let bad_script = gates.join("broken.sh");
    fs::write(&bad_script, "#!/bin/sh\necho 'boom' >&2\nexit 2\n").unwrap();
    fs::set_permissions(&bad_script, fs::Permissions::from_mode(0o755)).unwrap();

    for _ in 0..3 {
        let out = run_cmd(
            &home,
            &["run", "broken", "-p", "json"],
            &[("OKRON_ON_ERROR", "closed")],
        );
        assert!(out.status.success());
    }
    let st_json_cmd = run_cmd(&home, &["status", "--json"], &[]);
    assert!(st_json_cmd.status.success());
    let st_val: Value = serde_json::from_slice(&st_json_cmd.stdout).unwrap();
    assert_eq!(st_val["open_circuits"][0]["gate"], "broken");
    assert_eq!(st_val["gates"]["wm"]["run"], 1);
    assert_eq!(st_val["gates"]["wm"]["skip"], 3);

    // Commit --admit closes circuit breaker
    let reset = run_cmd(&home, &["commit", "broken", "--admit"], &[]);
    assert!(reset.status.success());
    let reset_val: Value = serde_json::from_slice(&reset.stdout).unwrap();
    assert_eq!(reset_val["circuit_cleared"], true);

    // Committing nonexistent ghost gate fails
    let ghost = run_cmd(&home, &["commit", "does-not-exist", "--admit"], &[]);
    assert!(!ghost.status.success());
}
