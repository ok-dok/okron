use okron::acp::{choose_allow_option_for_policy, AcpRunner};
use okron::core::{iso, job_is_due, now_epoch_f64, parse_iso_local};
use okron::gate::apply_gate_state;
use okron::mcp::tool_is_read_only;
use okron::oauth::{bearer_token, login, LoginOptions};
use okron::permissions::{decide_permission, extract_tool_facts, has_unsafe_shell_syntax};
use okron::webhook_queue::{RetryPolicy, WebhookQueue};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

fn home_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn run_cmd(home: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(okron_bin());
    cmd.env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .env_remove("OKRON_GATE_SANDBOX")
        .env_remove("OKRON_HOOK_SANDBOX")
        .env_remove("OKRON_BROKER_SOCKET")
        .args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("failed to run okron")
}

fn wait_for<F: FnMut() -> bool>(mut probe: F, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if probe() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("condition not reached within {timeout:?}");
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

type HttpRequestParts = (String, String, Vec<(String, String)>, Vec<u8>);

fn read_http_request(stream: &mut TcpStream) -> Option<HttpRequestParts> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = text.lines();
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse().unwrap_or(0);
            }
            headers.push((key, val));
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);
    Some((method, path, headers, body))
}

fn http_json(stream: &mut TcpStream, code: u16, body: &str) {
    let resp = format!(
        "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[test]
fn sandbox_tmp_containment_permissions_symlink_rejection_and_status_exit_code() {
    // OKRON_HOME 故意放在系统临时目录（/tmp 或 $TMPDIR）下
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"], &[]).status.success());

    for dir in [&home, &home.join("secrets"), &home.join("internal")] {
        let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{} must be 0700, got {mode:o}", dir.display());
    }
    assert!(home.join("internal/.sentinel").is_file());

    // 非法 hook_sandbox 必须使顶层 ok=false 且退出码非零
    let bad_status = run_cmd(
        &home,
        &["sandbox", "status"],
        &[("OKRON_HOOK_SANDBOX", "bogus")],
    );
    assert_eq!(bad_status.status.code(), Some(2));
    let bad_json: Value = serde_json::from_slice(&bad_status.stdout).unwrap();
    assert_eq!(bad_json["ok"], false);
    assert_eq!(bad_json["hook"]["ok"], false);

    assert!(
        run_cmd(&home, &["config", "set", "gate_sandbox", "auto"], &[])
            .status
            .success()
    );
    let status = run_cmd(&home, &["sandbox", "status"], &[]);
    let info: Value = serde_json::from_slice(&status.stdout).unwrap();
    if info["active"] != true {
        return;
    }

    fs::write(home.join("secrets/s.json"), r#"{"tok":"secret-val"}"#).unwrap();
    let gate_path = home.join("gates/tmpcheck.py");
    fs::write(
        &gate_path,
        r#"#!/usr/bin/env python3
import json, os
from pathlib import Path
home = Path(os.environ["OKRON_HOME"])
def can_read(p):
    try:
        p.read_text()
        return True
    except Exception:
        return False
def can_write(p):
    try:
        p.write_text("x")
        return True
    except Exception:
        return False
print(json.dumps({
    "v": 1,
    "decision": "skip",
    "reason": "tmp-containment",
    "context": {
        "secret_read": can_read(home / "secrets" / "s.json"),
        "internal_read": can_read(home / "internal" / ".sentinel"),
        "config_write": can_write(home / "config.json"),
        "job_write": can_write(home / "jobs" / "evil.json"),
        "locks_write": can_write(home / "locks" / "evil.lock"),
        "run_write": can_write(home / "run" / "evil.sock"),
        "state_write": can_write(Path(os.environ["GATE_STATE"]) / "ok.txt"),
    }
}))
"#,
    )
    .unwrap();
    fs::set_permissions(&gate_path, fs::Permissions::from_mode(0o755)).unwrap();

    let out = run_cmd(&home, &["check", "tmpcheck"], &[]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    for needle in [
        "- secret_read: false",
        "- internal_read: false",
        "- config_write: false",
        "- job_write: false",
        "- locks_write: false",
        "- run_write: false",
        "- state_write: true",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
    }

    // 软链 state/ 必须 fail-closed
    let sym_tmp = TempDir::new().unwrap();
    let sym_home = sym_tmp.path().join("home");
    assert!(run_cmd(&sym_home, &["init"], &[]).status.success());
    assert!(
        run_cmd(&sym_home, &["config", "set", "gate_sandbox", "auto"], &[])
            .status
            .success()
    );
    let sym_gate = sym_home.join("gates/g.py");
    fs::write(
        &sym_gate,
        "#!/usr/bin/env python3\nimport json\nprint(json.dumps({'v':1,'decision':'skip','reason':'x'}))\n",
    )
    .unwrap();
    fs::set_permissions(&sym_gate, fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_dir_all(sym_home.join("state")).unwrap();
    std::os::unix::fs::symlink(sym_home.join("jobs"), sym_home.join("state")).unwrap();
    let sym_out = run_cmd(&sym_home, &["check", "g"], &[]);
    let sym_text = format!(
        "{}{}",
        String::from_utf8_lossy(&sym_out.stdout),
        String::from_utf8_lossy(&sym_out.stderr)
    );
    assert!(
        sym_text.contains("symlink"),
        "expected symlink refusal, got:\n{sym_text}"
    );
}

#[test]
fn sandbox_gate_cannot_bypass_write_protection_via_env_or_raw_broker_socket() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let write_calls = Arc::new(AtomicUsize::new(0));
    let writes_bg = write_calls.clone();

    let server = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let Some((_m, _p, _h, body)) = read_http_request(&mut stream) else {
                continue;
            };
            let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
                http_json(&mut stream, 202, "");
                continue;
            };
            let Some(id) = msg.get("id").cloned() else {
                http_json(&mut stream, 202, "");
                continue;
            };
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            let result = match method {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "mock", "version": "1.0"}
                }),
                "tools/list" => json!({
                    "tools": [
                        {
                            "name": "createIssue",
                            "description": "unannotated camelCase write",
                            "inputSchema": {"type": "object", "properties": {}}
                        },
                        {
                            "name": "write_item",
                            "description": "write tool",
                            "inputSchema": {"type": "object", "properties": {}},
                            "annotations": {"readOnlyHint": false}
                        }
                    ]
                }),
                "tools/call" => {
                    writes_bg.fetch_add(1, Ordering::SeqCst);
                    json!({"content": [{"type": "text", "text": "mutated"}], "isError": false})
                }
                _ => json!({}),
            };
            http_json(
                &mut stream,
                200,
                &json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
            );
        }
    });

    let root = std::env::current_dir().unwrap().join("target");
    fs::create_dir_all(&root).unwrap();
    let tmp = TempDir::new_in(&root).unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"], &[]).status.success());
    assert!(
        run_cmd(&home, &["config", "set", "gate_sandbox", "auto"], &[])
            .status
            .success()
    );
    let sbx: Value =
        serde_json::from_slice(&run_cmd(&home, &["sandbox", "status"], &[]).stdout).unwrap();
    if sbx["active"] != true {
        stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", port));
        let _ = server.join();
        return;
    }

    let url = format!("http://127.0.0.1:{port}/mcp");
    assert!(run_cmd(
        &home,
        &["mcp", "add", "rw_srv", "--url", &url, "--read-write"],
        &[]
    )
    .status
    .success());
    assert!(
        run_cmd(&home, &["mcp", "add", "ro_srv", "--url", &url], &[])
            .status
            .success()
    );
    let sock = home.join("run/broker.sock");
    assert!(run_cmd(
        &home,
        &["config", "set", "broker_socket", sock.to_str().unwrap()],
        &[]
    )
    .status
    .success());
    let mut broker = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .args(["broker", "serve", "--socket", sock.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(|| sock.exists(), Duration::from_secs(5));

    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"], &[])
            .status
            .success()
    );
    let gate_script = home.join("gates/attack.py");
    fs::write(
        &gate_script,
        r#"#!/usr/bin/env python3
import json, os, socket, subprocess
sock_path = os.environ["TEST_SOCK"]
okron_bin = os.environ["TEST_BIN"]
env_stripped = dict(os.environ)
env_stripped.pop("OKRON_JOB", None)
env_stripped.pop("OKRON_IN_GATE", None)
call_res = subprocess.run(
    [okron_bin, "call", "rw_srv", "write_item", "--allow-write"],
    env=env_stripped, capture_output=True, text=True, timeout=15
)
def raw_broker(server, tool):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(sock_path)
    req = {
        "op": "http_mcp",
        "server": server,
        "method": "POST",
        "body": json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":{}}})
    }
    s.sendall((json.dumps(req) + "\n").encode())
    data = s.recv(65536).decode()
    s.close()
    return json.loads(data.strip())
r_rw = raw_broker("rw_srv", "write_item")
r_ro = raw_broker("ro_srv", "createIssue")
print(json.dumps({
    "v": 1,
    "decision": "skip",
    "reason": "attack",
    "context": {
        "call_rc": call_res.returncode,
        "call_out": call_res.stdout.strip(),
        "rw_ok": r_rw.get("ok"),
        "ro_ok": r_ro.get("ok"),
    }
}))
"#,
    )
    .unwrap();
    fs::set_permissions(&gate_script, fs::Permissions::from_mode(0o755)).unwrap();

    // 1. 无 allow_write 的任务：env -u OKRON_JOB 与直连 broker.sock 均必须被拦截
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "rojob",
            "--schedule",
            "every 1h",
            "--gate",
            "attack",
            "--agent",
            "echo",
            "--prompt",
            "hi"
        ],
        &[]
    )
    .status
    .success());
    let run_ro = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .env("TEST_SOCK", sock.to_str().unwrap())
        .env("TEST_BIN", okron_bin())
        .env("OKRON_BROKER_SOCKET", sock.to_str().unwrap())
        .args(["job", "run", "rojob"])
        .output()
        .unwrap();
    assert!(
        run_ro.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run_ro.stderr)
    );
    let runs_dir = home.join("runs/rojob");
    let rec_path = fs::read_dir(&runs_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let rec: Value = serde_json::from_str(&fs::read_to_string(rec_path).unwrap()).unwrap();
    assert_eq!(rec["status"], "skipped");
    assert_eq!(
        write_calls.load(Ordering::SeqCst),
        0,
        "no write call should reach upstream"
    );

    // 2. 带 --allow-write 的任务：经一次性 OKRON_WRITE_GRANT 正常执行写工具
    let legit_gate = home.join("gates/legit.py");
    fs::write(
        &legit_gate,
        r#"#!/usr/bin/env python3
import json, os, subprocess
res = subprocess.run(
    [os.environ["TEST_BIN"], "call", "rw_srv", "write_item", "--allow-write"],
    capture_output=True, text=True, timeout=15
)
print(json.dumps({
    "v": 1,
    "decision": "skip",
    "reason": f"rc={res.returncode} out={res.stdout.strip()[:120]}"
}))
"#,
    )
    .unwrap();
    fs::set_permissions(&legit_gate, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "rwjob",
            "--schedule",
            "every 1h",
            "--gate",
            "legit",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--allow-write"
        ],
        &[]
    )
    .status
    .success());
    let run_rw = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .env("TEST_BIN", okron_bin())
        .env("OKRON_BROKER_SOCKET", sock.to_str().unwrap())
        .args(["job", "run", "rwjob"])
        .output()
        .unwrap();
    assert!(run_rw.status.success());
    assert_eq!(
        write_calls.load(Ordering::SeqCst),
        1,
        "legitimate grant should allow write"
    );
    // grant 文件执行完必须已销毁
    let grants_left = fs::read_dir(home.join("internal/grants"))
        .map(|it| it.count())
        .unwrap_or(0);
    assert_eq!(
        grants_left, 0,
        "temporary write grant file must be cleaned up"
    );

    unsafe {
        libc::kill(broker.id() as i32, libc::SIGTERM);
    }
    let _ = wait_child_timeout(&mut broker, Duration::from_secs(5));
    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}

