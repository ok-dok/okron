use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn run_cmd(home: &Path, args: &[&str]) -> Output {
    Command::new(okron_bin())
        .env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .env_remove("OKRON_BROKER_SOCKET")
        .args(args)
        .output()
        .expect("failed to run okron")
}

#[derive(Clone, Copy)]
struct MockConfig {
    use_www_authenticate: bool,
    resource_metadata_path: &'static str,
    issuer_prefix: &'static str,
    token: &'static str,
    client_id: &'static str,
}

type MockParts = (
    u16,
    Arc<AtomicBool>,
    Arc<Mutex<Vec<String>>>,
    thread::JoinHandle<()>,
);

#[allow(clippy::type_complexity)]
fn spawn_mock(cfg: MockConfig) -> MockParts {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = seen.clone();
    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let Some((method, path, headers, body)) = read_http_request(&mut stream) else {
                continue;
            };
            let auth = header(&headers, "authorization");
            seen_bg
                .lock()
                .unwrap()
                .push(format!("{method} {path} auth={auth}"));
            let origin = format!("http://127.0.0.1:{port}");
            let issuer = format!("{origin}{}", cfg.issuer_prefix);
            if method == "GET" && path == "/mcp" {
                if cfg.use_www_authenticate {
                    let meta = format!("{origin}{}", cfg.resource_metadata_path);
                    respond(
                        &mut stream,
                        401,
                        &[(
                            "WWW-Authenticate",
                            &format!("Bearer resource_metadata=\"{meta}\""),
                        )],
                        r#"{"error":"unauthorized"}"#,
                    );
                } else {
                    respond(&mut stream, 404, &[], r#"{"error":"not found"}"#);
                }
                continue;
            }
            if method == "GET" && path == cfg.resource_metadata_path {
                let meta_ok = if cfg.use_www_authenticate {
                    cfg.resource_metadata_path == "/.well-known/oauth-protected-resource"
                } else {
                    cfg.resource_metadata_path.ends_with("/mcp")
                };
                if meta_ok {
                    respond(
                        &mut stream,
                        200,
                        &[],
                        &json!({"resource": format!("{origin}/mcp"), "authorization_servers": [issuer]}).to_string(),
                    );
                } else {
                    respond(&mut stream, 404, &[], r#"{"error":"not found"}"#);
                }
                continue;
            }
            let as_meta_path = format!(
                "{}//.well-known/oauth-authorization-server",
                cfg.issuer_prefix
            );
            let as_meta_path = as_meta_path.replace("//.well-known", "/.well-known");
            if method == "GET" && path == as_meta_path {
                respond(
                    &mut stream,
                    200,
                    &[],
                    &json!({
                        "issuer": issuer,
                        "token_endpoint": format!("{origin}/token")
                    })
                    .to_string(),
                );
                continue;
            }
            if method == "POST" && path == "/token" {
                let text = String::from_utf8_lossy(&body);
                let ok = text.contains("grant_type=client_credentials")
                    && text.contains(&format!("client_id={}", cfg.client_id))
                    && text.contains("client_secret=sec")
                    && text.contains("scope=read");
                if !ok {
                    respond(&mut stream, 400, &[], r#"{"error":"invalid_request"}"#);
                    continue;
                }
                respond(
                    &mut stream,
                    200,
                    &[],
                    &json!({
                        "access_token": cfg.token,
                        "token_type": "bearer",
                        "expires_in": 3600
                    })
                    .to_string(),
                );
                continue;
            }
            if method == "POST" && path == "/mcp" {
                if auth != format!("Bearer {}", cfg.token) {
                    respond(&mut stream, 401, &[], r#"{"error":"unauthorized"}"#);
                    continue;
                }
                let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
                    respond(&mut stream, 400, &[], r#"{"error":"bad json"}"#);
                    continue;
                };
                let Some(id) = msg.get("id").cloned() else {
                    respond(&mut stream, 202, &[], "");
                    continue;
                };
                let rpc_method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let result = match rpc_method {
                    "initialize" => json!({
                        "protocolVersion": "2025-03-26",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "auto-oauth", "version": "1.0"}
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
                        "content": [{"type": "text", "text": "oauth-auto-ok"}],
                        "isError": false
                    }),
                    _ => {
                        let reply = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"not found"}});
                        respond(&mut stream, 200, &[], &reply.to_string());
                        continue;
                    }
                };
                let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
                respond(&mut stream, 200, &[], &reply.to_string());
                continue;
            }
            respond(&mut stream, 404, &[], r#"{"error":"not found"}"#);
        }
    });
    (port, stop, seen, handle)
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

