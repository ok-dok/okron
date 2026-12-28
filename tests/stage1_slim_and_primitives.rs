use hmac::{Hmac, Mac};
use okron::{core, gate, http_mcp, jobs, mcp, process};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn home_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn run_cmd(home: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(okron_bin());
    cmd.env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("run okron")
}

fn wait_for<F: FnMut() -> bool>(mut pred: F, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("condition not reached within {timeout:?}");
}

type HttpReq = (String, String, Vec<(String, String)>, Vec<u8>);

fn read_http_request(stream: &mut TcpStream) -> Option<HttpReq> {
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
    let mut cl = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                cl = val.parse().unwrap_or(0);
            }
            headers.push((key, val));
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < cl {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(cl);
    Some((method, path, headers, body))
}

fn hdr<'a>(headers: &'a [(String, String)], name: &str) -> &'a str {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

fn send_http(stream: &mut TcpStream, code: u16, ctype: &str, extra: &[(&str, &str)], body: &str) {
    let mut resp = format!(
        "HTTP/1.1 {code} OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    resp.push_str(body);
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[test]
fn stage1_1b_removed_flags_github_pr_files_template_and_unified_retries() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"], &[]).status.success());
    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"], &[])
            .status
            .success()
    );

    // Removed 1B flags MUST be rejected by clap.
    for removed_flag in [
        &["--webhook-fetch-files"][..],
        &["--webhook-api-token-env", "GITHUB_TOKEN"][..],
        &["--webhook-api-base", "https://api.github.com"][..],
        &["--webhook-max-retries", "2"][..],
        &["--webhook-retry-backoff", "10"][..],
        &["--webhook-retry-jitter", "5"][..],
    ] {
        let mut args = vec![
            "job",
            "add",
            "bad",
            "--schedule",
            "webhook",
            "--agent",
            "echo",
            "--prompt",
            "hi",
        ];
        args.extend_from_slice(removed_flag);
        let out = run_cmd(&home, &args, &[]);
        assert!(
            !out.status.success(),
            "expected removed flag {:?} to fail",
            removed_flag
        );
    }

    // Legacy job JSON containing webhook_fetch_files is explicitly rejected.
    fs::write(
        home.join("jobs/legacy-files.json"),
        serde_json::to_string(&json!({
            "name": "legacy-files",
            "schedule": {"kind": "webhook", "raw": "webhook"},
            "agent": "echo",
            "prompt": "hi",
            "webhook_fetch_files": true,
        }))
        .unwrap(),
    )
    .unwrap();
    let bad_show = run_cmd(&home, &["job", "show", "legacy-files"], &[]);
    assert!(!bad_show.status.success());
    assert!(
        String::from_utf8_lossy(&bad_show.stderr).contains("github-pr-files"),
        "expected migration hint: {}",
        String::from_utf8_lossy(&bad_show.stderr)
    );
    fs::remove_file(home.join("jobs/legacy-files.json")).unwrap();

    // `okron gate init github-pr-files` end-to-end against local mock GitHub API (2 pages).
    let init_gate = run_cmd(
        &home,
        &["gate", "init", "github-pr-files", "--name", "pr-files"],
        &[],
    );
    assert!(
        init_gate.status.success(),
        "gate init failed: {}",
        String::from_utf8_lossy(&init_gate.stderr)
    );

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let api_thread = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut s, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = s.set_nonblocking(false);
            let Some((_m, path, headers, _b)) = read_http_request(&mut s) else {
                continue;
            };
            if hdr(&headers, "authorization") != "Bearer tok-123" {
                send_http(&mut s, 401, "application/json", &[], r#"{"error":"auth"}"#);
                continue;
            }
            if path.contains("/pulls/7/files?per_page=100&page=1") {
                let mut arr = Vec::new();
                for i in 0..100 {
                    arr.push(json!({"filename": format!("docs/p{i}.md")}));
                }
                send_http(
                    &mut s,
                    200,
                    "application/json",
                    &[],
                    &json!(arr).to_string(),
                );
            } else if path.contains("/pulls/7/files?per_page=100&page=2") {
                send_http(
                    &mut s,
                    200,
                    "application/json",
                    &[],
                    &json!([{"filename": "src/main.rs", "previous_filename": "src/old.rs"}])
                        .to_string(),
                );
            } else {
                send_http(&mut s, 404, "application/json", &[], "{}");
            }
        }
    });

    let event_file = tmp.path().join("events.json");
    fs::write(
        &event_file,
        serde_json::to_string(&json!([{
            "payload": {
                "repository": {"full_name": "acme/demo"},
                "pull_request": {"number": 7}
            }
        }]))
        .unwrap(),
    )
    .unwrap();
    let api_base = format!("http://127.0.0.1:{port}");
    let run_match = run_cmd(
        &home,
        &["run", "pr-files", "-p", "json"],
        &[
            ("OKRON_EVENT_FILE", event_file.to_str().unwrap()),
            ("GITHUB_API_BASE", &api_base),
            ("GITHUB_TOKEN", "tok-123"),
            ("FILTER_PATHS", "src/*.rs"),
            ("EXCLUDE_PATHS", "src/old.rs"),
        ],
    );
    assert!(run_match.status.success());
    let v_match: Value = serde_json::from_slice(&run_match.stdout).unwrap();
    assert_eq!(v_match["decision"], "run", "got {v_match}");
    assert_eq!(v_match["context"]["matched_files"], json!(["src/main.rs"]));

    let run_skip = run_cmd(
        &home,
        &["run", "pr-files", "-p", "json"],
        &[
            ("OKRON_EVENT_FILE", event_file.to_str().unwrap()),
            ("GITHUB_API_BASE", &api_base),
            ("GITHUB_TOKEN", "tok-123"),
            ("FILTER_PATHS", "infra/*.tf"),
        ],
    );
    assert!(run_skip.status.success());
    let v_skip: Value = serde_json::from_slice(&run_skip.stdout).unwrap();
    assert_eq!(v_skip["decision"], "skip", "got {v_skip}");

    let run_no_tok = run_cmd(
        &home,
        &["run", "pr-files", "-p", "json"],
        &[
            ("OKRON_EVENT_FILE", event_file.to_str().unwrap()),
            ("GITHUB_API_BASE", &api_base),
            ("GITHUB_TOKEN_ENV", "MISSING_GH_TOKEN"),
        ],
    );
    assert!(run_no_tok.status.success());
    let v_err: Value = serde_json::from_slice(&run_no_tok.stdout).unwrap();
    assert_eq!(v_err["source"], "error", "got {v_err}");

    stop.store(true, Ordering::SeqCst);
    let _ = api_thread.join();

    // Unified retries: webhook job defaults to max_retries=2 and does NOT multiply retries inside run_job_locked.
    let add_wh = run_cmd(
        &home,
        &[
            "job",
            "add",
            "whdef",
            "--schedule",
            "webhook",
            "--agent",
            "echo",
            "--prompt",
            "work",
        ],
        &[],
    );
    assert!(add_wh.status.success());
    let shown: Value =
        serde_json::from_slice(&run_cmd(&home, &["job", "show", "whdef"], &[]).stdout).unwrap();
    assert_eq!(shown["max_retries"], 2);
    assert_eq!(shown["retry_backoff_s"], 30);
    assert_eq!(shown["retry_jitter_s"], 0);

    {
        let _guard = home_test_lock();
        core::set_home_override(Some(home.clone()));
        let job_map = jobs::load("whdef").unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = calls.clone();
        let runner = |_ag: &Map<String, Value>,
                      _p: &str,
                      _v: &std::collections::HashMap<String, String>,
                      _t: Option<f64>|
         -> Map<String, Value> {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            json!({"status": "error", "exit": 1, "ms": 1, "stdout": "", "stderr": "boom"})
                .as_object()
                .cloned()
                .unwrap()
        };
        let events = vec![json!({"id": "e1", "payload": {"k": 1}})];
        let rec = jobs::run_job_locked(&job_map, false, None, Some(&events), Some(&runner))
            .unwrap()
            .unwrap();
        assert_eq!(rec["attempts"], 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Legacy disk keys still honored by effective_retry_params.
        let legacy: Map<String, Value> = serde_json::from_value(json!({
            "schedule": {"kind": "webhook"},
            "webhook_max_retries": 4,
            "webhook_retry_backoff_s": 12,
            "webhook_retry_jitter_s": 3,
        }))
        .unwrap();
        assert_eq!(jobs::effective_retry_params(&legacy), (4, 12.0, 3.0));
        core::set_home_override(None);
    }
}

