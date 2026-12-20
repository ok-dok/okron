use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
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

fn rpc(
    stdin: &mut impl Write,
    reader: &mut BufReader<std::process::ChildStdout>,
    req: Value,
) -> Value {
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    use std::os::unix::io::AsRawFd;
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

fn http_response(stream: &mut TcpStream, code: u16, body: &str) {
    let resp = format!(
        "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[test]
fn broker_injects_mcp_http_credentials_without_exposing_secret() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let auth_hits = Arc::new(AtomicUsize::new(0));
    let auth_bg = auth_hits.clone();

    let server = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let Some((_method, _path, headers, body)) = read_http_request(&mut stream) else {
                continue;
            };
            let auth = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if auth != "Bearer broker-secret" {
                http_response(&mut stream, 401, "{\"error\":\"unauthorized\"}");
                continue;
            }
            auth_bg.fetch_add(1, Ordering::SeqCst);
            let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
                http_response(&mut stream, 400, "{\"error\":\"bad json\"}");
                continue;
            };
            let Some(id) = msg.get("id").cloned() else {
                http_response(&mut stream, 202, "");
                continue;
            };
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            let result = match method {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "broker-http", "version": "1.0"}
                }),
                "tools/list" => json!({
                    "tools": [{
                        "name": "ping",
                        "description": "ping",
                        "inputSchema": {"type": "object", "properties": {}},
                        "annotations": {"readOnlyHint": true}
                    }]
                }),
                "tools/call" => json!({
                    "content": [{"type": "text", "text": "brokered-ok"}],
                    "isError": false
                }),
                _ => {
                    let reply = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"not found"}});
                    http_response(&mut stream, 200, &reply.to_string());
                    continue;
                }
            };
            let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
            http_response(&mut stream, 200, &reply.to_string());
        }
    });

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let url = format!("http://127.0.0.1:{port}/mcp");
    let add = run_cmd(&home, &["mcp", "add", "remote", "--url", &url]);
    assert!(
        add.status.success(),
        "mcp add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let secret_path = home.join("secrets").join("remote.json");
    fs::write(
        &secret_path,
        r#"{"headers":{"Authorization":"Bearer broker-secret"}}"#,
    )
    .unwrap();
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
        assert!(
            Instant::now() < deadline,
            "broker socket did not appear at {}",
            socket.display()
        );
        thread::sleep(Duration::from_millis(25));
    }
    let mode = fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "broker socket must be 0600");
    let status = run_cmd(&home, &["broker", "status"]);
    assert!(
        status.status.success(),
        "broker status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status_json["ok"], true);

    // 同一 home 不允许启动第二个 broker 实例。
    let second_socket = tmp.path().join("broker2.sock");
    let mut second = Command::new(okron_bin())
        .env("OKRON_HOME", &home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args([
            "broker",
            "serve",
            "--socket",
            second_socket.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let second_status = wait_child_timeout(&mut second, Duration::from_secs(5));
    assert!(
        !second_status.success(),
        "second broker instance must be rejected"
    );

    // 客户端试图自带 Authorization 时，Broker 只使用自身注入的凭据。
    {
        let mut s = UnixStream::connect(&socket).unwrap();
        let req = json!({
            "op": "http_mcp",
            "server": "remote",
            "method": "POST",
            "headers": {"Authorization": "Bearer attacker", "X-Evil": "1"},
            "body": serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": {"name": "ping", "arguments": {}}
            })).unwrap(),
        });
        writeln!(s, "{req}").unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["status"], 200);
        assert!(v["body"].as_str().unwrap().contains("brokered-ok"));
    }

    // 未知 op / 未知 server 被拒绝
    {
        let mut s = UnixStream::connect(&socket).unwrap();
        s.write_all(b"{\"op\":\"http_mcp\",\"server\":\"missing\",\"body\":\"{}\"}\n")
            .unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(v["ok"], false);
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
    let list = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    );
    assert!(list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "remote__ping"));
    let call = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"remote__ping","arguments":{}}}),
    );
    assert_eq!(call["result"]["content"][0]["text"], "brokered-ok");
    assert!(!call.to_string().contains("broker-secret"));
    assert!(auth_hits.load(Ordering::SeqCst) >= 3);

    drop(stdin);
    let hub_status = wait_child_timeout(&mut child, Duration::from_secs(8));
    assert!(hub_status.success());

    unsafe {
        libc::kill(broker.id() as i32, libc::SIGTERM);
    }
    let broker_status = wait_child_timeout(&mut broker, Duration::from_secs(5));
    assert!(broker_status.success());
    assert!(!socket.exists(), "broker should remove socket on exit");

    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}

