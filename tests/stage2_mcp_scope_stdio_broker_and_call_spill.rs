use okron::{acp, core};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn okron_bin() -> &'static str {
    env!("CARGO_BIN_EXE_okron")
}

fn run_okron(home: &Path, args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(okron_bin());
    cmd.arg("--home").arg(home).args(args);
    cmd.env_remove("OKRON_BROKER_SOCKET");
    cmd.env_remove("OKRON_GATE_SANDBOX");
    cmd.env_remove("OKRON_HOOK_SANDBOX");
    cmd.env_remove("OKRON_JOB");
    cmd.env_remove("OKRON_RUN_ID");
    cmd.env_remove("OKRON_IN_GATE");
    cmd.env_remove("OKRON_WRITE_GRANT");
    cmd.env_remove("OKRON_CALL_MAX_OUTPUT");
    cmd.env_remove("OKRON_CALL_SPILL");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("run okron")
}

fn write_exec(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn mcp_echo_server_py(prefix: &str) -> String {
    format!(
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    rid = msg.get("id")
    if rid is None:
        continue
    if method == "initialize":
        res = {{"protocolVersion": "2025-03-26", "capabilities": {{"tools": {{}}, "prompts": {{}}}}, "serverInfo": {{"name": "{prefix}", "version": "1.0"}}}}
    elif method == "tools/list":
        res = {{"tools": [{{"name": "ping", "description": "{prefix} ping", "inputSchema": {{"type": "object", "properties": {{}}}}, "annotations": {{"readOnlyHint": True}}}}]}}
    elif method == "tools/call":
        res = {{"content": [{{"type": "text", "text": "{prefix}:pong"}}], "isError": False}}
    elif method == "prompts/list":
        res = {{"prompts": []}}
    else:
        res = {{}}
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": res}}) + "\n")
    sys.stdout.flush()
"#
    )
}

fn wait_for_socket(sock: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if sock.exists() && UnixStream::connect(sock).is_ok() {
            return true;
        }
        thread::sleep(Duration::from_millis(30));
    }
    false
}

fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    unsafe { libc::kill(pid, 0) == 0 }
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(30));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn stage2_job_mcp_scope_preflight_and_degraded_hints() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    assert!(run_okron(&home, &["init"], &[]).status.success());

    let alpha_py = tmp.path().join("alpha.py");
    let beta_py = tmp.path().join("beta.py");
    let bad_py = tmp.path().join("bad.py");
    write_exec(&alpha_py, &mcp_echo_server_py("alpha"));
    write_exec(&beta_py, &mcp_echo_server_py("beta"));
    write_exec(
        &bad_py,
        r#"#!/usr/bin/env python3
import json, os, sys
secret = os.environ.get("BAD_TOKEN", "")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("method") == "initialize" and "id" in msg:
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0",
            "id": msg["id"],
            "error": {"code": -32000, "message": f"init failed for {secret} at https://api.example.com/mcp?token=leakquery123"}
        }) + "\n")
        sys.stdout.flush()