#[test]
fn stage1_2b_single_namespace_and_strict_gate_inputs() {
    let tmp = TempDir::new().unwrap();
    let fake_user = tmp.path().join("user");
    fs::create_dir_all(fake_user.join(".okcron")).unwrap();
    fs::create_dir_all(fake_user.join(".okdokit")).unwrap();
    let alt_home = tmp.path().join("alt");
    fs::create_dir_all(&alt_home).unwrap();

    // OKCRON_HOME and OKDO_HOME must be ignored; ~/.okcron and ~/.okdokit must be ignored.
    let doc = Command::new(okron_bin())
        .env("HOME", &fake_user)
        .env_remove("OKRON_HOME")
        .env("OKCRON_HOME", &alt_home)
        .env("OKDO_HOME", &alt_home)
        .arg("doctor")
        .output()
        .unwrap();
    assert!(doc.status.success());
    let doc_text = String::from_utf8_lossy(&doc.stdout);
    let expected = fake_user.join(".okron");
    assert!(
        doc_text.contains(&expected.to_string_lossy().to_string()),
        "doctor should use ~/.okron: {doc_text}"
    );
    assert!(!doc_text.contains(&alt_home.to_string_lossy().to_string()));

    let home = tmp.path().join("home");
    let gates = home.join("gates");
    fs::create_dir_all(&gates).unwrap();
    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"], &[])
            .status
            .success()
    );

    // Gate checks that only OKRON_JOB / OKRON_RUN_ID are injected (no OKCRON_*/OKDO_*).
    let env_probe = gates.join("envprobe.sh");
    fs::write(
        &env_probe,
        "#!/bin/sh\n\
         echo \"{\\\"decision\\\":\\\"run\\\",\\\"context\\\":{\\\"okron_job\\\":\\\"$OKRON_JOB\\\",\\\"okron_run\\\":\\\"$OKRON_RUN_ID\\\",\\\"okcron_job\\\":\\\"$OKCRON_JOB\\\",\\\"okdo_job\\\":\\\"$OKDO_JOB\\\",\\\"okcron_run\\\":\\\"$OKCRON_RUN_ID\\\",\\\"okdo_run\\\":\\\"$OKDO_RUN_ID\\\"}}\"\n",
    )
    .unwrap();
    fs::set_permissions(&env_probe, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "envjob",
            "--schedule",
            "every 10m",
            "--gate",
            "envprobe",
            "--agent",
            "echo",
            "--prompt",
            "check env",
        ],
        &[],
    )
    .status
    .success());
    let jr = run_cmd(&home, &["job", "run", "envjob"], &[]);
    assert!(jr.status.success());
    let stdout = String::from_utf8_lossy(&jr.stdout);
    assert!(stdout.contains("okron_job: envjob"), "stdout:\n{stdout}");
    assert!(stdout.contains("okcron_job: \n"), "stdout:\n{stdout}");
    assert!(stdout.contains("okdo_job: \n"), "stdout:\n{stdout}");
    assert!(stdout.contains("okcron_run: \n"), "stdout:\n{stdout}");
    assert!(stdout.contains("okdo_run: \n"), "stdout:\n{stdout}");

    // v0 implicit inputs (empty stdout, exit 10 empty stdout, wakeAgent) MUST fail as gate errors.
    for (name, script, expected_code) in [
        ("empty", "#!/bin/sh\nexit 0\n", "parse_error"),
        ("exit10", "#!/bin/sh\nexit 10\n", "crashed"),
        (
            "wake",
            "#!/bin/sh\necho '{\"wakeAgent\":false}'\n",
            "parse_error",
        ),
    ] {
        let p = gates.join(format!("{name}.sh"));
        fs::write(&p, script).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        let out = run_cmd(
            &home,
            &["run", name, "-p", "json"],
            &[("OKRON_ON_ERROR", "closed")],
        );
        assert!(out.status.success());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["source"], "error", "{name}: {v}");
        assert_eq!(v["code"], expected_code, "{name}: {v}");
        assert_eq!(v["errors"], 1, "{name}: {v}");
    }
}

