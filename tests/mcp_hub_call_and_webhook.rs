use hmac::{Hmac, Mac};
use okron::webhook_queue::WebhookQueue;
use serde_json::{json, Value};
use sha2::Sha256;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

type HmacSha256 = Hmac<Sha256>;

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

/// Start a minimal Streamable HTTP MCP server supporting SSE (`text/event-stream`) + `Mcp-Session-Id`.
fn spawn_streamable_http_mcp() -> (u16, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = stop.clone();

    let handle = thread::spawn(move || {
        while !stop_clone.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 8192];
                    let Ok(n) = stream.read(&mut buf) else {
                        continue;
                    };
                    if n == 0 {
                        continue;
                    }
                    let req_text = String::from_utf8_lossy(&buf[..n]);
                    if req_text.starts_with("DELETE ") {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        continue;
                    }
                    let Some(idx) = req_text.find("\r\n\r\n") else {
                        continue;
                    };
                    let body_str = &req_text[idx + 4..];
                    let Ok(msg) = serde_json::from_str::<Value>(body_str) else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        continue;
                    };
                    let Some(id) = msg.get("id").cloned() else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        continue;
                    };
                    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                    let reply = match method {
                        "initialize" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": {"tools": {}},
                                "serverInfo": {"name": "http-mcp", "version": "1.0"}
                            }
                        }),
                        "tools/list" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "get_ping",
                                    "description": "HTTP SSE tool",
                                    "inputSchema": {"type": "object", "properties": {"msg": {"type": "string"}}},
                                    "annotations": {"readOnlyHint": true}
                                }]
                            }
                        }),
                        "tools/call" => {
                            let m = msg
                                .get("params")
                                .and_then(|p| p.get("arguments"))
                                .and_then(|a| a.get("msg"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{"type": "text", "text": format!("http-sse:{m}")}],
                                    "isError": false
                                }
                            })
                        }
                        _ => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
                    };
                    // Exercise Streamable HTTP SSE framing!
                    let sse_body = format!("event: message\ndata: {}\n\n", reply);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse_body.len(),
                        sse_body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(_) => thread::sleep(Duration::from_millis(15)),
            }
        }
    });
    (port, stop, handle)
}

