use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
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

fn spawn_hub(home: &Path) -> Child {
    Command::new(okron_bin())
        .env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(["mcp", "serve", "--profile", "agent"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn rpc(stdin: &mut impl Write, reader: &mut BufReader<ChildStdout>, req: Value) -> Value {
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    while reader.buffer().is_empty() {
        let mut pfd = libc::pollfd {
            fd: reader.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 10_000) };
        if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        assert!(rc > 0, "timed out waiting for hub response to {req}");
        break;
    }
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "hub closed stdout unexpectedly");
    serde_json::from_str(&line).unwrap()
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

fn write_sampling_script(path: &Path) {
    fs::write(
        path,
        r#"import json, sys
req = json.load(sys.stdin)
params = req.get("params") or {}
messages = params.get("messages") or []
text = "?"
try:
    text = messages[0]["content"]["text"]
except Exception:
    pass
print(json.dumps({
    "role": "assistant",
    "content": {"type": "text", "text": "sampled:" + text},
    "model": "mock",
}))
"#,
    )
    .unwrap();
}

#[derive(Default)]
struct MockState {
    replies: HashMap<String, Value>,
    seen_replies: Vec<Value>,
    reply_sessions: Vec<String>,
    reply_secrets: Vec<String>,
    sample_seq: usize,
}

type SharedState = Arc<(Mutex<MockState>, Condvar)>;

struct SamplingMock {
    port: u16,
    stop: Arc<AtomicBool>,
    state: SharedState,
    handle: thread::JoinHandle<()>,
}

impl SamplingMock {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let state: SharedState = Arc::new((Mutex::new(MockState::default()), Condvar::new()));
        let state_bg = state.clone();
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let st = state_bg.clone();
                thread::spawn(move || {
                    let _ = handle_connection(&mut stream, st);
                });
            }
        });
        Self {
            port,
            stop,
            state,
            handle,
        }
    }

    fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let _ = self.handle.join();
    }
}

type ParsedHttpRequest = (String, String, Vec<(String, String)>, Vec<u8>);

fn read_http_request(stream: &mut TcpStream) -> Option<ParsedHttpRequest> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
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

fn header<'a>(headers: &'a [(String, String)], name: &str) -> &'a str {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

