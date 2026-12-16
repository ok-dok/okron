use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn run_cmd(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(okron_bin())
        .env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(args)
        .output()
        .expect("failed to run okron")
}

#[test]
fn hub_initialize_is_immediate_while_slow_upstreams_initialize_in_background() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());

    let fake_mcp = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake_mcp.py");
    let add = run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "slow",
            "--command",
            "python3",
            "--args",
            fake_mcp.to_str().unwrap(),
            "--env",
            "FAKE_NAME=slow",
            "--env",
            "FAKE_STUCK=3.0",
        ],
    );
    assert!(
        add.status.success(),
        "mcp add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let started = Instant::now();
    let mut child = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(["mcp", "serve", "--profile", "gate"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut rpc = |req: Value| -> Value {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        let n = stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "hub closed stdout unexpectedly");
        serde_json::from_str(&line).unwrap()
    };

    // 旧实现会在进入主循环前同步等待上游，3s 卡顿上游会把 initialize 一起拖到 3s+。
    let init = rpc(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": "2025-03-26"}
    }));
    let init_elapsed = started.elapsed();
    assert_eq!(init["result"]["serverInfo"]["name"], "okron-hub");
    assert!(
        init_elapsed < Duration::from_millis(1500),
        "initialize should not wait for slow upstreams, took {init_elapsed:?}"
    );

    // tools/list 在首次需要时等待后台目录就绪，并返回慢启动上游的工具。
    let list_started = Instant::now();
    let list = rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let list_wait = list_started.elapsed();
    assert!(
        list_wait >= Duration::from_millis(2000),
        "expected tools/list to wait for the 3s upstream, waited only {list_wait:?}"
    );
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .collect();
    assert!(
        names.contains(&"slow__search"),
        "tools/list missing slow upstream tools: {names:?}"
    );

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}