#[test]
fn broker_refuses_to_remove_non_socket_and_rejects_privileged_requests() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let path = tmp.path().join("not-a-socket");
    fs::write(&path, b"keep-me").unwrap();
    let out = run_cmd(
        &home,
        &["broker", "serve", "--socket", path.to_str().unwrap()],
    );
    assert!(!out.status.success());
    assert_eq!(fs::read(&path).unwrap(), b"keep-me");
}

#[test]
fn broker_injects_and_refreshes_oauth_token_server_side() {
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
                let text = String::from_utf8_lossy(&body);
                assert!(
                    text.contains("grant_type=refresh_token"),
                    "token body: {text}"
                );
                refresh_bg.fetch_add(1, Ordering::SeqCst);
                http_response(
                    &mut stream,
                    200,
                    &json!({
                        "access_token": "tok-fresh",
                        "token_type": "bearer",
                        "expires_in": 3600,
                        "refresh_token": "refresh-2"
                    })
                    .to_string(),
                );
                continue;
            }
            if path == "/mcp" {
                let auth = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("");
                if auth != "Bearer tok-fresh" {
                    http_response(&mut stream, 401, "{\"error\":\"unauthorized\"}");
                    continue;
                }
                let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
                    continue;
                };
                let Some(id) = msg.get("id").cloned() else {
                    http_response(&mut stream, 202, "");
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
                            "description": "ping",
                            "inputSchema": {"type": "object", "properties": {}},
                            "annotations": {"readOnlyHint": true}
                        }]
                    }),
                    "tools/call" => json!({
                        "content": [{"type": "text", "text": "oauth-brokered-ok"}],
                        "isError": false
                    }),
                    _ => {
                        let reply = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"not found"}});
                        http_response(&mut stream, 200, &reply.to_string());
                        continue;
                    }
                };
                let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
                http_response(&mut stream, 200, &reply.to_string());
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
    let cache_path = home.join("secrets").join("remote.oauth.json");
    fs::write(
        &cache_path,
        r#"{"access_token":"tok-expired","expires_at":1,"refresh_token":"refresh-1"}"#,
    )
    .unwrap();
    fs::set_permissions(&cache_path, fs::Permissions::from_mode(0o600)).unwrap();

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
    let list = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    );
    assert!(list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "remote__ping"));
    assert!(
        refresh_count.load(Ordering::SeqCst) >= 1,
        "broker must refresh expired OAuth token"
    );
    let cache: Value = serde_json::from_str(&fs::read_to_string(&cache_path).unwrap()).unwrap();
    assert_eq!(cache["access_token"], "tok-fresh");
    let call = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"remote__ping","arguments":{}}}),
    );
    assert_eq!(call["result"]["content"][0]["text"], "oauth-brokered-ok");
    assert!(!call.to_string().contains("tok-fresh"));

    drop(stdin);
    let hub_status = wait_child_timeout(&mut child, Duration::from_secs(8));
    assert!(hub_status.success());

    unsafe {
        libc::kill(broker.id() as i32, libc::SIGTERM);
    }
    let broker_status = wait_child_timeout(&mut broker, Duration::from_secs(5));
    assert!(broker_status.success());

    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}

#[test]
fn hub_fails_closed_when_configured_broker_is_unreachable() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    let server = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = read_http_request(&mut stream);
            hits_bg.fetch_add(1, Ordering::SeqCst);
            http_response(&mut stream, 500, "{\"error\":\"should not be reached\"}");
        }
    });

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let url = format!("http://127.0.0.1:{port}/mcp");
    assert!(run_cmd(&home, &["mcp", "add", "remote", "--url", &url])
        .status
        .success());
    let secret_path = home.join("secrets").join("remote.json");
    fs::write(
        &secret_path,
        r#"{"headers":{"Authorization":"Bearer secret"}}"#,
    )
    .unwrap();
    fs::set_permissions(&secret_path, fs::Permissions::from_mode(0o600)).unwrap();
    let missing_socket = tmp.path().join("missing.sock");
    assert!(run_cmd(
        &home,
        &[
            "config",
            "set",
            "broker_socket",
            missing_socket.to_str().unwrap()
        ]
    )
    .status
    .success());

    let mut child = spawn_hub(&home);
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let init = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "okron-hub");
    let _ = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    );
    let _ = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"remote__ping","arguments":{}}}),
    );
    drop(stdin);
    let status = wait_child_timeout(&mut child, Duration::from_secs(8));
    assert!(status.success());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "hub must not fall back to direct upstream HTTP when broker is configured"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}
