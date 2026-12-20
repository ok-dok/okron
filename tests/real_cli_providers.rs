use serde_json::Value;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

fn okron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_okron"))
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    for dir in env::split_paths(&paths) {
        let cand = dir.join(name);
        if let Ok(meta) = fs::metadata(&cand) {
            use std::os::unix::fs::PermissionsExt;
            if meta.is_file() && (meta.permissions().mode() & 0o111) != 0 {
                return Some(cand);
            }
        }
    }
    None
}

fn real_tests_enabled() -> bool {
    env::var("OKRON_REAL_CLI_TESTS").ok().as_deref() == Some("1")
}

fn run_cmd(home: &Path, envs: &[(&str, String)], args: &[&str]) -> Output {
    let mut cmd = Command::new(okron_bin());
    cmd.env("OKRON_HOME", home)
        .env_remove("OKCRON_HOME")
        .env_remove("OKDO_HOME")
        .args(args)
        .stdin(Stdio::null());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("failed to run okron")
}

fn parse_summary(stdout: &str) -> Value {
    let mut depth = 0i32;
    let mut start = None;
    let mut in_str = false;
    let mut esc = false;
    let mut last = None;
    for (idx, ch) in stdout.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start.take() {
                        if let Ok(v) = serde_json::from_str::<Value>(&stdout[s..=idx]) {
                            last = Some(v);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    last.expect("no JSON object in stdout")
}

struct MockResp {
    status: u16,
    content_type: &'static str,
    body: String,
}

impl MockResp {
    fn json(status: u16, body: String) -> Self {
        Self {
            status,
            content_type: "application/json",
            body,
        }
    }
    fn sse(body: String) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body,
        }
    }
}

type Handler = Arc<dyn Fn(&str, &[u8]) -> MockResp + Send + Sync>;

struct MockServer {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    handle: thread::JoinHandle<()>,
}

impl MockServer {
    fn start(handler: Handler) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let requests_bg = requests.clone();
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let handler = handler.clone();
                let requests = requests_bg.clone();
                thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let Some((method, path, body)) = read_http_request(&mut stream) else {
                        return;
                    };
                    let body_text = String::from_utf8_lossy(&body).to_string();
                    requests
                        .lock()
                        .unwrap()
                        .push((format!("{method} {path}"), body_text));
                    let resp = handler(&path, &body);
                    let mut out = format!(
                        "HTTP/1.1 {} X\r\nContent-Type: {}\r\nConnection: close\r\n",
                        resp.status, resp.content_type
                    );
                    if resp.content_type != "text/event-stream" {
                        out.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
                    }
                    out.push_str("\r\n");
                    out.push_str(&resp.body);
                    let _ = stream.write_all(out.as_bytes());
                    let _ = stream.flush();
                });
            }
        });
        Self {
            port,
            stop,
            requests,
            handle,
        }
    }

    fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let _ = self.handle.join();
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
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
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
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
    Some((method, path, body))
}

fn anthropic_handler() -> Handler {
    Arc::new(|path, _body| {
        if path.starts_with("/v1/messages/count_tokens") {
            return MockResp::json(200, r#"{"input_tokens":10}"#.to_string());
        }
        if path.starts_with("/v1/messages") {
            let events = [
                (
                    "message_start",
                    serde_json::json!({"type":"message_start","message":{"id":"msg_mock","type":"message","role":"assistant","content":[],"model":"mock-model","stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":1,"output_tokens":1}}}),
                ),
                (
                    "content_block_start",
                    serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                ),
                (
                    "content_block_delta",
                    serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"OK-CLAUDE-MOCK"}}),
                ),
                (
                    "content_block_stop",
                    serde_json::json!({"type":"content_block_stop","index":0}),
                ),
                (
                    "message_delta",
                    serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":1}}),
                ),
                ("message_stop", serde_json::json!({"type":"message_stop"})),
            ];
            let mut body = String::new();
            for (ev, data) in events {
                body.push_str(&format!("event: {ev}\ndata: {data}\n\n"));
            }
            return MockResp::sse(body);
        }
        MockResp::json(404, r#"{"error":"not found"}"#.to_string())
    })
}

