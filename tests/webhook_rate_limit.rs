use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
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
    fn start(home: &Path) -> Self {
        let mut child = Command::new(okron_bin())
            .env("OKRON_HOME", home)
            .env_remove("OKCRON_HOME")
            .env_remove("OKDO_HOME")
            .args(["webhook", "serve", "--port", "0", "--workers", "2"])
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

fn signed_post(port: u16, job: &str, event_id: &str, key: &[u8]) -> (u16, String) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .to_string();
    let body = br#"{"action":"opened"}"#;
    let mut signed = format!("{ts}.{job}.{event_id}.").into_bytes();
    signed.extend_from_slice(body);
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(&signed);
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let path = format!("/webhook/{job}");
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Okron-Id: {event_id}\r\nX-Okron-Timestamp: {ts}\r\nX-Okron-Signature: {sig}\r\n\r\n",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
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

#[test]
fn webhook_rate_limit_validation_and_enforcement() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    assert!(run_cmd(&home, &["init"]).status.success());
    assert!(
        run_cmd(&home, &["agent", "add", "echo", "--preset", "echo"])
            .status
            .success()
    );

    let too_high = run_cmd(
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
            "--webhook-rate-per-min",
            "60001",
        ],
    );
    assert!(!too_high.status.success());
    let negative = run_cmd(
        &home,
        &[
            "job",
            "add",
            "bad2",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--webhook-rate-per-min",
            "-1",
        ],
    );
    assert!(!negative.status.success());
    let non_webhook = run_cmd(
        &home,
        &[
            "job",
            "add",
            "bad3",
            "--schedule",
            "every 5m",
            "--agent",
            "echo",
            "--prompt",
            "hi",
            "--webhook-rate-per-min",
            "10",
        ],
    );
    assert!(!non_webhook.status.success());

    assert!(run_cmd(&home, &["webhook", "init", "--job", "rl"])
        .status
        .success());
    let add = run_cmd(
        &home,
        &[
            "job",
            "add",
            "rl",
            "--schedule",
            "webhook",
            "--webhook-source",
            "okron",
            "--agent",
            "echo",
            "--prompt",
            "handle",
            "--webhook-rate-per-min",
            "2",
        ],
    );
    assert!(
        add.status.success(),
        "job add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let key = fs::read_to_string(home.join("secrets/webhook-rl.key"))
        .unwrap()
        .trim()
        .as_bytes()
        .to_vec();
    let srv = WebhookProc::start(&home);

    // 未通过验签的请求不得消耗任务配额。
    let wrong_key = vec![b'x'; 32];
    for idx in 0..4 {
        let id = format!("bad-{idx}");
        let (code, _) = signed_post(srv.port, "rl", &id, &wrong_key);
        assert_eq!(code, 401);
    }

    let (code, resp) = signed_post(srv.port, "rl", "ok-1", &key);
    assert_eq!(code, 202, "resp: {resp}");
    assert!(resp.contains("queued"), "resp: {resp}");
    let (code, resp) = signed_post(srv.port, "rl", "ok-2", &key);
    assert_eq!(code, 202, "resp: {resp}");
    assert!(resp.contains("queued"), "resp: {resp}");
    let (code, resp) = signed_post(srv.port, "rl", "ok-3", &key);
    assert_eq!(code, 429, "resp: {resp}");
    assert!(resp.contains("rate_limited"), "resp: {resp}");

    wait_for(
        || {
            let ev = run_cmd(
                &home,
                &["webhook", "events", "--job", "rl", "--limit", "10"],
            );
            let rows: Vec<Value> = serde_json::from_slice(&ev.stdout).unwrap_or_default();
            rows.iter()
                .any(|r| r["id"] == "ok-1" && r["status"] == "ok")
                && rows
                    .iter()
                    .any(|r| r["id"] == "ok-2" && r["status"] == "ok")
        },
        Duration::from_secs(8),
    );
    let ev = run_cmd(
        &home,
        &["webhook", "events", "--job", "rl", "--limit", "20"],
    );
    let rows: Vec<Value> = serde_json::from_slice(&ev.stdout).unwrap_or_default();
    assert_eq!(
        rows.len(),
        2,
        "only first two requests may enqueue: {rows:?}"
    );
    let log = fs::read_to_string(home.join("log.jsonl")).unwrap_or_default();
    assert!(
        log.contains("\"action\":\"rate_limited\"") && log.contains("\"job\":\"rl\""),
        "missing rate_limited audit: {log}"
    );

    srv.stop();
}

#[test]
fn rate_bucket_refills_over_time() {
    use okron::webhook_http::{take_rate_token, RateBucket};
    let t0 = Instant::now();
    let mut bucket = RateBucket::full(2.0, t0);
    assert!(take_rate_token(&mut bucket, 2.0, t0));
    assert!(take_rate_token(&mut bucket, 2.0, t0));
    assert!(!take_rate_token(&mut bucket, 2.0, t0));
    // 2/min = 1 token / 30s
    assert!(!take_rate_token(
        &mut bucket,
        2.0,
        t0 + Duration::from_secs(29)
    ));
    assert!(take_rate_token(
        &mut bucket,
        2.0,
        t0 + Duration::from_secs(31)
    ));
    assert!(!take_rate_token(
        &mut bucket,
        2.0,
        t0 + Duration::from_secs(31)
    ));
}