#[test]
fn mcp_hub_stdio_and_streamable_http_call_policy_and_secrets() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let fake_mcp = fixture("fake_mcp.py");

    let (http_port, http_stop, http_handle) = spawn_streamable_http_mcp();

    // Register read-only stdio, read-write stdio, broken stdio, and Streamable HTTP server
    assert!(run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "ro",
            "--command",
            "python3",
            "--args",
            fake_mcp.to_str().unwrap(),
            "--env",
            "FAKE_NAME=ro"
        ],
        &[]
    )
    .status
    .success());
    assert!(run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "rw",
            "--command",
            "python3",
            "--args",
            fake_mcp.to_str().unwrap(),
            "--env",
            "FAKE_NAME=rw",
            "--read-write"
        ],
        &[]
    )
    .status
    .success());
    assert!(run_cmd(
        &home,
        &["mcp", "add", "broken", "--command", "/nonexistent-mcp-bin"],
        &[]
    )
    .status
    .success());
    assert!(run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "remote",
            "--url",
            &format!("http://127.0.0.1:{http_port}/mcp")
        ],
        &[]
    )
    .status
    .success());

    // Inject secret file for `ro`
    fs::write(
        home.join("secrets/ro.json"),
        r#"{"SECRET_TOKEN":"TOP-SECRET-777"}"#,
    )
    .unwrap();
    fs::set_permissions(
        home.join("secrets/ro.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();

    // 1. Test `okron call` contracts (stdio + HTTP SSE + write refusal + dual grant + truncation + timeout)
    let c_http = run_cmd(
        &home,
        &["call", "remote", "get_ping", "--args", r#"{"msg":"hello"}"#],
        &[],
    );
    assert!(c_http.status.success());
    let v_http: Value = serde_json::from_slice(&c_http.stdout).unwrap();
    assert_eq!(v_http["result"]["content"][0]["text"], "http-sse:hello");

    let c_secret = run_cmd(&home, &["call", "ro", "env_token"], &[]);
    assert!(c_secret.status.success());
    let v_sec: Value = serde_json::from_slice(&c_secret.stdout).unwrap();
    assert_eq!(v_sec["result"]["content"][0]["text"], "TOP-SECRET-777");

    // Write tool refused by default (exit 2)
    let c_refused = run_cmd(
        &home,
        &["call", "rw", "write_item", "--args", r#"{"text":"hi"}"#],
        &[],
    );
    assert_eq!(c_refused.status.code(), Some(2));

    // Inside a job without allow_write=true, even `--allow-write` is refused (`task_not_allowed`, exit 2)
    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"], &[])
            .status
            .success()
    );
    assert!(run_cmd(
        &home,
        &[
            "job",
            "add",
            "rojob",
            "--schedule",
            "every 10m",
            "--agent",
            "echo",
            "--prompt",
            "hi"
        ],
        &[]
    )
    .status
    .success());
    let c_task_denied = run_cmd(
        &home,
        &[
            "call",
            "rw",
            "write_item",
            "--args",
            r#"{"text":"hi"}"#,
            "--allow-write",
        ],
        &[("OKRON_JOB", "rojob")],
    );
    assert_eq!(c_task_denied.status.code(), Some(2));
    let v_td: Value = serde_json::from_slice(&c_task_denied.stdout).unwrap();
    assert_eq!(v_td["error"]["code"], "task_not_allowed");

    // Big output is truncated cleanly below 9000 chars
    let c_big = run_cmd(&home, &["call", "ro", "big"], &[]);
    assert!(c_big.status.success());
    assert!(c_big.stdout.len() < 9000);
    let v_big: Value = serde_json::from_slice(&c_big.stdout).unwrap();
    assert_eq!(v_big["truncated"], true);

    // Timeout returns exit code 3
    let c_to = run_cmd(
        &home,
        &[
            "call",
            "ro",
            "slow",
            "--args",
            r#"{"seconds":4}"#,
            "--timeout",
            "0.4",
        ],
        &[],
    );
    assert_eq!(c_to.status.code(), Some(3));

    // 2. Test `okron mcp serve --profile gate` over stdio JSON-RPC
    let mut hub_proc = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .args(["mcp", "serve", "--profile", "gate"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        let mut stdin = hub_proc.stdin.take().unwrap();
        let mut reader = BufReader::new(hub_proc.stdout.take().unwrap());
        let mut rpc = |req: Value| -> Value {
            writeln!(stdin, "{req}").unwrap();
            stdin.flush().unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        };

        let init_res = rpc(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-03-26"}
        }));
        assert_eq!(init_res["result"]["serverInfo"]["name"], "okron-hub");

        let list_res = rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let listed_str = serde_json::to_string(&list_res).unwrap();
        assert!(!listed_str.contains("TOP-SECRET-777"));
        let names: Vec<&str> = list_res["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        assert!(names.contains(&"ro__search"));
        assert!(names.contains(&"remote__get_ping"));
        // gate profile hides `rw__*` AND hides mutating tool `ro__write_item`!
        assert!(!names.iter().any(|n| n.starts_with("rw__")));
        assert!(!names.contains(&"ro__write_item"));

        // Direct call to blocked write tool returns refused isError=true
        let blocked_call = rpc(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "ro__write_item", "arguments": {"text": "sneaky"}}
        }));
        assert_eq!(blocked_call["result"]["isError"], true);
        assert!(blocked_call["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("refused:"));
    }
    let _ = hub_proc.wait();

    http_stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", http_port));
    let _ = http_handle.join();
}

struct RunningWebhook {
    child: Child,
    port: u16,
}

impl RunningWebhook {
    fn start(home: &Path, workers: usize) -> Self {
        let mut child = Command::new(okron_bin())
            .env("OKRON_HOME", home)
            .args([
                "webhook",
                "serve",
                "--port",
                "0",
                "--workers",
                &workers.to_string(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(
            line.contains("listening on http://127.0.0.1:"),
            "unexpected startup line: {line}"
        );
        let port: u16 = line.trim().rsplit(':').next().unwrap().parse().unwrap();
        // Keep stdout pipe drained in background
        thread::spawn(move || {
            let mut sink = String::new();
            let _ = reader.read_to_string(&mut sink);
        });
        Self { child, port }
    }

    fn stop(mut self) {
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        let status = self.child.wait().unwrap();
        assert!(status.success(), "webhook serve exited with {status}");
    }
}

fn http_post(port: u16, path: &str, body: &[u8], headers: &[(&str, &str)]) -> u16 {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let first_line = resp.lines().next().unwrap_or("");
    first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse()
        .unwrap()
}

fn hmac_hex(secret: &[u8], msg: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).unwrap();
    mac.update(msg);
    hex::encode(mac.finalize().into_bytes())
}

#[test]
fn webhook_multisource_auth_replace_cancel_lock_nonstarvation_and_prune() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let fake_acp = fixture("fake_acp.py");
    let trace = tmp.path().join("acp.trace");

    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"], &[])
            .status
            .success()
    );
    assert!(run_cmd(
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
            fake_acp.to_str().unwrap(),
            "--env",
            &format!("FAKE_ACP_TRACE={}", trace.display()),
            "--env",
            "FAKE_ACP_LOAD=yes",
        ],
        &[]
    )
    .status
    .success());

    for (name, src, agent, policy) in [
        ("ok", "okron", "peer", "replace"),
        ("gh", "github", "echo", "queue"),
        ("gl", "gitlab", "echo", "merge"),
        ("cu", "codeup", "echo", "queue"),
    ] {
        assert!(run_cmd(&home, &["webhook", "init", "--job", name], &[])
            .status
            .success());
        assert!(run_cmd(
            &home,
            &[
                "job",
                "add",
                name,
                "--schedule",
                "webhook",
                "--webhook-source",
                src,
                "--after-agent",
                policy,
                "--agent",
                agent,
                "--prompt",
                "handle",
            ],
            &[]
        )
        .status
        .success());
    }

    let read_secret = |job: &str| -> Vec<u8> {
        fs::read_to_string(home.join(format!("secrets/webhook-{job}.key")))
            .unwrap()
            .trim()
            .as_bytes()
            .to_vec()
    };
    let k_ok = read_secret("ok");
    let k_gh = read_secret("gh");
    let k_gl = read_secret("gl");
    let k_cu = read_secret("cu");

    // Acquire lock on `cu` while starting workers=1 to verify locked `cu` does NOT starve `gh`!
    okron::core::set_home_override(Some(home.clone()));
    let cu_lock = okron::core::acquire_lock("job-cu", 600.0).unwrap();

    let srv = RunningWebhook::start(&home, 1);

    // Duplicate serve on same home fails cleanly
    let dup_srv = run_cmd(&home, &["webhook", "serve", "--port", "0"], &[]);
    assert!(!dup_srv.status.success());
    assert!(String::from_utf8_lossy(&dup_srv.stderr).contains("already running"));

    // Enqueue `cu` first (which is locked), then `gh`
    let cu_tok = String::from_utf8(k_cu.clone()).unwrap();
    assert_eq!(
        http_post(
            srv.port,
            "/webhook/cu",
            b"{\"mr\":9}",
            &[
                ("X-Codeup-Delivery", "cu-1"),
                ("X-Codeup-Event", "Merge Request Hook"),
                ("X-Codeup-Token", &cu_tok),
            ]
        ),
        202
    );

    let gh_body = b"{\"pr\":7}";
    let gh_sig = format!("sha256={}", hmac_hex(&k_gh, gh_body));
    assert_eq!(
        http_post(
            srv.port,
            "/webhook/gh",
            gh_body,
            &[
                ("X-GitHub-Delivery", "gh-1"),
                ("X-GitHub-Event", "pull_request"),
                ("X-Hub-Signature-256", &gh_sig),
            ]
        ),
        202
    );
    // Duplicate delivery -> 200
    assert_eq!(
        http_post(
            srv.port,
            "/webhook/gh",
            gh_body,
            &[
                ("X-GitHub-Delivery", "gh-1"),
                ("X-GitHub-Event", "pull_request"),
                ("X-Hub-Signature-256", &gh_sig),
            ]
        ),
        200
    );
    // Wrong key -> 401
    let bad_sig = format!("sha256={}", hmac_hex(&k_gl, gh_body));
    assert_eq!(
        http_post(
            srv.port,
            "/webhook/gh",
            gh_body,
            &[
                ("X-GitHub-Delivery", "gh-2"),
                ("X-Hub-Signature-256", &bad_sig),
            ]
        ),
        401
    );

    // Despite workers=1 and `cu` being older + locked, `gh` completes without starvation!
    wait_for(
        || !okron::jobs::recent_runs(Some("gh"), 5).is_empty(),
        Duration::from_secs(6),
    );
    assert!(okron::jobs::recent_runs(Some("cu"), 5).is_empty());

    // Release `cu` lock -> `cu` now runs!
    okron::core::release_lock(Some(&cu_lock));
    wait_for(
        || !okron::jobs::recent_runs(Some("cu"), 5).is_empty(),
        Duration::from_secs(6),
    );

    // GitLab merge delivery
    let gl_tok = String::from_utf8(k_gl.clone()).unwrap();
    assert_eq!(
        http_post(
            srv.port,
            "/webhook/gl",
            b"{\"push\":1}",
            &[
                ("X-Gitlab-Event-UUID", "gl-1"),
                ("X-Gitlab-Event", "Push Hook"),
                ("X-Gitlab-Token", &gl_tok),
            ]
        ),
        202
    );
    wait_for(
        || !okron::jobs::recent_runs(Some("gl"), 5).is_empty(),
        Duration::from_secs(6),
    );

    // Okron native signed delivery + replace cancellation over ACP!
    let post_okron = |event_id: &str, body: &[u8]| -> u16 {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .to_string();
        let mut signed = format!("{ts}.ok.{event_id}.").into_bytes();
        signed.extend_from_slice(body);
        let sig = format!("sha256={}", hmac_hex(&k_ok, &signed));
        http_post(
            srv.port,
            "/webhook/ok",
            body,
            &[
                ("X-Okron-Id", event_id),
                ("X-Okron-Timestamp", &ts),
                ("X-Okron-Signature", &sig),
            ],
        )
    };

    assert_eq!(post_okron("e1", b"{\"command\":\"hang\"}"), 202);
    wait_for(
        || {
            trace.exists()
                && fs::read_to_string(&trace)
                    .unwrap_or_default()
                    .contains("session/prompt")
        },
        Duration::from_secs(6),
    );
    // Send newer event e2 -> cancels e1 (`replaced`) and reuses ACP session for e2 (`ok`)!
    assert_eq!(post_okron("e2", b"{\"command\":\"done\"}"), 202);
    wait_for(
        || {
            let runs = okron::jobs::recent_runs(Some("ok"), 5);
            runs.len() == 2 && runs[0]["status"] == "ok"
        },
        Duration::from_secs(6),
    );
    let ok_runs = okron::jobs::recent_runs(Some("ok"), 5);
    assert_eq!(ok_runs[1]["status"], "replaced");
    assert_eq!(ok_runs[0]["session_action"], "reused");

    // Doctor reports running webhook service & 4 valid keys
    let doc = run_cmd(&home, &["doctor"], &[]);
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        doc_out.contains("webhook : running, 4 key(s) ok"),
        "got: {doc_out}"
    );

    srv.stop();

    // Test webhook prune & auto-retention cap
    let q = WebhookQueue::open(&home.join("webhook.sqlite3")).unwrap();
    for i in 0..4 {
        let mut m = serde_json::Map::new();
        m.insert("i".to_string(), json!(i));
        let eid = format!("cap-{i}");
        assert!(q.enqueue("capped", &eid, &m, None).unwrap());
        let _ = q.claim("capped", false).unwrap();
        q.finish_with_cap("capped", &[eid], "ok", Some("r"), Some(2))
            .unwrap();
    }
    let rec = q.recent(Some("capped"), 10).unwrap();
    assert_eq!(rec.len(), 2);
    assert_eq!(rec[0]["id"], "cap-3");
    assert_eq!(rec[1]["id"], "cap-2");

    let prune_out = run_cmd(&home, &["webhook", "prune", "--keep", "0"], &[]);
    assert!(prune_out.status.success());
    // 终态事件被裁剪后，dedupe 表仍独立保留，旧 delivery id 不可被重放
    let mut replay = serde_json::Map::new();
    replay.insert("i".to_string(), json!(0));
    assert!(!q.enqueue("capped", "cap-0", &replay, None).unwrap());
}
