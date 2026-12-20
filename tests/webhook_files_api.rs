use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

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

struct WebhookProc {
    child: Child,
    port: u16,
}

impl WebhookProc {
    fn start(home: &Path, envs: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(okron_bin());
        cmd.env("OKRON_HOME", home)
            .env_remove("OKCRON_HOME")
            .env_remove("OKDO_HOME")
            .env_remove("OKRON_WEBHOOK_API_BASE")
            .env_remove("OKRON_WEBHOOK_API_TOKEN")
            .args(["webhook", "serve", "--port", "0", "--workers", "2"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(
            line.contains("listening on http://127.0.0.1:"),
            "unexpected startup line: {line}"
        );
        let port: u16 = line.trim().rsplit(':').next().unwrap().parse().unwrap();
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
        assert!(status.success());
    }
}

fn http_request(
    port: u16,
    method: &str,
    path: &str,
    body: &[u8],
    headers: &[(&str, &str)],
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    if !body.is_empty() {
        stream.write_all(body).unwrap();
    }
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let code: u16 = resp
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse()
        .unwrap();
    let body = resp
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (code, body)
}

fn signed_github_post(
    port: u16,
    job: &str,
    event_id: &str,
    key: &[u8],
    body: &[u8],
) -> (u16, String) {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(body);
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    http_request(
        port,
        "POST",
        &format!("/webhook/{job}"),
        body,
        &[
            ("X-GitHub-Delivery", event_id),
            ("X-GitHub-Event", "pull_request"),
            ("X-Hub-Signature-256", &sig),
        ],
    )
}

fn gitlab_post(port: u16, job: &str, event_id: &str, token: &str, body: &[u8]) -> (u16, String) {
    http_request(
        port,
        "POST",
        &format!("/webhook/{job}"),
        body,
        &[
            ("X-Gitlab-Event-UUID", event_id),
            ("X-Gitlab-Event", "Merge Request Hook"),
            ("X-Gitlab-Token", token),
        ],
    )
}

type HttpReq = (String, Vec<(String, String)>, Vec<u8>);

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
    Some((format!("{method} {path}"), headers, body))
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> &'a str {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

fn respond(stream: &mut TcpStream, code: u16, body: &str) {
    let resp = format!(
        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[allow(clippy::type_complexity)]
fn spawn_files_api() -> (
    u16,
    Arc<AtomicBool>,
    Arc<Mutex<Vec<String>>>,
    thread::JoinHandle<()>,
) {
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
            let Some((line, headers, _body)) = read_http_request(&mut stream) else {
                continue;
            };
            seen_bg.lock().unwrap().push(format!(
                "{line} auth={} gh={} private={}",
                header(&headers, "authorization"),
                header(&headers, "x-github-api-version"),
                header(&headers, "private-token")
            ));
            let path = line.split_whitespace().nth(1).unwrap_or("");
            if path.starts_with("/repos/") {
                if header(&headers, "authorization") != "Bearer gh-secret-token" {
                    respond(&mut stream, 401, r#"{"message":"bad token"}"#);
                    continue;
                }
                if path.starts_with("/repos/acme/demo/pulls/42/files?") {
                    respond(
                        &mut stream,
                        200,
                        &json!([
                            {"filename": "docs/readme.md"},
                            {"filename": "src/lib.rs", "previous_filename": "src/old.rs"}
                        ])
                        .to_string(),
                    );
                } else if path.starts_with("/repos/acme/demo/pulls/43/files?") {
                    respond(&mut stream, 200, r#"[{"filename":"docs/only.md"}]"#);
                } else if path.starts_with("/repos/acme/demo/pulls/44/files?") {
                    respond(&mut stream, 500, r#"{"message":"upstream down"}"#);
                } else {
                    respond(&mut stream, 404, r#"{"message":"not found"}"#);
                }
            } else if path.starts_with("/api/v4/projects/acme%2Fdemo/merge_requests/7/changes") {
                if header(&headers, "private-token") != "gl-secret-token" {
                    respond(&mut stream, 401, r#"{"message":"bad token"}"#);
                    continue;
                }
                respond(
                    &mut stream,
                    200,
                    &json!({
                        "changes": [
                            {"old_path": "api/a.rs", "new_path": "api/b.rs"},
                            {"old_path": "README.md", "new_path": "README.md"}
                        ]
                    })
                    .to_string(),
                );
            } else {
                respond(&mut stream, 404, r#"{"message":"not found"}"#);
            }
        }
    });
    (port, stop, seen, handle)
}

fn event_rows(home: &Path, job: &str) -> Vec<Value> {
    let out = run_cmd(home, &["webhook", "events", "--job", job, "--limit", "20"]);
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

#[test]
fn webhook_fetch_files_validation_and_pr_changed_files_fallback() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"])
            .status
            .success()
    );

    // 参数校验：只支持 github/gitlab，env 名与 base URL 校验。
    let bad_source = run_cmd(
        &home,
        &[
            "job",
            "add",
            "bad1",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--webhook-fetch-files",
        ],
    );
    assert!(!bad_source.status.success());
    assert!(String::from_utf8_lossy(&bad_source.stderr).contains("github or gitlab"));
    let bad_env = run_cmd(
        &home,
        &[
            "job",
            "add",
            "bad2",
            "--schedule",
            "webhook",
            "--webhook-source",
            "github",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--webhook-fetch-files",
            "--webhook-api-token-env",
            "1bad-name",
        ],
    );
    assert!(!bad_env.status.success());
    let bad_base = run_cmd(
        &home,
        &[
            "job",
            "add",
            "bad3",
            "--schedule",
            "webhook",
            "--webhook-source",
            "github",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--webhook-fetch-files",
            "--webhook-api-base",
            "ftp://example.com",
        ],
    );
    assert!(!bad_base.status.success());

    let (api_port, stop, seen, api_handle) = spawn_files_api();
    let api_base = format!("http://127.0.0.1:{api_port}");
    assert!(run_cmd(&home, &["webhook", "init", "--job", "pr"])
        .status
        .success());
    assert!(run_cmd(&home, &["webhook", "init", "--job", "mr"])
        .status
        .success());

    let add_pr = run_cmd(
        &home,
        &[
            "job",
            "add",
            "pr",
            "--schedule",
            "webhook",
            "--webhook-source",
            "github",
            "--agent",
            "echo",
            "--prompt",
            "review pr",
            "--filter-path",
            "src/*.rs",
            "--webhook-fetch-files",
            "--webhook-api-token-env",
            "TEST_GH_TOKEN",
            "--webhook-api-base",
            &api_base,
        ],
    );
    assert!(
        add_pr.status.success(),
        "job add pr failed: {}",
        String::from_utf8_lossy(&add_pr.stderr)
    );
    let add_mr = run_cmd(
        &home,
        &[
            "job",
            "add",
            "mr",
            "--schedule",
            "webhook",
            "--webhook-source",
            "gitlab",
            "--agent",
            "echo",
            "--prompt",
            "review mr",
            "--filter-path",
            "api/*.rs",
            "--webhook-fetch-files",
            "--webhook-api-token-env",
            "TEST_GL_TOKEN",
            "--webhook-api-base",
            &format!("{api_base}/api/v4"),
        ],
    );
    assert!(
        add_mr.status.success(),
        "job add mr failed: {}",
        String::from_utf8_lossy(&add_mr.stderr)
    );

    let pr_key_text = fs::read_to_string(home.join("secrets/webhook-pr.key")).unwrap();
    let pr_key = pr_key_text.trim().as_bytes().to_vec();
    let mr_key = fs::read_to_string(home.join("secrets/webhook-mr.key"))
        .unwrap()
        .trim()
        .to_string();

    let srv = WebhookProc::start(
        &home,
        &[
            ("TEST_GH_TOKEN", "gh-secret-token"),
            ("TEST_GL_TOKEN", "gl-secret-token"),
        ],
    );

    let pr42 = br#"{"action":"opened","number":42,"pull_request":{"number":42,"head":{"ref":"feature"},"base":{"ref":"main","repo":{"full_name":"acme/demo"}}},"repository":{"full_name":"acme/demo"}}"#;
    let (code, resp) = signed_github_post(srv.port, "pr", "gh-42", &pr_key, pr42);
    assert_eq!(code, 202, "resp: {resp}");
    assert!(resp.contains("queued"), "resp: {resp}");
    wait_for(
        || {
            event_rows(&home, "pr")
                .iter()
                .any(|r| r["id"] == "gh-42" && r["status"] == "ok")
        },
        Duration::from_secs(8),
    );

    let pr43 = br#"{"action":"opened","pull_request":{"number":43,"base":{"repo":{"full_name":"acme/demo"}}},"repository":{"full_name":"acme/demo"}}"#;
    let (code, resp) = signed_github_post(srv.port, "pr", "gh-43", &pr_key, pr43);
    assert_eq!(code, 202, "resp: {resp}");
    assert!(resp.contains("filtered"), "resp: {resp}");
    assert!(!event_rows(&home, "pr").iter().any(|r| r["id"] == "gh-43"));

    let pr44 = br#"{"action":"opened","pull_request":{"number":44,"base":{"repo":{"full_name":"acme/demo"}}},"repository":{"full_name":"acme/demo"}}"#;
    let (code, resp) = signed_github_post(srv.port, "pr", "gh-44", &pr_key, pr44);
    assert_eq!(code, 503, "resp: {resp}");
    assert!(resp.contains("file_fetch_failed"), "resp: {resp}");
    assert!(!event_rows(&home, "pr").iter().any(|r| r["id"] == "gh-44"));
    let log = fs::read_to_string(home.join("log.jsonl")).unwrap_or_default();
    assert!(
        log.contains("files_fetch_failed") && log.contains("webhook_file_fetch_failed"),
        "missing fetch failure audit/alert: {log}"
    );

    let gl7 = br#"{"object_attributes":{"iid":7,"action":"open"},"project":{"path_with_namespace":"acme/demo"}}"#;
    let (code, resp) = gitlab_post(srv.port, "mr", "gl-7", &mr_key, gl7);
    assert_eq!(code, 202, "resp: {resp}");
    assert!(resp.contains("queued"), "resp: {resp}");
    wait_for(
        || {
            event_rows(&home, "mr")
                .iter()
                .any(|r| r["id"] == "gl-7" && r["status"] == "ok")
        },
        Duration::from_secs(8),
    );

    let seen_now = seen.lock().unwrap().clone();
    assert!(
        seen_now
            .iter()
            .any(|s| s.contains("/repos/acme/demo/pulls/42/files")
                && s.contains("auth=Bearer gh-secret-token")
                && s.contains("gh=2022-11-28")),
        "GitHub files API request not seen: {seen_now:?}"
    );
    assert!(
        seen_now.iter().any(|s| s
            .contains("/api/v4/projects/acme%2Fdemo/merge_requests/7/changes")
            && s.contains("private=gl-secret-token")),
        "GitLab changes API request not seen: {seen_now:?}"
    );

    srv.stop();
    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", api_port));
    let _ = api_handle.join();
}

#[test]
fn webhook_files_response_parsers_cover_renames_and_gitlab_changes() {
    use okron::webhook_files::parse_response_for_test;
    let gh = json!([
        {"filename": "src/new.rs", "previous_filename": "src/old.rs"},
        {"filename": "docs/a.md"}
    ]);
    assert_eq!(
        parse_response_for_test("github", &gh),
        vec!["src/new.rs", "src/old.rs", "docs/a.md"]
    );
    let gl = json!({"changes": [
        {"old_path": "api/old.rs", "new_path": "api/new.rs"},
        {"old_path": "README.md", "new_path": "README.md"}
    ]});
    assert_eq!(
        parse_response_for_test("gitlab", &gl),
        vec!["api/new.rs", "api/old.rs", "README.md", "README.md"]
    );
}