#[test]
fn stage1_process_group_runner_no_deadlock_tail_reap_and_webhook_cli_interrupt() {
    // 1. Large stdin fed to process ignoring stdin must time out promptly without deadlocking.
    let mut cmd_stdin = Command::new("/bin/sh");
    cmd_stdin.args(["-c", "sleep 5"]);
    let started = Instant::now();
    let out = process::run_command(
        cmd_stdin,
        Some(vec![b'x'; 2 * 1024 * 1024]),
        Duration::from_millis(300),
        4096,
        true,
        None,
    )
    .unwrap();
    assert!(out.timed_out);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "stdin write deadlocked timeout: {:?}",
        started.elapsed()
    );

    // 2. 8 MiB stdout keeps bounded tail with intact last-line GATE/1 JSON verdict.
    let mut cmd_big = Command::new("/usr/bin/python3");
    cmd_big.args([
        "-c",
        "import sys; sys.stdout.write('a' * (8 * 1024 * 1024) + '\\n{\"v\":1,\"decision\":\"skip\",\"reason\":\"ok\"}\\n')",
    ]);
    let big_out = process::run_command(
        cmd_big,
        None,
        Duration::from_secs(10),
        process::DEFAULT_MAX_CAPTURE_BYTES,
        true,
        None,
    )
    .unwrap();
    assert!(big_out.ok);
    assert!(big_out.stdout_truncated);
    let parsed = gate::parse_verdict(&big_out.stdout).expect("tail verdict preserved");
    assert_eq!(parsed["decision"], "skip");

    // 3. Wrapper exits immediately after spawning a grandchild that holds stdout open.
    let tmp = TempDir::new().unwrap();
    let pid_file = tmp.path().join("grandchild.pid");
    let mut cmd_wrap = Command::new("/bin/sh");
    cmd_wrap.args([
        "-c",
        &format!("sleep 30 & echo $! > '{}'; exit 0", pid_file.display()),
    ]);
    let started_wrap = Instant::now();
    let wrap_out =
        process::run_command(cmd_wrap, None, Duration::from_secs(5), 4096, true, None).unwrap();
    assert!(
        started_wrap.elapsed() < Duration::from_secs(3),
        "inherited fd grandchild hung run_command: {:?}",
        started_wrap.elapsed()
    );
    assert!(!wrap_out.cleanup_unconfirmed);
    let gc_pid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    thread::sleep(Duration::from_millis(50));
    assert_ne!(unsafe { libc::kill(gc_pid, 0) }, 0, "grandchild leaked");

    // 4. SIGTERM on webhook serve interrupts an in-flight slow CLI webhook job and releases event to queued.
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"], &[]).status.success());
    let started_marker = tmp.path().join("cli.started");
    let slow_script = tmp.path().join("slow.sh");
    fs::write(
        &slow_script,
        format!(
            "#!/bin/sh\necho started > '{}'\nsleep 30\n",
            started_marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&slow_script, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(run_cmd(
        &home,
        &[
            "agent",
            "add",
            "slowcli",
            "--command",
            slow_script.to_str().unwrap(),
            "--prompt-mode",
            "stdin",
        ],
        &[],
    )
    .status
    .success());
    assert!(run_cmd(&home, &["webhook", "init", "--job", "cliwh"], &[])
        .status
        .success());
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "cliwh",
            "--schedule",
            "webhook",
            "--agent",
            "slowcli",
            "--prompt",
            "work",
        ],
        &[],
    )
    .status
    .success());

    let mut srv = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .args(["webhook", "serve", "--port", "0", "--workers", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(srv.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let wh_port: u16 = line.trim().rsplit(':').next().unwrap().parse().unwrap();
    thread::spawn(move || {
        let mut sink = String::new();
        let _ = stdout.read_to_string(&mut sink);
    });

    let key_raw = fs::read_to_string(home.join("secrets/webhook-cliwh.key")).unwrap();
    let key = key_raw.trim().as_bytes();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .to_string();
    let body = b"{\"hello\":\"world\"}";
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(format!("{ts}.cliwh.evt1.").as_bytes());
    mac.update(body);
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let mut sock = TcpStream::connect(("127.0.0.1", wh_port)).unwrap();
    let req = format!(
        "POST /webhook/cliwh HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Okron-Id: evt1\r\nX-Okron-Timestamp: {ts}\r\nX-Okron-Signature: {sig}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    sock.write_all(req.as_bytes()).unwrap();
    sock.write_all(body).unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).unwrap();
    assert!(resp.contains("202"), "unexpected resp: {resp}");

    wait_for(|| started_marker.exists(), Duration::from_secs(5));
    let stop_start = Instant::now();
    unsafe {
        libc::kill(srv.id() as i32, libc::SIGTERM);
    }
    let st = srv.wait().unwrap();
    assert!(st.success());
    assert!(
        stop_start.elapsed() < Duration::from_secs(5),
        "webhook serve did not interrupt CLI job promptly: {:?}",
        stop_start.elapsed()
    );
    let events_out = run_cmd(&home, &["webhook", "events", "--job", "cliwh"], &[]);
    let rows: Value = serde_json::from_slice(&events_out.stdout).unwrap();
    assert_eq!(rows[0]["status"], "queued", "events: {rows}");

    // 5. StdioMcpClient::shutdown reaps background grandchild even when outer wrapper exited early.
    let mcp_gc_pid_file = tmp.path().join("mcp-gc.pid");
    let mcp_wrap = tmp.path().join("mcp-wrap.py");
    fs::write(
        &mcp_wrap,
        format!(
            "#!/usr/bin/env python3\n\
             import json, subprocess, sys\n\
             line = sys.stdin.readline()\n\
             req = json.loads(line)\n\
             gc = subprocess.Popen(['/bin/sleep', '30'])\n\
             open({:?}, 'w').write(str(gc.pid))\n\
             sys.stdout.write(json.dumps({{'jsonrpc':'2.0','id':req['id'],'result':{{'protocolVersion':'2025-03-26','capabilities':{{}},'serverInfo':{{'name':'wrap','version':'1'}}}}}}) + '\\n')\n\
             sys.stdout.flush()\n\
             sys.exit(0)\n",
            mcp_gc_pid_file.to_string_lossy().to_string()
        ),
    )
    .unwrap();
    fs::set_permissions(&mcp_wrap, fs::Permissions::from_mode(0o755)).unwrap();
    let wrap_spec: Map<String, Value> = serde_json::from_value(json!({
        "name": "wrapmcp",
        "transport": "stdio",
        "command": mcp_wrap.to_str().unwrap(),
        "args": [],
    }))
    .unwrap();
    let mcp_sess = okron::hub::McpSession::connect(&wrap_spec, Duration::from_secs(5)).unwrap();
    wait_for(|| mcp_gc_pid_file.exists(), Duration::from_secs(3));
    let mcp_gc_pid: i32 = fs::read_to_string(&mcp_gc_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Wait briefly so outer wrapper exits before drop(mcp_sess).
    thread::sleep(Duration::from_millis(80));
    drop(mcp_sess);
    thread::sleep(Duration::from_millis(60));
    assert_ne!(
        unsafe { libc::kill(mcp_gc_pid, 0) },
        0,
        "StdioMcpClient::shutdown leaked grandchild after wrapper exited"
    );
}

#[test]
fn stage1_streamable_http_transport_sse_redirect_401_404_delete_sampling_and_redact() {
    // 1. Multi-line SSE parser & URL query redaction unit checks.
    let sse =
        "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":7,\ndata: \"result\":{\"ok\":true}}\n\n";
    let parsed = http_mcp::parse_sse_response_for_id(sse, 7).expect("multiline sse parsed");
    assert_eq!(parsed["result"]["ok"], true);
    let redacted = http_mcp::sanitize_error_text(
        "GET https://example.com/mcp?api_key=supersecret#frag failed",
        None,
    );
    assert!(
        !redacted.contains("supersecret"),
        "leaked secret: {redacted}"
    );
    assert!(redacted.contains("https://example.com/mcp"));

    // 2. End-to-end mock HTTP MCP + OAuth token endpoint testing 401 refresh, 404 session rebuild, DELETE, 302 reject & sampling cap.
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let delete_seen = Arc::new(AtomicBool::new(false));
    let delete_seen_bg = delete_seen.clone();
    let refresh_hits = Arc::new(AtomicUsize::new(0));
    let refresh_hits_bg = refresh_hits.clone();
    let init_hits = Arc::new(AtomicUsize::new(0));
    let init_hits_bg = init_hits.clone();
    let saw_sampling_limit_err = Arc::new(AtomicBool::new(false));
    let saw_sampling_limit_err_bg = saw_sampling_limit_err.clone();
    let first_call_401_done = Arc::new(AtomicBool::new(false));
    let first_call_401_done_bg = first_call_401_done.clone();
    let first_call_404_done = Arc::new(AtomicBool::new(false));

    let srv_thread = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut s, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = s.set_nonblocking(false);
            let Some((method, path, headers, body)) = read_http_request(&mut s) else {
                continue;
            };
            if path == "/token" {
                refresh_hits_bg.fetch_add(1, Ordering::SeqCst);
                send_http(
                    &mut s,
                    200,
                    "application/json",
                    &[],
                    &json!({"access_token": "fresh-tok", "refresh_token": "rt-2", "expires_in": 3600})
                        .to_string(),
                );
                continue;
            }
            if path == "/redir" {
                send_http(
                    &mut s,
                    302,
                    "text/plain",
                    &[("Location", &format!("http://127.0.0.1:{port}/mcp"))],
                    "redirect",
                );
                continue;
            }
            if method == "DELETE" && path == "/mcp" {
                if hdr(&headers, "mcp-session-id") == "sid-2" {
                    delete_seen_bg.store(true, Ordering::SeqCst);
                }
                send_http(&mut s, 200, "text/plain", &[], "");
                continue;
            }
            let auth = hdr(&headers, "authorization");
            let msg: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            if msg
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64)
                == Some(-32000)
            {
                saw_sampling_limit_err_bg.store(true, Ordering::SeqCst);
                send_http(&mut s, 200, "application/json", &[], "{}");
                continue;
            }
            if msg.get("result").is_some() || msg.get("error").is_some() {
                send_http(&mut s, 200, "application/json", &[], "{}");
                continue;
            }
            let rpc_method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            let id = msg.get("id").cloned().unwrap_or(json!(0));
            if path == "/mcp-sample" && rpc_method == "tools/call" {
                let mut sse_body = String::new();
                for i in 1..=9 {
                    sse_body.push_str(&format!(
                        "data: {{\"jsonrpc\":\"2.0\",\"id\":\"srv-{i}\",\"method\":\"sampling/createMessage\",\"params\":{{}}}}\n\n"
                    ));
                }
                sse_body.push_str(&format!(
                    "data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\ndata: \"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"done\"}}]}}}}\n\n"
                ));
                send_http(&mut s, 200, "text/event-stream", &[], &sse_body);
                continue;
            }
            if rpc_method == "initialize" {
                let n = init_hits_bg.fetch_add(1, Ordering::SeqCst) + 1;
                let sid = if n == 1 { "sid-1" } else { "sid-2" };
                send_http(
                    &mut s,
                    200,
                    "application/json",
                    &[("Mcp-Session-Id", sid)],
                    &json!({"jsonrpc":"2.0","id":id,"result":{"capabilities":{}}}).to_string(),
                );
                continue;
            }
            if rpc_method == "notifications/initialized" {
                send_http(&mut s, 202, "text/plain", &[], "");
                continue;
            }
            if rpc_method == "tools/list" {
                if path == "/mcp"
                    && auth != "Bearer fresh-tok"
                    && !first_call_401_done_bg.swap(true, Ordering::SeqCst)
                {
                    send_http(
                        &mut s,
                        401,
                        "application/json",
                        &[],
                        r#"{"error":"expired"}"#,
                    );
                    continue;
                }
                if path == "/mcp"
                    && hdr(&headers, "mcp-session-id") == "sid-1"
                    && !first_call_404_done.swap(true, Ordering::SeqCst)
                {
                    send_http(&mut s, 404, "application/json", &[], r#"{"error":"gone"}"#);
                    continue;
                }
                send_http(
                    &mut s,
                    200,
                    "application/json",
                    &[],
                    &json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"get_ok","inputSchema":{"type":"object"}}]}}).to_string(),
                );
                continue;
            }
            send_http(
                &mut s,
                200,
                "application/json",
                &[],
                &json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"ok"}]}})
                    .to_string(),
            );
        }
    });

    {
        let _guard = home_test_lock();
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        core::set_home_override(Some(home.clone()));
        core::ensure_dirs().unwrap();
        core::write_json(
            &home.join("secrets/oauthsrv.oauth.json"),
            &json!({
                "access_token": "stale-tok",
                "refresh_token": "rt-1",
                "expires_at": chrono::Utc::now().timestamp() + 3600,
                "token_url": format!("http://127.0.0.1:{port}/token"),
                "client_id": "cid",
            }),
        )
        .unwrap();
        let oauth_spec: Map<String, Value> = serde_json::from_value(json!({
            "name": "oauthsrv",
            "transport": "http",
            "url": format!("http://127.0.0.1:{port}/mcp"),
            "oauth": {
                "token_url": format!("http://127.0.0.1:{port}/token"),
                "client_id": "cid",
            },
        }))
        .unwrap();
        let sess = okron::hub::McpSession::connect(&oauth_spec, Duration::from_secs(5)).unwrap();
        let tools = sess.list_tools(Duration::from_secs(5)).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "get_ok");
        drop(sess);
        assert!(
            refresh_hits.load(Ordering::SeqCst) >= 1,
            "expected 401 refresh"
        );
        assert!(
            init_hits.load(Ordering::SeqCst) >= 2,
            "expected 404 re-initialize"
        );
        assert!(
            delete_seen.load(Ordering::SeqCst),
            "expected HTTP DELETE on drop"
        );

        // 302 redirect rejected cleanly.
        let redir_spec: Map<String, Value> = serde_json::from_value(json!({
            "name": "redir",
            "transport": "http",
            "url": format!("http://127.0.0.1:{port}/redir"),
        }))
        .unwrap();
        assert!(okron::hub::McpSession::connect(&redir_spec, Duration::from_secs(3)).is_err());

        // Sampling >8 cap triggers -32000 error reply and still returns final multi-line SSE result.
        let sample_spec: Map<String, Value> = serde_json::from_value(json!({
            "name": "sampler",
            "transport": "http",
            "url": format!("http://127.0.0.1:{port}/mcp-sample"),
        }))
        .unwrap();
        let s2 = okron::hub::McpSession::connect(&sample_spec, Duration::from_secs(5)).unwrap();
        let res = s2
            .call_tool("do", &Map::new(), Duration::from_secs(5))
            .unwrap();
        assert_eq!(res["content"][0]["text"], "done");
        assert!(saw_sampling_limit_err.load(Ordering::SeqCst));

        // Recursive sampling blocked under OKRON_IN_SAMPLING_HOOK=1 via actual SSE sampling exchange.
        let saw_recursive_err = Arc::new(AtomicBool::new(false));
        let _ = saw_recursive_err;
        std::env::set_var("OKRON_IN_SAMPLING_HOOK", "1");
        let rec_out = http_mcp::read_sse_exchange(
            reqwest::blocking::Client::new()
                .post(format!("http://127.0.0.1:{port}/mcp-sample"))
                .json(
                    &json!({"jsonrpc":"2.0","id":99,"method":"tools/call","params":{"name":"do"}}),
                )
                .send()
                .unwrap(),
            Some(&json!(99)),
            http_mcp::MAX_HTTP_MCP_BYTES,
            &mut |reply: &Value| {
                if let Some(msg) = reply
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                {
                    if msg.contains("recursive") {
                        saw_recursive_err.store(true, Ordering::SeqCst);
                    }
                }
                Ok(())
            },
        );
        std::env::remove_var("OKRON_IN_SAMPLING_HOOK");
        assert!(
            rec_out.is_ok(),
            "unexpected recursive SSE failure: {rec_out:?}"
        );
        assert!(
            saw_recursive_err.load(Ordering::SeqCst),
            "expected recursive sampling hook error"
        );

        // Broker 401 OAuth forced refresh + retry transparently.
        core::write_json(&home.join("mcp/oauthsrv.json"), &oauth_spec).unwrap();
        core::write_json(
            &home.join("secrets/oauthsrv.oauth.json"),
            &json!({
                "access_token": "stale-broker-tok",
                "refresh_token": "rt-broker",
                "expires_at": chrono::Utc::now().timestamp() + 3600,
                "token_url": format!("http://127.0.0.1:{port}/token"),
                "client_id": "cid",
            }),
        )
        .unwrap();
        first_call_401_done.store(false, Ordering::SeqCst);
        let refresh_before_broker = refresh_hits.load(Ordering::SeqCst);
        let sock_path = home.join("run/broker-stage1.sock");
        let mut broker = Command::new(okron_bin())
            .env("OKRON_HOME", &home)
            .args(["broker", "serve", "--socket", sock_path.to_str().unwrap()])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        wait_for(|| sock_path.exists(), Duration::from_secs(5));
        let broker_resp = okron::broker::http_mcp_request(
            &sock_path,
            "oauthsrv",
            "POST",
            &[("Content-Type".to_string(), "application/json".to_string())],
            &json!({"jsonrpc":"2.0","id":42,"method":"tools/list","params":{}}).to_string(),
            Duration::from_secs(5),
            &okron::broker::BrokerRole::ReadOnly,
        )
        .unwrap();
        unsafe {
            libc::kill(broker.id() as i32, libc::SIGTERM);
        }
        let _ = broker.wait();
        assert_eq!(broker_resp.status, 200, "broker body: {}", broker_resp.body);
        assert!(
            refresh_hits.load(Ordering::SeqCst) > refresh_before_broker,
            "expected broker to refresh OAuth token on 401"
        );

        let _ = mcp::server_path("oauthsrv");
        core::set_home_override(None);
    }

    stop.store(true, Ordering::SeqCst);
    let _ = srv_thread.join();
}