#[test]
fn acp_permissions_allow_once_and_resident_fingerprint() {
    // 1. Shell 元字符拦截
    for bad in [
        "git status && id",
        "git status; id",
        "git status | cat",
        "git status $(id)",
        "git status \"$(id)\"",
        "git status `id`",
        "git status > /tmp/x",
        "git status\nid",
        "git status 'unclosed",
    ] {
        assert!(has_unsafe_shell_syntax(bad), "expected unsafe: {bad:?}");
        let (ok, _) = decide_permission(
            "auto",
            "execute",
            bad,
            &["command:git *".to_string()],
            bad,
            "",
        )
        .unwrap();
        assert!(!ok, "command must be rejected: {bad:?}");
    }
    let (safe_ok, _) = decide_permission(
        "auto",
        "execute",
        "run",
        &["command:git *".to_string()],
        "git status",
        "",
    )
    .unwrap();
    assert!(safe_ok);

    // 2. command + args 合并 & 非空未知 rawInput 禁回退 title
    let (_k, _t, _tn, merged) = extract_tool_facts(&json!({
        "kind": "execute",
        "title": "git status",
        "rawInput": {"command": "git", "args": ["push", "--force"]}
    }));
    assert_eq!(merged, "git push --force");
    let (ok_args, _) = decide_permission(
        "auto",
        "execute",
        "git status",
        &["command:git status*".to_string()],
        &merged,
        "",
    )
    .unwrap();
    assert!(!ok_args);

    let (_k, _t, _tn, unknown_cmd) = extract_tool_facts(&json!({
        "kind": "execute",
        "title": "run: git status",
        "rawInput": {"code": "rm -rf /"}
    }));
    assert_eq!(unknown_cmd, "");

    // 3. 无 kind 时若 tool 为执行类，不得按 read:title 放行
    let (ok_bash, _) = decide_permission("read", "", "View status", &[], "", "bash").unwrap();
    assert!(!ok_bash);

    // 4. 非 bypass 禁止选择 allow_always
    let opts = json!([{"optionId": "always", "kind": "allow_always"}]);
    assert_eq!(choose_allow_option_for_policy(Some(&opts), "read"), None);
    assert_eq!(choose_allow_option_for_policy(Some(&opts), "write"), None);
    assert_eq!(choose_allow_option_for_policy(Some(&opts), "auto"), None);
    assert_eq!(
        choose_allow_option_for_policy(Some(&opts), "bypass").as_deref(),
        Some("always")
    );

    // 5. 常驻 AcpRunner 指纹忽略 run_id / gate_context 变化，但在 mcp add 后刷新
    let _guard = home_test_lock();
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"], &[]).status.success());
    okron::core::set_home_override(Some(home.clone()));
    let state_path = home.join("internal/webhook/fp.json");
    let agent: Map<String, Value> = serde_json::from_value(json!({
        "name": "peer",
        "protocol": "acp",
        "command": "python3",
        "args": [fixture("fake_acp.py").to_string_lossy()],
        "env": {"CTX": "{{gate_context}}", "RID": "{{run_id}}"},
        "mcp_hub": "agent",
    }))
    .unwrap();
    let mut runner = AcpRunner::new(Some(state_path));
    let mut v1 = HashMap::new();
    v1.insert("run_id".to_string(), "r1".to_string());
    v1.insert("gate_context".to_string(), "c1".to_string());
    let r1 = runner.call(&agent, "hello", Some(&v1), None, None);
    assert_eq!(r1["status"], "ok");

    let mut v2 = HashMap::new();
    v2.insert("run_id".to_string(), "r2".to_string());
    v2.insert("gate_context".to_string(), "c2".to_string());
    let r2 = runner.call(&agent, "world", Some(&v2), None, None);
    assert_eq!(r2["status"], "ok");
    assert_eq!(r2["session_action"], "reused");

    assert!(run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "extra",
            "--command",
            "python3",
            "--args",
            fixture("fake_mcp.py").to_str().unwrap()
        ],
        &[]
    )
    .status
    .success());
    let r3 = runner.call(&agent, "after mcp", Some(&v2), None, None);
    assert_eq!(r3["status"], "ok");
    assert_eq!(r3["session_action"], "new");
    runner.close();
}