fn respond(
    stream: &mut TcpStream,
    code: u16,
    session: Option<&str>,
    content_type: &str,
    body: &str,
) {
    let mut resp = format!(
        "HTTP/1.1 {code} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(sid) = session {
        resp.push_str(&format!("Mcp-Session-Id: {sid}\r\n"));
    }
    resp.push_str("\r\n");
    resp.push_str(body);
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn sse_event(payload: &Value) -> String {
    format!("event: message\ndata: {}\n\n", payload)
}

fn handle_connection(stream: &mut TcpStream, state: SharedState) -> std::io::Result<()> {
    let Some((method, path, headers, body)) = read_http_request(stream) else {
        return Ok(());
    };
    if method != "POST" || path != "/mcp" {
        respond(
            stream,
            404,
            None,
            "application/json",
            r#"{"error":"not found"}"#,
        );
        return Ok(());
    }
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        respond(
            stream,
            400,
            None,
            "application/json",
            r#"{"error":"bad json"}"#,
        );
        return Ok(());
    };
    // 客户端对服务端请求（sampling）的 JSON-RPC 响应。
    if msg.get("method").is_none() && msg.get("id").is_some() {
        let key = msg["id"].to_string();
        let sid = header(&headers, "mcp-session-id").to_string();
        let secret = header(&headers, "x-broker-test").to_string();
        let (lock, cv) = &*state;
        let mut guard = lock.lock().unwrap();
        guard.replies.insert(key, msg.clone());
        guard.seen_replies.push(msg);
        guard.reply_sessions.push(sid);
        guard.reply_secrets.push(secret);
        cv.notify_all();
        drop(guard);
        respond(stream, 202, None, "application/json", "");
        return Ok(());
    }
    let Some(id) = msg.get("id").cloned() else {
        // notifications/initialized
        respond(stream, 202, None, "application/json", "");
        return Ok(());
    };
    let rpc_method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    match rpc_method {
        "initialize" => {
            let result = json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "http-sampling", "version": "1.0"}
            });
            let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
            respond(
                stream,
                200,
                Some("sess-1"),
                "application/json",
                &reply.to_string(),
            );
        }
        "tools/list" => {
            let result = json!({
                "tools": [{
                    "name": "sample",
                    "description": "Ask client to sample over HTTP SSE",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"prompt": {"type": "string"}}
                    },
                    "annotations": {"readOnlyHint": true}
                }]
            });
            let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
            respond(stream, 200, None, "application/json", &reply.to_string());
        }
        "tools/call" => {
            let tool = msg
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            if tool != "sample" {
                let reply = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"content": [{"type": "text", "text": "unknown tool"}], "isError": true}
                });
                respond(stream, 200, None, "application/json", &reply.to_string());
                return Ok(());
            }
            let prompt = msg
                .pointer("/params/arguments/prompt")
                .and_then(Value::as_str)
                .unwrap_or("hello-http")
                .to_string();
            let (lock, cv) = &*state;
            let seq = {
                let mut guard = lock.lock().unwrap();
                guard.sample_seq += 1;
                guard.sample_seq
            };
            let srv_id = json!(format!("srv-sample-{seq}"));
            let key = srv_id.to_string();
            let sampling_req = json!({
                "jsonrpc": "2.0",
                "id": srv_id,
                "method": "sampling/createMessage",
                "params": {
                    "messages": [{"role": "user", "content": {"type": "text", "text": prompt}}],
                    "maxTokens": 64
                }
            });
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
            stream.write_all(head.as_bytes())?;
            stream.write_all(sse_event(&sampling_req).as_bytes())?;
            stream.flush()?;

            let reply = {
                let mut guard = lock.lock().unwrap();
                let deadline = Instant::now() + Duration::from_secs(8);
                loop {
                    if let Some(reply) = guard.replies.remove(&key) {
                        break Some(reply);
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break None;
                    }
                    let (g, _) = cv.wait_timeout(guard, deadline - now).unwrap();
                    guard = g;
                }
            };
            let result = match reply {
                None => json!({
                    "content": [{"type": "text", "text": "SAMPLE_TIMEOUT"}],
                    "isError": true
                }),
                Some(reply) => {
                    if let Some(err) = reply.get("error") {
                        let message = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("sampling error");
                        json!({
                            "content": [{"type": "text", "text": format!("SAMPLE_ERROR:{message}")}],
                            "isError": true
                        })
                    } else {
                        let sampled = reply
                            .pointer("/result/content/text")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        json!({
                            "content": [{"type": "text", "text": format!("HTTP_SAMPLE:{sampled}")}],
                            "isError": false
                        })
                    }
                }
            };
            let final_msg = json!({"jsonrpc": "2.0", "id": id, "result": result});
            stream.write_all(sse_event(&final_msg).as_bytes())?;
            stream.flush()?;
        }
        _ => {
            let reply = json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": "not found"}
            });
            respond(stream, 200, None, "application/json", &reply.to_string());
        }
    }
    Ok(())
}

fn setup_home(tmp: &TempDir, url: &str) -> (PathBuf, PathBuf) {
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let sample_script = tmp.path().join("sample.py");
    write_sampling_script(&sample_script);
    let sample_cmd = format!("python3 '{}'", sample_script.display());
    assert!(
        run_cmd(&home, &["config", "set", "sampling_command", &sample_cmd])
            .status
            .success()
    );
    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"])
            .status
            .success()
    );
    let add = run_cmd(&home, &["mcp", "add", "remote", "--url", url]);
    assert!(
        add.status.success(),
        "mcp add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    (home, sample_script)
}

fn call_sample(
    stdin: &mut impl Write,
    reader: &mut BufReader<ChildStdout>,
    id: i64,
    prompt: &str,
) -> Value {
    rpc(
        stdin,
        reader,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": "remote__sample", "arguments": {"prompt": prompt}}
        }),
    )
}

