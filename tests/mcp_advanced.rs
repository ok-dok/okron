use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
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

fn rpc(stdin: &mut impl Write, reader: &mut impl BufRead, req: Value) -> Value {
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "hub closed stdout unexpectedly");
    serde_json::from_str(&line).unwrap()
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

    // sampling/createMessage 通过本地 sampling_command 应答
    let sampled = rpc(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "samp__sample", "arguments": {"prompt": "hi"}}}),
    );
    assert_eq!(sampled["result"]["isError"], false, "sampled: {sampled}");
    assert_eq!(sampled["result"]["content"][0]["text"], "SAMPLE:sampled:hi");

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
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
    let _ = child.wait();
    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}