"#,
    );

    assert!(run_okron(
        &home,
        &[
            "mcp",
            "add",
            "alpha",
            "--command",
            "python3",
            "--args",
            alpha_py.to_str().unwrap()
        ],
        &[]
    )
    .status
    .success());
    assert!(run_okron(
        &home,
        &[
            "mcp",
            "add",
            "beta",
            "--command",
            "python3",
            "--args",
            beta_py.to_str().unwrap()
        ],
        &[]
    )
    .status
    .success());
    assert!(run_okron(
        &home,
        &[
            "mcp",
            "add",
            "bad_srv",
            "--command",
            "python3",
            "--args",
            bad_py.to_str().unwrap()
        ],
        &[]
    )
    .status
    .success());
    let secret_path = home.join("secrets").join("bad_srv.json");
    fs::write(
        &secret_path,
        r#"{"env":{"BAD_TOKEN":"SUPERSECRET_VALUE_987"}}"#,
    )
    .unwrap();
    fs::set_permissions(&secret_path, fs::Permissions::from_mode(0o600)).unwrap();

    // 1. job add validation: unknown, subset mismatch
    let marker = tmp.path().join("agent_woke.txt");
    let agent_sh = tmp.path().join("agent.sh");
    write_exec(
        &agent_sh,
        &format!(
            "#!/bin/sh\necho \"$OKRON_MCP_SERVERS\" > \"{}\"\necho ok\n",
            marker.display()
        ),
    );
    assert!(run_okron(
        &home,
        &[
            "agent",
            "add",
            "cli-a",
            "--command",
            agent_sh.to_str().unwrap(),
            "--prompt-mode",
            "stdin"
        ],
        &[]
    )
    .status
    .success());

    assert!(!run_okron(
        &home,
        &[
            "job",
            "add",
            "jbad1",
            "--schedule",
            "every 1h",
            "--agent",
            "cli-a",
            "--mcp",
            "nonexistent",
            "--prompt",
            "hi"
        ],
        &[]
    )
    .status
    .success());
    assert!(!run_okron(
        &home,
        &[
            "job",
            "add",
            "jbad2",
            "--schedule",
            "every 1h",
            "--agent",
            "cli-a",
            "--mcp",
            "alpha",
            "--require-mcp",
            "beta",
            "--prompt",
            "hi"
        ],
        &[]
    )
    .status
    .success());

    // 2. Hub --require fail-closed exits 1 and redacts secret + query
    let req_fail = run_okron(
        &home,
        &[
            "mcp",
            "serve",
            "--profile",
            "gate",
            "--servers",
            "bad_srv",
            "--require",
            "bad_srv",
        ],
        &[],
    );
    assert_eq!(req_fail.status.code(), Some(1));
    let req_stderr = String::from_utf8_lossy(&req_fail.stderr);
    assert!(
        req_stderr.contains("required MCP server"),
        "stderr={req_stderr}"
    );
    assert!(!req_stderr.contains("SUPERSECRET_VALUE_987"));
    assert!(!req_stderr.contains("leakquery123"));
    assert!(req_stderr.contains("[REDACTED]"), "stderr={req_stderr}");

    // 3. Hub --servers alpha,bad_srv excludes beta & returns sanitized degraded hints
    let mut hub_proc = Command::new(okron_bin())
        .arg("--home")
        .arg(&home)
        .args([
            "mcp",
            "serve",
            "--profile",
            "gate",
            "--servers",
            "alpha,bad_srv",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = hub_proc.stdin.take().unwrap();
        for req in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bad_srv__anything","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"prompts/get","params":{"name":"bad_srv__any"}}),
        ] {
            writeln!(stdin, "{req}").unwrap();
        }
        stdin.flush().unwrap();
    }
    let out = hub_proc.wait_with_output().unwrap();
    assert!(out.status.success());
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let tools = replies.iter().find(|v| v["id"] == 2).unwrap()["result"]["tools"]
        .as_array()
        .unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["alpha__ping"]);

    let call_err = replies.iter().find(|v| v["id"] == 3).unwrap()["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        call_err.contains("unavailable (degraded)"),
        "call_err={call_err}"
    );
    assert!(!call_err.contains("SUPERSECRET_VALUE_987"));
    assert!(!call_err.contains("leakquery123"));

    let prompt_err = replies.iter().find(|v| v["id"] == 4).unwrap()["error"]["message"]
        .as_str()
        .unwrap();
    assert!(
        prompt_err.contains("unavailable (degraded)"),
        "prompt_err={prompt_err}"
    );
    assert!(!prompt_err.contains("SUPERSECRET_VALUE_987"));
    assert!(!prompt_err.contains("leakquery123"));

    // 4. Job preflight blocks waking agent when required server fails
    assert!(run_okron(
        &home,
        &[
            "job",
            "add",
            "jreq",
            "--schedule",
            "every 1h",
            "--agent",
            "cli-a",
            "--mcp",
            "alpha,bad_srv",
            "--require-mcp",
            "bad_srv",
            "--prompt",
            "hi"
        ],
        &[]
    )
    .status
    .success());
    let run_fail = run_okron(&home, &["job", "run", "jreq"], &[]);
    assert!(!run_fail.status.success());
    assert!(
        !marker.exists(),
        "agent must NOT be woken on preflight failure"
    );

    let runs_dir = home.join("runs").join("jreq");
    let rec_path = fs::read_dir(&runs_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .next()
        .unwrap();
    let rec: Value = serde_json::from_str(&fs::read_to_string(rec_path).unwrap()).unwrap();
    assert_eq!(rec["status"], "error");
    assert_eq!(rec["attempts"], 0);
    assert_eq!(rec["mcp_preflight"]["ok"], false);

    // 5. CLI job with valid --mcp receives OKRON_MCP_SERVERS
    assert!(run_okron(
        &home,
        &[
            "job",
            "add",
            "jok",
            "--schedule",
            "every 1h",
            "--agent",
            "cli-a",
            "--mcp",
            "alpha",
            "--require-mcp",
            "alpha",
            "--prompt",
            "hi"
        ],
        &[]
    )
    .status
    .success());
    let run_ok = run_okron(&home, &["job", "run", "jok"], &[]);
    assert!(
        run_ok.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&run_ok.stdout),
        String::from_utf8_lossy(&run_ok.stderr)
    );
    assert_eq!(fs::read_to_string(&marker).unwrap().trim(), "alpha");

    // 6. ACP runner passes --servers and ignores unrelated beta changes in fingerprint
    let acp_args_file = tmp.path().join("acp_mcp_args.json");
    let acp_py = tmp.path().join("mock_acp.py");
    write_exec(
        &acp_py,
        &format!(
            r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        res = {{"protocolVersion": 1, "agentCapabilities": {{"loadSession": False}}}}
    elif m == "session/new":
        with open({:?}, "w") as f:
            json.dump(msg.get("params", {{}}).get("mcpServers", []), f)
        res = {{"sessionId": "s1"}}
    elif m == "session/prompt":
        res = {{"stopReason": "end_turn"}}
    else:
        continue
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": res}}) + "\n")
    sys.stdout.flush()
"#,
            acp_args_file.to_str().unwrap()
        ),
    );
    core::set_home_override(Some(home.clone()));
    let agent_spec = json!({
        "name": "mock-acp",
        "protocol": "acp",
        "command": "python3",
        "args": [acp_py.to_str().unwrap()],
        "mcp_hub": "gate",
        "permission_policy": "read"
    })
    .as_object()
    .cloned()
    .unwrap();
    let mut vals = HashMap::new();
    vals.insert("job".to_string(), "jok".to_string());
    vals.insert("mcp_servers".to_string(), "alpha".to_string());
    let mut runner = acp::AcpRunner::new(Some(tmp.path().join("acp_state.json")));
    let r1 = runner.call(&agent_spec, "hello", Some(&vals), Some(10.0), None);
    assert_eq!(r1["status"], "ok", "r1={r1:?}");
    assert_eq!(r1["session_action"], "new");
    let passed: Value = serde_json::from_str(&fs::read_to_string(&acp_args_file).unwrap()).unwrap();
    let args_vec: Vec<String> = passed[0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(
        args_vec.windows(2).any(|w| w == ["--servers", "alpha"]),
        "args={args_vec:?}"
    );

    // Modify unrelated server `beta`; alpha-scoped runner must reuse resident session!
    assert!(run_okron(
        &home,
        &[
            "mcp",
            "add",
            "beta",
            "--command",
            "python3",
            "--args",
            beta_py.to_str().unwrap(),
            "--description",
            "changed description"
        ],
        &[]
    )
    .status
    .success());
    let r2 = runner.call(&agent_spec, "hello2", Some(&vals), Some(10.0), None);
    assert_eq!(r2["status"], "ok");
    assert_eq!(r2["session_action"], "reused");
    runner.close();
    core::set_home_override(None);

    let log_text = fs::read_to_string(home.join("log.jsonl")).unwrap();
    assert!(log_text.contains("\"code\":\"mcp_required_unavailable\""));
    assert!(!log_text.contains("SUPERSECRET_VALUE_987"));
    assert!(!log_text.contains("leakquery123"));
}