#[test]
fn http_mcp_sampling_roundtrip_over_sse_and_error_reply() {
    let mock = SamplingMock::start();
    let tmp = TempDir::new().unwrap();
    let url = format!("http://127.0.0.1:{}/mcp", mock.port);
    let (home, _sample) = setup_home(&tmp, &url);
    let mut child = spawn_hub(&home);
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let init = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "okron-hub");
    let list = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    );
    assert!(list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "remote__sample"));

    let sampled = call_sample(&mut stdin, &mut reader, 3, "hello-http");
    assert_eq!(sampled["result"]["isError"], false, "sampled: {sampled}");
    assert_eq!(
        sampled["result"]["content"][0]["text"],
        "HTTP_SAMPLE:sampled:hello-http"
    );
    {
        let (lock, _) = &*mock.state;
        let guard = lock.lock().unwrap();
        let reply = guard.seen_replies.last().expect("sampling reply");
        assert_eq!(reply["result"]["content"]["text"], "sampled:hello-http");
        assert_eq!(
            guard.reply_sessions.last().map(String::as_str),
            Some("sess-1")
        );
    }

    // 未配置 sampling command 时回传 JSON-RPC error，而不是挂起。
    assert!(run_cmd(&home, &["config", "unset", "sampling_command"])
        .status
        .success());
    let errored = call_sample(&mut stdin, &mut reader, 4, "no-command");
    assert_eq!(errored["result"]["isError"], true, "errored: {errored}");
    let text = errored["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("SAMPLE_ERROR:") && text.contains("no sampling command"),
        "unexpected error text: {text}"
    );
    {
        let (lock, _) = &*mock.state;
        let guard = lock.lock().unwrap();
        let reply = guard.seen_replies.last().unwrap();
        assert_eq!(reply["error"]["code"], -32601);
        assert!(reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no sampling command"));
    }

    let log = fs::read_to_string(home.join("log.jsonl")).unwrap_or_default();
    assert!(
        log.contains("\"kind\":\"hub\",\"action\":\"sampling\",\"ok\":true")
            && log.contains("\"kind\":\"hub\",\"action\":\"sampling\",\"ok\":false"),
        "sampling metrics log missing: {log}"
    );

    drop(stdin);
    let status = wait_child_timeout(&mut child, Duration::from_secs(8));
    assert!(status.success());
    mock.stop();
}

#[test]
fn broker_http_mcp_sampling_runs_server_side_and_forwards_reply() {
    let mock = SamplingMock::start();
    let tmp = TempDir::new().unwrap();
    let url = format!("http://127.0.0.1:{}/mcp", mock.port);
    let (home, _sample) = setup_home(&tmp, &url);
    let secret_path = home.join("secrets/remote.json");
    fs::write(
        &secret_path,
        r#"{"headers":{"X-Broker-Test":"from-secret"}}"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&secret_path, fs::Permissions::from_mode(0o600)).unwrap();
    let socket = tmp.path().join("broker.sock");
    assert!(run_cmd(
        &home,
        &["config", "set", "broker_socket", socket.to_str().unwrap()]
    )
    .status
    .success());
    let mut broker = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(["broker", "serve", "--socket", socket.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "broker socket did not appear");
        thread::sleep(Duration::from_millis(25));
    }

    let mut child = spawn_hub(&home);
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let init = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "okron-hub");
    let sampled = call_sample(&mut stdin, &mut reader, 2, "via-broker");
    assert_eq!(sampled["result"]["isError"], false, "sampled: {sampled}");
    assert_eq!(
        sampled["result"]["content"][0]["text"],
        "HTTP_SAMPLE:sampled:via-broker"
    );
    {
        let (lock, _) = &*mock.state;
        let guard = lock.lock().unwrap();
        let reply = guard.seen_replies.last().expect("sampling reply");
        assert_eq!(reply["result"]["content"]["text"], "sampled:via-broker");
        assert_eq!(
            guard.reply_secrets.last().map(String::as_str),
            Some("from-secret")
        );
        assert_eq!(
            guard.reply_sessions.last().map(String::as_str),
            Some("sess-1")
        );
    }

    drop(stdin);
    let hub_status = wait_child_timeout(&mut child, Duration::from_secs(8));
    assert!(hub_status.success());
    unsafe {
        libc::kill(broker.id() as i32, libc::SIGTERM);
    }
    let broker_status = wait_child_timeout(&mut broker, Duration::from_secs(5));
    assert!(broker_status.success());
    mock.stop();
}