#[test]
fn stage1_metrics_readonly_and_monotonic_across_log_rotations() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"], &[]).status.success());

    // Create a read-only (0400) non-WAL webhook.sqlite3.
    let db_path = home.join("webhook.sqlite3");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE events (seq INTEGER PRIMARY KEY, job TEXT, id TEXT, status TEXT);
         INSERT INTO events VALUES (1, 'j', 'e1', 'queued');
         INSERT INTO events VALUES (2, 'j', 'e2', 'dead');",
    )
    .unwrap();
    drop(conn);
    fs::set_permissions(&db_path, fs::Permissions::from_mode(0o400)).unwrap();

    let m_ro = run_cmd(&home, &["metrics"], &[]);
    assert!(
        m_ro.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&m_ro.stderr)
    );
    let m_text = String::from_utf8_lossy(&m_ro.stdout);
    assert!(m_text.contains("okron_webhook_events{status=\"queued\"} 1"));
    assert!(m_text.contains("okron_webhook_dead_events 1"));
    assert!(m_text.contains("okron_webhook_service_up 0"));
    assert!(!m_text.contains("okron_webhook_service_running"));
    assert!(!m_text.contains("okron_webhook_files_fetched_total"));
    assert!(!home.join("webhook.sqlite3-wal").exists());

    // Rotate log.jsonl multiple times with OKRON_LOG_BACKUPS=2 and confirm monotonic counter persistence.
    {
        let _guard = home_test_lock();
        core::set_home_override(Some(home.clone()));
        std::env::set_var("OKRON_LOG_MAX_BYTES", "120");
        std::env::set_var("OKRON_LOG_BACKUPS", "2");
        for i in 0..8 {
            core::append_log(json!({
                "kind": "webhook",
                "action": "rate_limited",
                "job": format!("job-{i}"),
                "pad": "x".repeat(80),
            }));
        }
        std::env::remove_var("OKRON_LOG_MAX_BYTES");
        std::env::remove_var("OKRON_LOG_BACKUPS");
        assert!(home.join("log.jsonl.1").exists());
        assert!(home.join("log.jsonl.2").exists());
        assert!(home.join("internal/metrics_retired.json").exists());
        let text = okron::metrics::render_prometheus();
        assert!(
            text.contains("okron_webhook_rate_limited_total 8"),
            "counter regressed across log rotation:\n{text}"
        );
        core::set_home_override(None);
    }
}