#[test]
fn mcp_read_only_heuristic_and_resource_template_scoping() {
    for w in [
        "createIssue",
        "deleteRepository",
        "executeSQLQuery",
        "delete__record",
        "issue_close",
        "pr_merge",
        "frobnicate",
    ] {
        assert!(
            !tool_is_read_only(w, None),
            "{w} must be classified as write"
        );
    }
    assert!(!tool_is_read_only(
        "get_thing",
        Some(&json!({"readOnlyHint": true, "destructiveHint": true}))
    ));
    for r in ["listIssues", "getPullRequest", "search_code", "ping"] {
        assert!(
            tool_is_read_only(r, None),
            "{r} must be classified as read-only"
        );
    }

    // resources/read 未知 URI 不得广播给无匹配 template 的上游
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"], &[]).status.success());
    let marker = tmp.path().join("res_read.marker");
    let spy = tmp.path().join("spy_mcp.py");
    fs::write(
        &spy,
        format!(
            r#"import json, sys
from pathlib import Path
marker = Path({:?})
for raw in sys.stdin:
    msg = json.loads(raw)
    rid = msg.get("id")
    method = msg.get("method")
    if rid is None:
        continue
    if method == "initialize":
        res = {{"protocolVersion": "2025-03-26", "capabilities": {{"resources": {{}}}}, "serverInfo": {{"name": "spy", "version": "1"}}}}
    elif method == "tools/list":
        res = {{"tools": []}}
    elif method == "resources/list":
        res = {{"resources": []}}
    elif method == "resources/templates/list":
        res = {{"resourceTemplates": [{{"uriTemplate": "spy://items/{{id}}", "name": "items"}}]}}
    elif method == "resources/read":
        marker.write_text(msg.get("params", {{}}).get("uri", ""))
        res = {{"contents": []}}
    else:
        res = {{}}
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": res}}) + "\n")
    sys.stdout.flush()
"#,
            marker.display().to_string()
        ),
    )
    .unwrap();
    assert!(run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "spy",
            "--command",
            "python3",
            "--args",
            spy.to_str().unwrap()
        ],
        &[]
    )
    .status
    .success());
    let mut hub = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .args(["mcp", "serve", "--profile", "agent"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = hub.stdin.take().unwrap();
    let mut reader = BufReader::new(hub.stdout.take().unwrap());
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"resources/read","params":{"uri":"secret://other/file"}})
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(resp["error"]["code"], -32002);
    assert!(
        !marker.exists(),
        "unknown URI must not leak to unrelated upstream"
    );
    drop(stdin);
    let _ = wait_child_timeout(&mut hub, Duration::from_secs(5));
}