fn responses_handler() -> Handler {
    Arc::new(|path, _body| {
        if path.ends_with("/responses") {
            let events = [
                (
                    "response.created",
                    serde_json::json!({"type":"response.created","response":{"id":"resp_mock","object":"response","created_at":1,"status":"in_progress","model":"mock-model","output":[]}}),
                ),
                (
                    "response.output_item.added",
                    serde_json::json!({"type":"response.output_item.added","output_index":0,"item":{"id":"msg_mock","type":"message","status":"in_progress","role":"assistant","content":[]}}),
                ),
                (
                    "response.content_part.added",
                    serde_json::json!({"type":"response.content_part.added","item_id":"msg_mock","output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}),
                ),
                (
                    "response.output_text.delta",
                    serde_json::json!({"type":"response.output_text.delta","item_id":"msg_mock","output_index":0,"content_index":0,"delta":"OK-CODEX-MOCK"}),
                ),
                (
                    "response.output_text.done",
                    serde_json::json!({"type":"response.output_text.done","item_id":"msg_mock","output_index":0,"content_index":0,"text":"OK-CODEX-MOCK"}),
                ),
                (
                    "response.content_part.done",
                    serde_json::json!({"type":"response.content_part.done","item_id":"msg_mock","output_index":0,"content_index":0,"part":{"type":"output_text","text":"OK-CODEX-MOCK","annotations":[]}}),
                ),
                (
                    "response.output_item.done",
                    serde_json::json!({"type":"response.output_item.done","output_index":0,"item":{"id":"msg_mock","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"OK-CODEX-MOCK","annotations":[]}]}}),
                ),
                (
                    "response.completed",
                    serde_json::json!({"type":"response.completed","response":{"id":"resp_mock","object":"response","created_at":1,"status":"completed","model":"mock-model","output":[{"id":"msg_mock","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"OK-CODEX-MOCK","annotations":[]}]}],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}),
                ),
            ];
            let mut body = String::new();
            for (ev, data) in events {
                body.push_str(&format!("event: {ev}\ndata: {data}\n\n"));
            }
            return MockResp::sse(body);
        }
        MockResp::json(404, r#"{"error":"not found"}"#.to_string())
    })
}

#[test]
fn real_claude_cli_end_to_end_against_local_mock() {
    if !real_tests_enabled() {
        eprintln!("SKIP real_claude_cli_end_to_end_against_local_mock: set OKRON_REAL_CLI_TESTS=1");
        return;
    }
    let Some(bin) = find_executable("claude") else {
        eprintln!(
            "SKIP real_claude_cli_end_to_end_against_local_mock: claude binary not installed"
        );
        return;
    };
    let mock = MockServer::start(anthropic_handler());
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("okron");
    let claude_home = tmp.path().join("claude-home");
    fs::create_dir_all(claude_home.join(".claude")).unwrap();
    let base_url = format!("http://127.0.0.1:{}", mock.port);
    let envs = vec![
        ("HOME", claude_home.to_string_lossy().to_string()),
        (
            "CLAUDE_CONFIG_DIR",
            claude_home.join(".claude").to_string_lossy().to_string(),
        ),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
        ("NO_PROXY", "127.0.0.1,localhost".to_string()),
    ];
    assert!(run_cmd(&home, &envs, &["init"]).status.success());

    let add = run_cmd(
        &home,
        &envs,
        &[
            "agent",
            "add",
            "claude-e2e",
            "--preset",
            "claude",
            "--command",
            bin.to_str().unwrap(),
            "--args",
            "-p",
            "--args",
            "{{prompt}}",
            "--args",
            "--bare",
            "--args",
            "--model",
            "--args",
            "mock-model",
            "--env",
            &format!("ANTHROPIC_BASE_URL={base_url}"),
            "--env",
            "ANTHROPIC_API_KEY=dummy",
            "--env",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1",
            "--timeout",
            "60",
        ],
    );
    assert!(
        add.status.success(),
        "agent add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let out = run_cmd(
        &home,
        &envs,
        &[
            "agent",
            "test",
            "claude-e2e",
            "--exec",
            "--prompt",
            "ping-from-okron-claude",
        ],
    );
    assert!(
        out.status.success(),
        "agent test failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let summary = parse_summary(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(summary["status"], "ok", "summary: {summary}");
    assert_eq!(summary["exit"], 0, "summary: {summary}");
    assert!(
        summary["stdout"]
            .as_str()
            .unwrap_or("")
            .contains("OK-CLAUDE-MOCK"),
        "summary: {summary}"
    );
    let seen = mock.requests.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|(path, body)| path.starts_with("POST /v1/messages")
                && body.contains("ping-from-okron-claude")),
        "Claude request not captured: {seen:?}"
    );

    mock.stop();
}

#[test]
fn real_codex_cli_end_to_end_against_local_mock() {
    if !real_tests_enabled() {
        eprintln!("SKIP real_codex_cli_end_to_end_against_local_mock: set OKRON_REAL_CLI_TESTS=1");
        return;
    }
    let Some(bin) = find_executable("codex") else {
        eprintln!("SKIP real_codex_cli_end_to_end_against_local_mock: codex binary not installed");
        return;
    };
    let mock = MockServer::start(responses_handler());
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("okron");
    let fake_home = tmp.path().join("user-home");
    let codex_home = tmp.path().join("codex-home");
    let workdir = tmp.path().join("work");
    fs::create_dir_all(&fake_home).unwrap();
    fs::create_dir_all(&codex_home).unwrap();
    fs::create_dir_all(&workdir).unwrap();
    let base_url = format!("http://127.0.0.1:{}/v1", mock.port);
    fs::write(
        codex_home.join("config.toml"),
        format!(
            "model = \"mock-model\"\nmodel_provider = \"mock\"\napproval_policy = \"never\"\n\n\
             [model_providers.mock]\nname = \"mock\"\nbase_url = \"{base_url}\"\n\
             wire_api = \"responses\"\nenv_key = \"MOCK_API_KEY\"\n"
        ),
    )
    .unwrap();
    let envs = vec![
        ("HOME", fake_home.to_string_lossy().to_string()),
        ("NO_PROXY", "127.0.0.1,localhost".to_string()),
    ];
    assert!(run_cmd(&home, &envs, &["init"]).status.success());

    let add = run_cmd(
        &home,
        &envs,
        &[
            "agent",
            "add",
            "codex-e2e",
            "--preset",
            "codex",
            "--command",
            bin.to_str().unwrap(),
            "--args",
            "exec",
            "--args",
            "--skip-git-repo-check",
            "--args",
            "-C",
            "--args",
            workdir.to_str().unwrap(),
            "--args",
            "{{prompt}}",
            "--env",
            &format!("CODEX_HOME={}", codex_home.display()),
            "--env",
            "MOCK_API_KEY=dummy",
            "--timeout",
            "60",
        ],
    );
    assert!(
        add.status.success(),
        "agent add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let out = run_cmd(
        &home,
        &envs,
        &[
            "agent",
            "test",
            "codex-e2e",
            "--exec",
            "--prompt",
            "ping-from-okron-codex",
        ],
    );
    assert!(
        out.status.success(),
        "agent test failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let summary = parse_summary(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(summary["status"], "ok", "summary: {summary}");
    assert_eq!(summary["exit"], 0, "summary: {summary}");
    assert!(
        summary["stdout"]
            .as_str()
            .unwrap_or("")
            .contains("OK-CODEX-MOCK"),
        "summary: {summary}"
    );
    let seen = mock.requests.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|(path, body)| path.ends_with("/v1/responses")
                && body.contains("ping-from-okron-codex")),
        "Codex request not captured: {seen:?}"
    );

    mock.stop();
}