fn respond(stream: &mut TcpStream, code: u16, headers: &[(&str, &str)], body: &str) {
    let mut resp = format!(
        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    resp.push_str(body);
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[test]
fn oauth_auto_discovers_from_www_authenticate_and_caches_login() {
    let cfg = MockConfig {
        use_www_authenticate: true,
        resource_metadata_path: "/.well-known/oauth-protected-resource",
        issuer_prefix: "/issuer",
        token: "tok-auto-header",
        client_id: "cid-auto",
    };
    let (port, stop, seen, handle) = spawn_mock(cfg);
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let url = format!("http://127.0.0.1:{port}/mcp");
    let add = run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "remote",
            "--url",
            &url,
            "--oauth-client-id",
            "cid-auto",
            "--oauth-scopes",
            "read",
        ],
    );
    assert!(
        add.status.success(),
        "mcp add without token_url/issuer should be allowed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let login = run_cmd(&home, &["mcp", "oauth", "remote", "--client-secret", "sec"]);
    assert!(
        login.status.success(),
        "oauth login failed: {}",
        String::from_utf8_lossy(&login.stderr)
    );
    let summary: Value = serde_json::from_slice(&login.stdout).unwrap();
    assert_eq!(summary["mode"], "client_credentials");
    let cache_path = home.join("secrets/remote.oauth.json");
    let mode = fs::metadata(&cache_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let cache: Value = serde_json::from_str(&fs::read_to_string(&cache_path).unwrap()).unwrap();
    assert_eq!(cache["access_token"], "tok-auto-header");
    assert!(cache["token_url"].as_str().unwrap().ends_with("/token"));
    let log = fs::read_to_string(home.join("log.jsonl")).unwrap_or_default();
    assert!(
        log.contains("\"kind\":\"oauth\"")
            && log.contains("\"action\":\"discovered\"")
            && log.contains("/issuer"),
        "missing discovery audit: {log}"
    );

    let call = run_cmd(&home, &["call", "remote", "ping"]);
    assert!(
        call.status.success(),
        "call failed: stdout={} stderr={}",
        String::from_utf8_lossy(&call.stdout),
        String::from_utf8_lossy(&call.stderr)
    );
    let out: Value = serde_json::from_slice(&call.stdout).unwrap();
    assert_eq!(out["result"]["content"][0]["text"], "oauth-auto-ok");

    let seen_now = seen.lock().unwrap().clone();
    assert!(
        seen_now.iter().any(|s| s == "GET /mcp auth="),
        "expected unauthenticated probe for WWW-Authenticate: {seen_now:?}"
    );
    assert!(
        seen_now.iter().any(|s| s == "POST /token auth="),
        "expected token endpoint call: {seen_now:?}"
    );
    assert!(
        seen_now
            .iter()
            .any(|s| s.starts_with("POST /mcp auth=Bearer tok-auto-header")),
        "expected MCP call with discovered token: {seen_now:?}"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = handle.join();
}

#[test]
fn oauth_auto_discovers_path_aware_well_known_fallback() {
    let cfg = MockConfig {
        use_www_authenticate: false,
        resource_metadata_path: "/.well-known/oauth-protected-resource/mcp",
        issuer_prefix: "",
        token: "tok-auto-path",
        client_id: "cid-path",
    };
    let (port, stop, seen, handle) = spawn_mock(cfg);
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let url = format!("http://127.0.0.1:{port}/mcp");
    let add = run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "remote",
            "--url",
            &url,
            "--oauth-client-id",
            "cid-path",
            "--oauth-scopes",
            "read",
        ],
    );
    assert!(
        add.status.success(),
        "mcp add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let login = run_cmd(&home, &["mcp", "oauth", "remote", "--client-secret", "sec"]);
    assert!(
        login.status.success(),
        "oauth login failed: {}",
        String::from_utf8_lossy(&login.stderr)
    );
    let cache: Value =
        serde_json::from_str(&fs::read_to_string(home.join("secrets/remote.oauth.json")).unwrap())
            .unwrap();
    assert_eq!(cache["access_token"], "tok-auto-path");
    let seen_now = seen.lock().unwrap().clone();
    assert!(
        seen_now
            .iter()
            .any(|s| s == "GET /.well-known/oauth-protected-resource/mcp auth="),
        "expected path-aware protected resource metadata request: {seen_now:?}"
    );
    assert!(
        seen_now
            .iter()
            .any(|s| s == "GET /.well-known/oauth-authorization-server auth="),
        "expected origin AS metadata request: {seen_now:?}"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = handle.join();
}

#[test]
fn oauth_auto_discovery_failure_is_reported_without_cache() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let url = format!("http://127.0.0.1:{port}/mcp");
    assert!(run_cmd(
        &home,
        &[
            "mcp",
            "add",
            "remote",
            "--url",
            &url,
            "--oauth-client-id",
            "cid",
        ]
    )
    .status
    .success());
    let login = run_cmd(&home, &["mcp", "oauth", "remote"]);
    assert!(!login.status.success());
    let err = String::from_utf8_lossy(&login.stderr);
    assert!(
        err.contains("discovery failed") || err.contains("auto-discovery failed"),
        "unexpected error: {err}"
    );
    assert!(!home.join("secrets/remote.oauth.json").exists());
    let log = fs::read_to_string(home.join("log.jsonl")).unwrap_or_default();
    assert!(
        log.contains("\"kind\":\"oauth\",\"action\":\"discovery_failed\""),
        "discovery failure audit missing: {log}"
    );
}
