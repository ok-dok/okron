use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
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

fn spawn_hub(home: &Path, profile: &str) -> Child {
    Command::new(okron_bin())
        .env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(["mcp", "serve", "--profile", profile])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn rpc(stdin: &mut impl Write, reader: &mut BufReader<ChildStdout>, req: Value) -> Value {
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    // 防止未来回归导致测试无限挂起：先 poll 管道最多 10s。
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
        // 有数据、EOF 或错误时都离开 poll，交给 read_line 读取或报错。
        break;
    }
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "hub closed stdout unexpectedly");
    serde_json::from_str(&line).unwrap()
}

fn wait_child_timeout(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not exit within {timeout:?}");
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn hub_resources_prompts_sampling_and_reconnect() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let fake_mcp = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake_mcp.py");
    let marker = tmp.path().join("crash.marker");
    let change_marker = tmp.path().join("change.marker");
    let sample_script = tmp.path().join("sample.py");
    fs::write(
        &sample_script,
        r#"import json, sys
req = json.load(sys.stdin)
text = req["params"]["messages"][0]["content"]["text"]
print(json.dumps({
    "role": "assistant",
    "content": {"type": "text", "text": "sampled:" + text},
    "model": "mock",
}))
"#,
    )
    .unwrap();
    let sample_cmd = format!("python3 '{}'", sample_script.display());
    assert!(
        run_cmd(&home, &["config", "set", "sampling_command", &sample_cmd])
            .status
            .success()
    );

    for (name, envs) in [
        (
            "ext",
            vec!["FAKE_NAME=ext".to_string(), "FAKE_EXTENDED=1".to_string()],
        ),
        (
            "samp",
            vec!["FAKE_NAME=samp".to_string(), "FAKE_SAMPLE=1".to_string()],
        ),
        (
            "crashy",
            vec![
                "FAKE_NAME=crashy".to_string(),
                format!("FAKE_CRASH_MARKER={}", marker.display()),
            ],
        ),
        (
            "changing",
            vec![
                "FAKE_NAME=changing".to_string(),
                format!("FAKE_CRASH_MARKER={}", change_marker.display()),
                format!("FAKE_TOOL_CHANGE_MARKER={}", change_marker.display()),
            ],
        ),
    ] {
        let mut args = vec![
            "mcp".to_string(),
            "add".to_string(),
            name.to_string(),
            "--command".to_string(),
            "python3".to_string(),
            "--args".to_string(),
            fake_mcp.to_string_lossy().to_string(),
        ];
        for env in envs {
            args.push("--env".to_string());
            args.push(env);
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run_cmd(&home, &arg_refs);
        assert!(
            out.status.success(),
            "mcp add {name} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let mut child = spawn_hub(&home, "agent");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let init = rpc(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0"}}
        }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "okron-hub");
    assert!(init["result"]["capabilities"]["resources"].is_object());
    assert!(init["result"]["capabilities"]["prompts"].is_object());

    let resources = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
    );
    let res_list = resources["result"]["resources"].as_array().unwrap();
    assert!(res_list.iter().any(|r| r["uri"] == "mem://ext/notes"));

    let templates = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 3, "method": "resources/templates/list"}),
    );
    assert!(templates["result"]["resourceTemplates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["uriTemplate"] == "mem://ext/notes/{id}"));

    let read = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 4, "method": "resources/read", "params": {"uri": "mem://ext/notes"}}),
    );
    assert_eq!(
        read["result"]["contents"][0]["text"],
        "ext:resource:mem://ext/notes"
    );

    let prompts = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 5, "method": "prompts/list"}),
    );
    assert!(prompts["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "ext__greet"));

    let got = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 6, "method": "prompts/get", "params": {"name": "ext__greet", "arguments": {"who": "world"}}}),
    );
    assert_eq!(
        got["result"]["messages"][0]["content"]["text"],
        "ext:prompt:world"
    );

    let tools = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list"}),
    );
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"samp__sample"));
    assert!(names.contains(&"crashy__crash_once"));

    // 首次调用让上游进程退出；Hub 自动重连并重试一次后成功
    let crashed = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "crashy__crash_once", "arguments": {}}}),
    );
    assert_eq!(crashed["result"]["isError"], false, "crashed: {crashed}");
    assert_eq!(crashed["result"]["content"][0]["text"], "crashy:recovered");
    assert!(marker.is_file());

    // 重连后工具列表变化：验证 Hub 目录索引同步重建
    let changing_crash = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 81, "method": "tools/call", "params": {"name": "changing__crash_once", "arguments": {}}}),
    );
    assert_eq!(
        changing_crash["result"]["isError"], false,
        "changing: {changing_crash}"
    );
    let tools_after = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 82, "method": "tools/list"}),
    );
    let names_after: Vec<&str> = tools_after["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(
        names_after.contains(&"changing__after_crash"),
        "reconnect should rebuild tool index: {names_after:?}"
    );
    assert!(
        !names_after.contains(&"changing__before_crash"),
        "stale tool index after reconnect: {names_after:?}"
    );

    // sampling/createMessage 通过本地 sampling_command 应答
    let sampled = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "samp__sample", "arguments": {"prompt": "hi"}}}),
    );
    assert_eq!(sampled["result"]["isError"], false, "sampled: {sampled}");
    assert_eq!(sampled["result"]["content"][0]["text"], "SAMPLE:sampled:hi");

    drop(stdin);
    let status = wait_child_timeout(&mut child, Duration::from_secs(8));
    assert!(status.success());

    let probe = run_cmd(&home, &["doctor", "--probe"]);
    assert!(probe.status.success());
    let probe_out = String::from_utf8_lossy(&probe.stdout);
    assert!(
        probe_out.contains("mcp-probe: ext ok tools=7"),
        "doctor probe output: {probe_out}"
    );
    assert!(
        probe_out.contains("mcp-probe: samp ok"),
        "doctor probe output: {probe_out}"
    );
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