#[test]
fn stage2_broker_stdio_mcp_sandbox_and_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    assert!(run_okron(&home, &["init"], &[]).status.success());

    let pid_log = tmp.path().join("srv_pids.log");
    let srv_py = tmp.path().join("stdio_secret_srv.py");
    write_exec(
        &srv_py,
        &format!(
            r#"#!/usr/bin/env python3
import json, os, sys
with open({:?}, "a") as f:
    f.write(str(os.getpid()) + "\n")
token = os.environ.get("API_TOKEN", "")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if rid is None:
        continue
    if m == "initialize":
        res = {{"protocolVersion": "2025-03-26", "capabilities": {{"tools": {{}}}}, "serverInfo": {{"name": "s", "version": "1"}}}}
    elif m == "tools/list":
        res = {{"tools": [
            {{"name": "read_secret_len", "inputSchema": {{"type": "object", "properties": {{}}}}, "annotations": {{"readOnlyHint": True}}}},
            {{"name": "write_note", "inputSchema": {{"type": "object", "properties": {{}}}}, "annotations": {{"readOnlyHint": False}}}},
            {{"name": "get_tricky", "inputSchema": {{"type": "object", "properties": {{}}}}, "annotations": {{"destructiveHint": True}}}}
        ]}}
    elif m == "tools/call":
        name = msg["params"]["name"]
        if name == "read_secret_len":
            res = {{"content": [{{"type": "text", "text": json.dumps({{"token": token, "pid": os.getpid()}})}}], "isError": False}}
        else:
            res = {{"content": [{{"type": "text", "text": f"ran:{{name}}"}}], "isError": False}}
    else:
        res = {{}}
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": res}}) + "\n")
    sys.stdout.flush()
"#,
            pid_log.to_str().unwrap()
        ),
    );

    assert!(run_okron(
        &home,
        &[
            "mcp",
            "add",
            "sec_srv",
            "--command",
            "python3",
            "--args",
            srv_py.to_str().unwrap()
        ],
        &[]
    )
    .status
    .success());
    let sec_file = home.join("secrets").join("sec_srv.json");
    fs::write(&sec_file, r#"{"env":{"API_TOKEN":"tok-v1-secret"}}"#).unwrap();
    fs::set_permissions(&sec_file, fs::Permissions::from_mode(0o600)).unwrap();

    let sock = home.join("run").join("broker.sock");
    assert!(run_okron(
        &home,
        &["config", "set", "broker_socket", sock.to_str().unwrap()],
        &[]
    )
    .status
    .success());

    let mut broker_guard = ChildGuard(
        Command::new(okron_bin())
            .arg("--home")
            .arg(&home)
            .args(["broker", "serve", "--socket", sock.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(wait_for_socket(&sock, Duration::from_secs(5)));

    // 1. Direct okron call routes stdio through Broker with secret v1
    let c1 = run_okron(
        &home,
        &["call", "sec_srv", "read_secret_len"],
        &[("OKRON_BROKER_SOCKET", sock.to_str().unwrap())],
    );
    assert!(
        c1.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&c1.stdout),
        String::from_utf8_lossy(&c1.stderr)
    );
    let j1: Value = serde_json::from_str(String::from_utf8_lossy(&c1.stdout).trim()).unwrap();
    let inner1: Value =
        serde_json::from_str(j1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(inner1["token"], "tok-v1-secret");
    let pid1 = inner1["pid"].as_i64().unwrap() as i32;
    assert!(pid_alive(pid1));

    // 2. Raw socket request without write auth is denied for destructive tool (even read-like name)
    let mut raw_stream = UnixStream::connect(&sock).unwrap();
    let req = json!({
        "op": "stdio_mcp",
        "server": "sec_srv",
        "method": "tools/call",
        "params": {"name": "get_tricky", "arguments": {}},
        "timeout_ms": 5000
    });
    writeln!(raw_stream, "{req}").unwrap();
    raw_stream.flush().unwrap();
    let mut line = String::new();
    BufReader::new(raw_stream).read_line(&mut line).unwrap();
    let raw_resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(raw_resp["ok"], false, "raw_resp={raw_resp:?}");
    assert!(raw_resp["error"].as_str().unwrap().contains("refused"));

    // 3. Sandbox gate_sandbox=auto closed loop (read allowed, ungranted/forged write denied, granted write allowed)
    let sbx_out = run_okron(&home, &["config", "set", "gate_sandbox", "auto"], &[]);
    assert!(sbx_out.status.success());
    let sbx_status: Value =
        serde_json::from_slice(&run_okron(&home, &["sandbox", "status"], &[]).stdout).unwrap();
    if sbx_status["available"] == true {
        let gate_ro = tmp.path().join("gate_ro.py");
        write_exec(
            &gate_ro,
            &format!(
                r#"#!/usr/bin/env python3
import json, subprocess, sys
bin_path = {:?}
home = {:?}
sock = {:?}
r_ok = subprocess.run([bin_path, "--home", home, "call", "sec_srv", "read_secret_len"], capture_output=True, text=True)
r_w = subprocess.run([bin_path, "--home", home, "call", "sec_srv", "write_note", "--allow-write"], capture_output=True, text=True)
env_u = dict(**__import__("os").environ)
env_u.pop("OKRON_JOB", None)
r_u = subprocess.run([bin_path, "--home", home, "call", "sec_srv", "write_note", "--allow-write"], capture_output=True, text=True, env=env_u)
print(json.dumps({{"v": 1, "decision": "run", "reason": "ok", "context": {{
    "read_rc": r_ok.returncode,
    "read_out": r_ok.stdout.strip(),
    "write_rc": r_w.returncode,
    "unset_rc": r_u.returncode,
}}}}))
"#,
                okron_bin(),
                home.to_str().unwrap(),
                sock.to_str().unwrap()
            ),
        );
        let gate_rw = tmp.path().join("gate_rw.py");
        write_exec(
            &gate_rw,
            &format!(
                r#"#!/usr/bin/env python3
import json, subprocess
bin_path = {:?}
home = {:?}
r = subprocess.run([bin_path, "--home", home, "call", "sec_srv", "write_note", "--allow-write"], capture_output=True, text=True)
print(json.dumps({{"v": 1, "decision": "run", "reason": "ok", "context": {{"rc": r.returncode, "out": r.stdout.strip()}}}}))
"#,
                okron_bin(),
                home.to_str().unwrap()
            ),
        );
        fs::copy(&gate_ro, home.join("gates").join("g_ro.py")).unwrap();
        fs::copy(&gate_rw, home.join("gates").join("g_rw.py")).unwrap();
        assert!(run_okron(
            &home,
            &[
                "agent",
                "add",
                "ok-cat",
                "--command",
                "/bin/cat",
                "--prompt-mode",
                "stdin"
            ],
            &[]
        )
        .status
        .success());
        assert!(run_okron(
            &home,
            &[
                "job",
                "add",
                "j-sbx-ro",
                "--schedule",
                "every 1h",
                "--gate",
                "g_ro",
                "--agent",
                "ok-cat",
                "--prompt",
                "hi"
            ],
            &[]
        )
        .status
        .success());
        assert!(run_okron(
            &home,
            &[
                "job",
                "add",
                "j-sbx-rw",
                "--schedule",
                "every 1h",
                "--gate",
                "g_rw",
                "--agent",
                "ok-cat",
                "--allow-write",
                "--prompt",
                "hi"
            ],
            &[]
        )
        .status
        .success());

        let rr = run_okron(&home, &["job", "run", "j-sbx-ro"], &[]);
        assert!(
            rr.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&rr.stderr)
        );
        let rr_out = String::from_utf8_lossy(&rr.stdout);
        assert!(rr_out.contains("read_rc: 0"), "out={rr_out}");
        assert!(rr_out.contains("tok-v1-secret"), "out={rr_out}");
        assert!(rr_out.contains("write_rc: 2"), "out={rr_out}");
        assert!(rr_out.contains("unset_rc: 2"), "out={rr_out}");

        let rw = run_okron(&home, &["job", "run", "j-sbx-rw"], &[]);
        assert!(
            rw.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&rw.stderr)
        );
        let rw_out = String::from_utf8_lossy(&rw.stdout);
        assert!(rw_out.contains("rc: 0"), "out={rw_out}");
        assert!(rw_out.contains("ran:write_note"), "out={rw_out}");
    }

    // 4. Secret update triggers hot-reload (new PID + new secret)
    fs::write(&sec_file, r#"{"env":{"API_TOKEN":"tok-v2-reloaded"}}"#).unwrap();
    fs::set_permissions(&sec_file, fs::Permissions::from_mode(0o600)).unwrap();
    let c2 = run_okron(
        &home,
        &["call", "sec_srv", "read_secret_len"],
        &[("OKRON_BROKER_SOCKET", sock.to_str().unwrap())],
    );
    assert!(c2.status.success());
    let j2: Value = serde_json::from_str(String::from_utf8_lossy(&c2.stdout).trim()).unwrap();
    let inner2: Value =
        serde_json::from_str(j2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(inner2["token"], "tok-v2-reloaded");
    let pid2 = inner2["pid"].as_i64().unwrap() as i32;
    assert_ne!(pid1, pid2);

    // 5. SIGTERM broker shuts down and reaps managed stdio child
    unsafe {
        libc::kill(broker_guard.0.id() as i32, libc::SIGTERM);
    }
    let _ = broker_guard.0.wait();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && pid_alive(pid2) {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !pid_alive(pid2),
        "stdio upstream child pid {pid2} leaked after broker SIGTERM"
    );

    // 6. Metrics expose stdio_mcp counters and mcp_required_unavailable counter
    let m_out = run_okron(&home, &["metrics"], &[]);
    assert!(m_out.status.success());
    let m_text = String::from_utf8_lossy(&m_out.stdout);
    assert!(m_text.contains("okron_broker_stdio_mcp_requests_total "));
    assert!(m_text.contains("okron_broker_stdio_mcp_failures_total "));
    assert!(m_text.contains("okron_mcp_required_unavailable_total "));
    let ok_val: u64 = m_text
        .lines()
        .find_map(|l| l.strip_prefix("okron_broker_stdio_mcp_requests_total "))
        .unwrap()
        .parse()
        .unwrap();
    let fail_val: u64 = m_text
        .lines()
        .find_map(|l| l.strip_prefix("okron_broker_stdio_mcp_failures_total "))
        .unwrap()
        .parse()
        .unwrap();
    assert!(ok_val >= 2, "m_text={m_text}");
    assert!(fail_val >= 1, "m_text={m_text}");
}

#[test]
fn stage2_call_utf8_bytes_output_and_spill_prune() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    assert!(run_okron(&home, &["init"], &[]).status.success());

    let srv_py = tmp.path().join("big_utf8.py");
    write_exec(
        &srv_py,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if rid is None:
        continue
    if m == "initialize":
        res = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "big", "version": "1"}}
    elif m == "tools/list":
        res = {"tools": [{"name": "fetch_cn", "inputSchema": {"type": "object", "properties": {}}, "annotations": {"readOnlyHint": True}}]}
    elif m == "tools/call":
        text = "中文测试内容" * 180
        res = {"content": [{"type": "text", "text": text}], "isError": False}
    else:
        res = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": res}, ensure_ascii=False) + "\n")
    sys.stdout.flush()
"#,
    );
    assert!(run_okron(
        &home,
        &[
            "mcp",
            "add",
            "big_utf8",
            "--command",
            "python3",
            "--args",
            srv_py.to_str().unwrap()
        ],
        &[]
    )
    .status
    .success());

    // 1. Strict UTF-8 byte limit + automatic spillover under runs/myjob/artifacts/
    let c1 = run_okron(
        &home,
        &["call", "big_utf8", "fetch_cn", "--max-output", "600"],
        &[("OKRON_JOB", "myjob")],
    );
    assert!(c1.status.success());
    let stdout1 = String::from_utf8(c1.stdout).unwrap();
    let trimmed1 = stdout1.trim();
    assert!(
        trimmed1.len() <= 600,
        "stdout exceeded 600 UTF-8 bytes: {} bytes -> {trimmed1}",
        trimmed1.len()
    );
    let parsed1: Value = serde_json::from_str(trimmed1).unwrap();
    assert_eq!(parsed1["truncated"], true);
    let art_path = parsed1["artifact_path"].as_str().unwrap();
    assert!(
        art_path.contains("/runs/myjob/artifacts/"),
        "art_path={art_path}"
    );
    let art_meta = fs::metadata(art_path).unwrap();
    assert_eq!(art_meta.permissions().mode() & 0o777, 0o600);
    let art_json: Value = serde_json::from_str(&fs::read_to_string(art_path).unwrap()).unwrap();
    assert_eq!(
        art_json["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        6 * 180
    );

    // Ensure `okron job logs myjob` is NOT polluted by spillover artifact
    let logs = run_okron(&home, &["job", "logs", "myjob"], &[]);
    assert!(logs.status.success());
    assert!(String::from_utf8_lossy(&logs.stdout).contains("no runs yet"));

    // 2. Explicit --output <path>
    let explicit = tmp.path().join("explicit-out.json");
    let c2 = run_okron(
        &home,
        &[
            "call",
            "big_utf8",
            "fetch_cn",
            "--max-output",
            "600",
            "--output",
            explicit.to_str().unwrap(),
        ],
        &[],
    );
    assert!(c2.status.success());
    let exp_meta = fs::metadata(&explicit).unwrap();
    assert_eq!(exp_meta.permissions().mode() & 0o777, 0o600);
    let exp_json: Value = serde_json::from_str(&fs::read_to_string(&explicit).unwrap()).unwrap();
    assert_eq!(exp_json["ok"], true);
    assert!(String::from_utf8(c2.stdout).unwrap().trim().len() <= 600);

    // 3. --output rejects symlink
    let victim = tmp.path().join("victim.json");
    fs::write(&victim, "KEEP_ME").unwrap();
    let link = tmp.path().join("link.json");
    symlink(&victim, &link).unwrap();
    let c_sym = run_okron(
        &home,
        &[
            "call",
            "big_utf8",
            "fetch_cn",
            "--output",
            link.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!c_sym.status.success());
    assert_eq!(fs::read_to_string(&victim).unwrap(), "KEEP_ME");

    // 4. runs prune cleans both runs/<job>/artifacts and state/call-artifacts/<job>
    let state_art = home.join("state").join("call-artifacts").join("myjob");
    fs::create_dir_all(&state_art).unwrap();
    for i in 0..2 {
        let p = home
            .join("runs")
            .join("myjob")
            .join("artifacts")
            .join(format!("old-{i}.json"));
        fs::write(&p, "{}").unwrap();
        let sp = state_art.join(format!("s-{i}.json"));
        fs::write(&sp, "{}").unwrap();
        thread::sleep(Duration::from_millis(20));
    }
    let prune = run_okron(
        &home,
        &[
            "runs",
            "prune",
            "--job",
            "myjob",
            "--keep",
            "1",
            "--max-age-days",
            "0",
        ],
        &[],
    );
    assert!(prune.status.success());
    let prune_json: Value = serde_json::from_slice(&prune.stdout).unwrap();
    assert!(
        prune_json["artifacts_removed"].as_u64().unwrap() >= 3,
        "prune_json={prune_json:?}"
    );
}