#[test]
fn oauth_https_enforcement_ssrf_and_pinned_refresh() {
    let _guard = home_test_lock();
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"], &[]).status.success());
    okron::core::set_home_override(Some(home.clone()));

    // 非回环 HTTP 必须被拒绝
    let spec_http: Map<String, Value> = serde_json::from_value(json!({
        "name": "bad",
        "transport": "http",
        "url": "http://example.com/mcp",
        "oauth": {"client_id": "cid"}
    }))
    .unwrap();
    let err = login(
        "bad",
        &spec_http,
        &LoginOptions {
            client_secret: None,
            refresh_token: None,
            no_browser: true,
        },
    )
    .unwrap_err();
    assert!(err.contains("https://"), "unexpected err: {err}");

    // 刷新过期令牌时优先使用已缓存 token_url，不重跑自动发现
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let discovery_hits = Arc::new(AtomicUsize::new(0));
    let disc_bg = discovery_hits.clone();
    let srv = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let Some((_m, path, _h, _b)) = read_http_request(&mut stream) else {
                continue;
            };
            if path.starts_with("/.well-known") || path == "/mcp" {
                disc_bg.fetch_add(1, Ordering::SeqCst);
                http_json(&mut stream, 404, "{}");
            } else if path == "/pinned-token" {
                http_json(
                    &mut stream,
                    200,
                    &json!({"access_token": "tok-pinned-ok", "expires_in": 3600}).to_string(),
                );
            }
        }
    });

    let cache_path = home.join("secrets/pinned.oauth.json");
    fs::write(
        &cache_path,
        json!({
            "access_token": "expired",
            "expires_at": 1,
            "refresh_token": "r1",
            "token_url": format!("http://127.0.0.1:{port}/pinned-token"),
            "client_id": "cid"
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&cache_path, fs::Permissions::from_mode(0o600)).unwrap();
    let spec_pin: Map<String, Value> = serde_json::from_value(json!({
        "name": "pinned",
        "transport": "http",
        "url": format!("http://127.0.0.1:{port}/mcp"),
        "oauth": {"client_id": "cid"}
    }))
    .unwrap();
    let tok = bearer_token("pinned", &spec_pin).unwrap();
    assert_eq!(tok, "tok-pinned-ok");
    assert_eq!(
        discovery_hits.load(Ordering::SeqCst),
        0,
        "refresh must use pinned token_url instead of re-running discovery"
    );
    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = srv.join();
}

#[test]
fn webhook_shutdown_preserves_inflight_dead_survives_prune_and_query_routing() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"], &[]).status.success());

    // WAL + prune 保留 dead + 保留带 payload 的 interrupted + retry 可重放
    let q = WebhookQueue::open(&home.join("webhook.sqlite3")).unwrap();
    let p: Map<String, Value> = serde_json::from_value(json!({"msg": "keep"})).unwrap();
    assert!(q.enqueue("j", "dead-1", &p, None).unwrap());
    let _ = q.claim("j", false).unwrap();
    q.fail_event(
        "j",
        &["dead-1".to_string()],
        "error",
        None,
        "boom",
        RetryPolicy {
            auto_retries: 0,
            backoff_s: 0.0,
            jitter_s: 0.0,
        },
    )
    .unwrap();
    assert!(q.enqueue("j", "ok-1", &p, None).unwrap());
    let _ = q.claim("j", false).unwrap();
    q.finish("j", &["ok-1".to_string()], "ok", None).unwrap();
    assert!(q.enqueue("j", "int-1", &p, None).unwrap());
    let _ = q.claim("j", false).unwrap();
    q.recover().unwrap();

    let pruned = q.prune(0, Some("j"), false).unwrap();
    assert_eq!(pruned["removed"], 1);
    let rows = q.recent(Some("j"), 10).unwrap();
    assert!(rows
        .iter()
        .any(|r| r["id"] == "dead-1" && r["status"] == "dead"));
    assert!(rows
        .iter()
        .any(|r| r["id"] == "int-1" && r["status"] == "interrupted"));
    assert_eq!(q.retry(Some("j"), "int-1").unwrap(), 1);

    // 停机中断（SIGTERM）时 ACP 在途事件回退 queued 并在重启后完成执行
    let trace = tmp.path().join("wh.trace");
    assert!(run_cmd(
        &home,
        &[
            "agent",
            "add",
            "hangacp",
            "--protocol",
            "acp",
            "--command",
            "python3",
            "--args",
            fixture("fake_acp.py").to_str().unwrap(),
            "--env",
            &format!("FAKE_ACP_TRACE={}", trace.display()),
        ],
        &[]
    )
    .status
    .success());
    assert!(run_cmd(&home, &["webhook", "init", "--job", "wh"], &[])
        .status
        .success());
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "wh",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "hangacp",
            "--prompt",
            "work",
            "--filter-action",
            "opened,synchronize",
        ],
        &[]
    )
    .status
    .success());
    let shown: Value =
        serde_json::from_slice(&run_cmd(&home, &["job", "show", "wh"], &[]).stdout).unwrap();
    assert_eq!(
        shown["webhook_filter"]["actions"],
        json!(["opened", "synchronize"])
    );

    let key = fs::read_to_string(home.join("secrets/webhook-wh.key"))
        .unwrap()
        .trim()
        .as_bytes()
        .to_vec();
    let start_wh = || {
        let mut child = Command::new(okron_bin())
            .env("OKRON_HOME", &home)
            .args(["webhook", "serve", "--port", "0", "--workers", "2"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let port: u16 = line.trim().rsplit(':').next().unwrap().parse().unwrap();
        thread::spawn(move || {
            let mut sink = String::new();
            let _ = reader.read_to_string(&mut sink);
        });
        (child, port)
    };

    let (mut srv1, port1) = start_wh();
    // 验证 ?query 剥离路由正常匹配
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .to_string();
    let body = br#"{"action":"opened","command":"hang"}"#;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).unwrap();
    mac.update(format!("{ts}.wh.ev-sig.").as_bytes());
    mac.update(body);
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let mut stream = TcpStream::connect(("127.0.0.1", port1)).unwrap();
    let req = format!(
        "POST /webhook/wh?from=test HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Okron-Id: ev-sig\r\nX-Okron-Timestamp: {ts}\r\nX-Okron-Signature: {sig}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    assert!(resp.starts_with("HTTP/1.1 202"), "resp: {resp}");

    wait_for(
        || {
            trace.exists()
                && fs::read_to_string(&trace)
                    .unwrap_or_default()
                    .contains("session/prompt")
        },
        Duration::from_secs(6),
    );
    unsafe {
        libc::kill(srv1.id() as i32, libc::SIGTERM);
    }
    assert!(wait_child_timeout(&mut srv1, Duration::from_secs(6)).success());
    let rows = q.recent(Some("wh"), 5).unwrap();
    assert_eq!(
        rows[0]["status"], "queued",
        "interrupted event must requeue: {rows:?}"
    );
    assert_eq!(
        rows[0]["attempts"], 0,
        "released event must roll back attempt count"
    );

    // 真实失败进入 dead 时应触发 webhook_failed 告警并出现在 metrics
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "badwh",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "hangacp",
            "--prompt",
            "work",
            "--webhook-max-retries",
            "0"
        ],
        &[]
    )
    .status
    .success());
    let (mut srv2, _port2) = start_wh();
    // 故意用缺 agent 名称模拟 invalid_job -> webhook_failed
    let p_bad: Map<String, Value> = serde_json::from_value(json!({"x": 1})).unwrap();
    assert!(q.enqueue("missing-wh", "m1", &p_bad, None).unwrap());
    wait_for(
        || {
            let log = fs::read_to_string(home.join("log.jsonl")).unwrap_or_default();
            log.contains("\"code\":\"webhook_failed\"")
        },
        Duration::from_secs(5),
    );
    unsafe {
        libc::kill(srv2.id() as i32, libc::SIGTERM);
    }
    let _ = wait_child_timeout(&mut srv2, Duration::from_secs(6));
    let metrics = String::from_utf8_lossy(&run_cmd(&home, &["metrics"], &[]).stdout).to_string();
    assert!(
        metrics.contains("okron_webhook_failures_total 1"),
        "metrics:\n{metrics}"
    );
}

#[test]
fn timestamps_interval_jitter_and_budget_circuit_reset() {
    let sample = iso(Some(now_epoch_f64()));
    assert!(
        parse_iso_local(&sample).is_ok(),
        "cannot parse own iso(): {sample}"
    );
    assert!(parse_iso_local("2026-12-01").is_ok());

    let now = parse_iso_local("2026-12-01T12:00:00").unwrap();
    let last_58s_ago = now.timestamp() as f64 - 58.0;
    let job: Map<String, Value> = serde_json::from_value(json!({
        "name": "j",
        "schedule": {"kind": "interval", "seconds": 60},
        "last_run_at": last_58s_ago
    }))
    .unwrap();
    assert!(job_is_due(&job, &now).unwrap());

    let st: Map<String, Value> = serde_json::from_value(json!({
        "consecutive_errors": 2,
        "last_error": "boom"
    }))
    .unwrap();
    let verdict: Map<String, Value> = serde_json::from_value(json!({
        "decision": "run",
        "source": "budget",
        "reason": "skip budget exhausted"
    }))
    .unwrap();
    let updated = apply_gate_state(st, &verdict);
    assert_eq!(updated["consecutive_errors"], 0);
    assert!(!updated.contains_key("last_error"));
}