fn http_json_response(stream: &mut TcpStream, code: u16, body: &str, content_type: &str) {
    let resp = format!(
        "HTTP/1.1 {code} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[test]
fn oauth_client_credentials_refresh_and_hub_http() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let refresh_count = Arc::new(AtomicUsize::new(0));
    let refresh_bg = refresh_count.clone();

    let server = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let Some((_method, path, headers, body)) = read_http_request(&mut stream) else {
                continue;
            };
            if path == "/token" {
                let body_str = String::from_utf8_lossy(&body);
                if body_str.contains("grant_type=refresh_token") {
                    refresh_bg.fetch_add(1, Ordering::SeqCst);
                    http_json_response(
                        &mut stream,
                        200,
                        &json!({
                            "access_token": "tok-fresh",
                            "token_type": "bearer",
                            "expires_in": 3600,
                            "refresh_token": "refresh-2"
                        })
                        .to_string(),
                        "application/json",
                    );
                } else {
                    http_json_response(
                        &mut stream,
                        200,
                        &json!({
                            "access_token": "tok-expired",
                            "token_type": "bearer",
                            "expires_in": -10,
                            "refresh_token": "refresh-1"
                        })
                        .to_string(),
                        "application/json",
                    );
                }
                continue;
            }
            if path == "/mcp" {
                let auth = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("");
                if auth != "Bearer tok-fresh" {
                    http_json_response(
                        &mut stream,
                        401,
                        "{\"error\":\"unauthorized\"}",
                        "application/json",
                    );
                    continue;
                }
                let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
                    continue;
                };
                let Some(id) = msg.get("id").cloned() else {
                    http_json_response(&mut stream, 202, "", "application/json");
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let result = match method {
                    "initialize" => json!({
                        "protocolVersion": "2025-03-26",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "oauth-http", "version": "1.0"}
                    }),
                    "tools/list" => json!({
                        "tools": [{
                            "name": "ping",
                            "description": "ping tool",
                            "inputSchema": {"type": "object", "properties": {}},
                            "annotations": {"readOnlyHint": true}
                        }]
                    }),
                    "tools/call" => json!({
                        "content": [{"type": "text", "text": "http-ok"}],
                        "isError": false
                    }),
                    _ => Value::Null,
                };
                let reply = if result.is_null() {
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "not found"}})
                } else {
                    json!({"jsonrpc": "2.0", "id": id, "result": result})
                };
                http_json_response(&mut stream, 200, &reply.to_string(), "application/json");
            }
        }
    });

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let url = format!("http://127.0.0.1:{port}/mcp");
    let token_url = format!("http://127.0.0.1:{port}/token");
    let add = run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "remote",
            "--url",
            &url,
            "--oauth-token-url",
            &token_url,
            "--oauth-client-id",
            "cid",
            "--oauth-scopes",
            "read",
        ],
    );
    assert!(
        add.status.success(),
        "mcp add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let login = run_cmd(
        &home,
        &["mcp", "oauth", "remote", "--client-secret", "csec"],
    );
    assert!(
        login.status.success(),
        "mcp oauth failed: {}",
        String::from_utf8_lossy(&login.stderr)
    );
    let cache_path = home.join("secrets/remote.oauth.json");
    assert!(cache_path.is_file());
    let mode = fs::metadata(&cache_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "oauth cache must be 0600");
    let doc = run_cmd(&home, &["doctor"]);
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        doc_out.contains("oauth   : 1 expired (refreshable)"),
        "doctor oauth status: {doc_out}"
    );

    let mut child = spawn_hub(&home, "agent");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let init = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "okron-hub");
    let list = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    );
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(
        names.contains(&"remote__ping"),
        "tools: {names:?} (oauth/refresh failed?)"
    );
    assert!(
        refresh_count.load(Ordering::SeqCst) >= 1,
        "expected refresh_token grant to be used"
    );
    let call = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "remote__ping", "arguments": {}}}),
    );
    assert_eq!(call["result"]["content"][0]["text"], "http-ok");

    drop(stdin);
    let _ = wait_child_timeout(&mut child, Duration::from_secs(8));
    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}

fn percent_decode_test(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn oauth_pkce_authorization_code_login_flow() {
    use std::collections::HashMap;
    use std::sync::Mutex;

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let bodies_bg = bodies.clone();

    let server = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let Some((_method, path, _headers, body)) = read_http_request(&mut stream) else {
                continue;
            };
            if path == "/token" {
                let body_str = String::from_utf8_lossy(&body).to_string();
                bodies_bg.lock().unwrap().push(body_str.clone());
                let ok = body_str.contains("grant_type=authorization_code")
                    && body_str.contains("code=auth-code")
                    && body_str.contains("client_id=cid")
                    && body_str.contains("client_secret=csec")
                    && body_str.contains("code_verifier=");
                if ok {
                    http_json_response(
                        &mut stream,
                        200,
                        &json!({
                            "access_token": "pkce-token",
                            "token_type": "bearer",
                            "expires_in": 3600,
                            "refresh_token": "pkce-refresh"
                        })
                        .to_string(),
                        "application/json",
                    );
                } else {
                    http_json_response(
                        &mut stream,
                        400,
                        "{\"error\":\"invalid_grant\"}",
                        "application/json",
                    );
                }
            } else {
                http_json_response(&mut stream, 404, "{}", "application/json");
            }
        }
    });

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let url = format!("http://127.0.0.1:{port}/mcp");
    let token_url = format!("http://127.0.0.1:{port}/token");
    let auth_url = format!("http://127.0.0.1:{port}/authorize");
    let add = run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "remote",
            "--url",
            &url,
            "--oauth-token-url",
            &token_url,
            "--oauth-authorization-url",
            &auth_url,
            "--oauth-client-id",
            "cid",
            "--oauth-scopes",
            "read write",
        ],
    );
    assert!(
        add.status.success(),
        "mcp add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let mut child = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args([
            "mcp",
            "oauth",
            "remote",
            "--client-secret",
            "csec",
            "--no-browser",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let trimmed = line.trim().to_string();
            if tx.send(trimmed).is_err() {
                break;
            }
            line.clear();
        }
    });

    let mut authorize_url = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        if line.starts_with("http://") {
            authorize_url = Some(line);
            break;
        }
    }
    let authorize_url = authorize_url.expect("oauth login did not print authorization URL");
    let query = authorize_url.split_once('?').expect("no query").1;
    let mut params = HashMap::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            params.insert(percent_decode_test(k), percent_decode_test(v));
        }
    }
    assert_eq!(
        params.get("response_type").map(String::as_str),
        Some("code")
    );
    assert_eq!(params.get("client_id").map(String::as_str), Some("cid"));
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert!(params.get("code_challenge").is_some_and(|c| !c.is_empty()));
    let state = params.get("state").cloned().expect("state");
    let redirect_uri = params.get("redirect_uri").cloned().expect("redirect_uri");
    assert!(redirect_uri.starts_with("http://127.0.0.1:"));

    // 模拟浏览器回调
    let hostport = redirect_uri
        .strip_prefix("http://")
        .unwrap()
        .split('/')
        .next()
        .unwrap()
        .to_string();
    let mut cb = TcpStream::connect(hostport).unwrap();
    let req = format!(
        "GET /callback?code=auth-code&state={state} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    );
    cb.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    cb.read_to_string(&mut resp).unwrap();
    assert!(resp.contains("OAuth complete"), "callback resp: {resp}");

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            panic!("oauth login did not exit after callback");
        }
        thread::sleep(Duration::from_millis(25));
    };
    assert!(status.success(), "oauth login failed");
    let cache: Value =
        serde_json::from_str(&fs::read_to_string(home.join("secrets/remote.oauth.json")).unwrap())
            .unwrap();
    assert_eq!(cache["access_token"], "pkce-token");
    assert_eq!(cache["refresh_token"], "pkce-refresh");
    let reqs = bodies.lock().unwrap();
    assert!(
        reqs.iter()
            .any(|b| b.contains("grant_type=authorization_code")),
        "token requests: {reqs:?}"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}
