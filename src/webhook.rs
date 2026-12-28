//! 本机 Webhook 服务：密钥管理、单实例守护、按任务独占分发器、ACP 会话驻留复用与优雅退出。

use crate::acp::AcpRunner;
use crate::webhook_http::{TargetAuth, WebhookHttpServer};
use crate::webhook_queue::{RetryPolicy, WebhookQueue};
use crate::{agents, core, jobs};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    SIGNAL_STOP.store(true, Ordering::SeqCst);
}

pub fn open_queue() -> Result<WebhookQueue, String> {
    WebhookQueue::open(&core::home().join("webhook.sqlite3"))
}

pub fn key_path(job: Option<&str>) -> Result<PathBuf, String> {
    if let Some(j) = job {
        if !agents::name_re().is_match(j) {
            return Err(format!("bad job name {j:?}"));
        }
        return Ok(core::home()
            .join("secrets")
            .join(format!("webhook-{j}.key")));
    }
    Ok(core::home().join("secrets").join("webhook.key"))
}

pub fn read_key(path: &Path) -> Result<Vec<u8>, String> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("invalid key path {}", path.display()))?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::NotFound {
            return Err(format!(
                "missing webhook key {}, run okron webhook init",
                path.display()
            ));
        }
        return Err(format!("cannot read webhook key {}: {err}", path.display()));
    }

    let mut file = unsafe { fs::File::from_raw_fd(fd) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::fstat(file.as_raw_fd(), &mut st) };
    if rc != 0 {
        return Err(format!(
            "cannot stat webhook key {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    // mode_t 在 macOS 是 u16、Linux 是 u32：统一升到 u64 再比。
    // 直接 `as u32` 会在 Linux 上被 clippy 判成 unnecessary_cast（-D warnings 即红）。
    let mode = u64::from(st.st_mode);
    let is_reg = (mode & u64::from(libc::S_IFMT)) == u64::from(libc::S_IFREG);
    let my_uid = unsafe { libc::getuid() };
    if !is_reg || (mode & 0o077) != 0 || st.st_uid != my_uid {
        return Err(
            "webhook key must be a private file owned by the current user (chmod 600)".to_string(),
        );
    }

    let mut buf = Vec::with_capacity(128);
    let mut reader = (&mut file).take(4097);
    reader
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read webhook key {}: {e}", path.display()))?;
    let trimmed = trim_ascii_whitespace(&buf);
    if st.st_size > 4096 || trimmed.len() < 32 {
        return Err("webhook key needs 32–4096 bytes".to_string());
    }
    Ok(trimmed.to_vec())
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

pub fn init_key(job: Option<&str>) -> Result<PathBuf, String> {
    let _ = core::ensure_dirs();
    let path = key_path(job)?;
    let _guard = core::file_lock("webhook-init");
    if fs::symlink_metadata(&path).is_err() {
        let mut rnd = [0u8; 32];
        getrandom::getrandom(&mut rnd).map_err(|e| format!("RNG error: {e}"))?;
        let text = format!("{}\n", hex::encode(rnd));
        core::write_text_atomic(&path, &text, 0o600)
            .map_err(|e| format!("cannot write webhook key {}: {e}", path.display()))?;
    }
    read_key(&path)?;
    Ok(path)
}

pub fn is_service_running() -> bool {
    let lock_path = core::home().join("locks").join("webhook.serve");
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
    else {
        return false;
    };
    let fd = file.as_raw_fd();
    unsafe {
        if libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) != 0 {
            return std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock;
        }
        let _ = libc::flock(fd, libc::LOCK_UN);
    }
    false
}

pub fn doctor_summary() -> String {
    let secrets_dir = core::home().join("secrets");
    let mut key_files = Vec::new();
    if let Ok(entries) = fs::read_dir(&secrets_dir) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if name.ends_with(".key") && (name == "webhook.key" || name.starts_with("webhook-")) {
                key_files.push(path);
            }
        }
    }
    let running = is_service_running();
    let db_path = core::home().join("webhook.sqlite3");
    if key_files.is_empty() && !running && !db_path.exists() {
        return "not configured".to_string();
    }

    let mut bad_keys = Vec::new();
    for path in &key_files {
        if read_key(path).is_err() {
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                bad_keys.push(name.to_string());
            }
        }
    }
    let key_part = if !bad_keys.is_empty() {
        format!("⚠ invalid key ({})", bad_keys.join(", "))
    } else if !key_files.is_empty() {
        format!("{} key(s) ok", key_files.len())
    } else {
        "no key".to_string()
    };
    let svc_part = if running { "running" } else { "stopped" };
    let q_part = if db_path.exists() {
        match open_queue().and_then(|q| q.status_counts().map_err(|e| e.to_string())) {
            Ok(counts) => {
                let queued = counts.get("queued").copied().unwrap_or(0);
                let running_cnt = counts.get("running").copied().unwrap_or(0);
                let dead = counts.get("dead").copied().unwrap_or(0);
                let terminal: usize = counts
                    .iter()
                    .filter(|(k, _)| k.as_str() != "queued" && k.as_str() != "running")
                    .map(|(_, n)| *n)
                    .sum();
                let mut text = format!("queued={queued} running={running_cnt} history={terminal}");
                if dead > 0 {
                    text.push_str(&format!(" dead={dead}"));
                }
                if queued > 100 {
                    text.push_str(" ⚠ backlog");
                }
                text
            }
            Err(_) => "queue error".to_string(),
        }
    } else {
        "no queue db".to_string()
    };
    format!("{svc_part}, {key_part}, {q_part}")
}

fn load_webhook_job(name: &str) -> Option<Map<String, Value>> {
    let job = jobs::load(name).ok()?;
    if job.get("name").and_then(Value::as_str) != Some(name) {
        return None;
    }
    if job
        .get("schedule")
        .and_then(Value::as_object)
        .and_then(|s| s.get("kind"))
        .and_then(Value::as_str)
        != Some("webhook")
    {
        return None;
    }
    Some(job)
}

struct ActiveTask {
    done: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

pub struct Dispatcher {
    queue: WebhookQueue,
    workers: usize,
    stopping: Arc<AtomicBool>,
    active: HashMap<String, ActiveTask>,
    runners: HashMap<String, Arc<Mutex<AcpRunner>>>,
    idle: Vec<(String, Instant)>,
}

impl Dispatcher {
    pub fn new(queue: WebhookQueue, workers: usize, stopping: Arc<AtomicBool>) -> Self {
        Self {
            queue,
            workers,
            stopping,
            active: HashMap::new(),
            runners: HashMap::new(),
            idle: Vec::new(),
        }
    }

    pub fn dispatch(&mut self) {
        let finished: Vec<String> = self
            .active
            .iter()
            .filter(|(_, t)| t.done.load(Ordering::SeqCst))
            .map(|(k, _)| k.clone())
            .collect();
        for name in finished {
            if let Some(task) = self.active.remove(&name) {
                let _ = task.handle.join();
                self.idle.retain(|(n, _)| n != &name);
                self.idle.push((name, Instant::now()));
            }
        }

        let expired: Vec<String> = self
            .idle
            .iter()
            .filter(|(_, since)| since.elapsed() > Duration::from_secs(300))
            .map(|(n, _)| n.clone())
            .collect();
        for name in expired {
            self.evict(&name);
        }

        let Ok(pending) = self.queue.pending_jobs() else {
            return;
        };
        for name in pending {
            if self.active.len() >= self.workers || self.stopping.load(Ordering::SeqCst) {
                break;
            }
            if self.active.contains_key(&name) {
                continue;
            }
            let job_opt = load_webhook_job(&name);
            let is_acp_job = job_opt
                .as_ref()
                .and_then(|j| j.get("agent"))
                .and_then(Value::as_str)
                .and_then(|a| agents::load(a).ok())
                .and_then(|ag| {
                    ag.get("protocol")
                        .and_then(Value::as_str)
                        .map(|p| p == "acp")
                })
                .unwrap_or(false);
            if let Some(ref job) = job_opt {
                if !job.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
                    continue;
                }
                if core::is_locked(&format!("job-{name}"), jobs::lock_stale_seconds(job)) {
                    continue;
                }
            }
            let runner = if is_acp_job {
                if !self.runners.contains_key(&name) {
                    if self.runners.len() >= self.workers {
                        if let Some((oldest, _)) = self.idle.first().cloned() {
                            self.evict(&oldest);
                        }
                    }
                    let state = core::home()
                        .join("internal")
                        .join("webhook")
                        .join(format!("{name}.json"));
                    let legacy_state = core::home()
                        .join("state")
                        .join("webhook")
                        .join(format!("{name}.json"));
                    if !state.exists() && legacy_state.is_file() {
                        if let Some(val) = core::read_json(&legacy_state) {
                            let _ = core::write_json(&state, &val);
                        }
                    }
                    self.runners.insert(
                        name.clone(),
                        Arc::new(Mutex::new(AcpRunner::new(Some(state)))),
                    );
                }
                self.idle.retain(|(n, _)| n != &name);
                self.runners.get(&name).cloned()
            } else {
                None
            };

            let queue = self.queue.clone();
            let stopping = self.stopping.clone();
            let job_name = name.clone();
            let done = Arc::new(AtomicBool::new(false));
            let done_flag = done.clone();
            let handle = thread::spawn(move || {
                deliver_job(&queue, &job_name, runner.as_ref(), &stopping);
                done_flag.store(true, Ordering::SeqCst);
            });
            self.active.insert(name, ActiveTask { done, handle });
        }
    }

    fn evict(&mut self, name: &str) {
        self.idle.retain(|(n, _)| n != name);
        if let Some(runner) = self.runners.remove(name) {
            if let Ok(mut guard) = runner.lock() {
                guard.close();
            }
        }
    }

    pub fn close(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        let active_names: Vec<String> = self.active.keys().cloned().collect();
        for name in active_names {
            if let Some(task) = self.active.remove(&name) {
                let _ = task.handle.join();
            }
        }
        for (_, runner) in self.runners.drain() {
            if let Ok(mut guard) = runner.lock() {
                guard.close();
            }
        }
        self.idle.clear();
    }
}

fn deliver_job(
    queue: &WebhookQueue,
    name: &str,
    runner: Option<&Arc<Mutex<AcpRunner>>>,
    stopping: &Arc<AtomicBool>,
) {
    let job_opt = load_webhook_job(name);
    if let Some(ref job) = job_opt {
        if !job.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            return;
        }
    }
    let policy = job_opt
        .as_ref()
        .and_then(|j| j.get("after_agent"))
        .and_then(Value::as_str)
        .unwrap_or("queue")
        .to_string();
    let Ok((events, watermark)) =
        queue.claim_for_policy(name, policy != "queue", policy == "replace")
    else {
        return;
    };
    if events.is_empty() {
        return;
    }
    let ids: Vec<String> = events
        .iter()
        .filter_map(|e| e.get("id").and_then(Value::as_str).map(ToString::to_string))
        .collect();

    let Some(job) = job_opt else {
        let _ = queue.fail_dead(
            name,
            &ids,
            "invalid",
            None,
            "webhook job definition missing or invalid",
        );
        core::emit_alert(
            "webhook_failed",
            json!({
                "job": name,
                "error": "invalid_job",
            }),
        );
        return;
    };

    let webhook_max_retries = job
        .get("webhook_max_retries")
        .and_then(Value::as_i64)
        .unwrap_or(2)
        .clamp(0, 10) as u32;
    let webhook_retry_backoff_s = job
        .get("webhook_retry_backoff_s")
        .and_then(Value::as_f64)
        .unwrap_or(30.0)
        .clamp(0.0, 3600.0);
    let webhook_retry_jitter_s = job
        .get("webhook_retry_jitter_s")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 3600.0);
    let retry_policy = RetryPolicy {
        auto_retries: webhook_max_retries,
        backoff_s: webhook_retry_backoff_s,
        jitter_s: webhook_retry_jitter_s,
    };
    let failed_policy = Arc::new(AtomicBool::new(false));
    let failed_policy_inner = failed_policy.clone();

    let execute = |agent: &Map<String, Value>,
                   prompt: &str,
                   values: &HashMap<String, String>,
                   timeout_s: Option<f64>|
     -> Map<String, Value> {
        let is_acp = agent.get("protocol").and_then(Value::as_str) == Some("acp");
        if is_acp {
            let interrupt_fn = || -> Option<String> {
                if stopping.load(Ordering::SeqCst) {
                    return Some("interrupted".to_string());
                }
                if policy == "replace" && queue.latest_pending(name).unwrap_or(0) > watermark {
                    return Some("replaced".to_string());
                }
                None
            };
            if let Some(runner_arc) = runner {
                if let Ok(mut guard) = runner_arc.lock() {
                    return guard.call(agent, prompt, Some(values), timeout_s, Some(&interrupt_fn));
                }
                return json!({"status": "error", "exit": 1, "ms": 0, "stdout": "", "stderr": "runner poisoned"})
                    .as_object()
                    .cloned()
                    .unwrap();
            }
            let mut ephemeral = AcpRunner::new(None);
            return ephemeral.call(agent, prompt, Some(values), timeout_s, Some(&interrupt_fn));
        }
        if policy == "replace" {
            failed_policy_inner.store(true, Ordering::SeqCst);
            return json!({
                "status": "error",
                "exit": 1,
                "ms": 0,
                "stdout": "",
                "stderr": "replace requires an ACP agent",
                "protocol": "cli",
            })
            .as_object()
            .cloned()
            .unwrap();
        }
        agents::spawn(agent, prompt, Some(values), timeout_s)
    };

    match jobs::run_job_locked(&job, false, None, Some(&events), Some(&execute)) {
        Ok(None) => {
            let _ = queue.release(name, &ids);
        }
        Ok(Some(record)) => {
            if failed_policy.load(Ordering::SeqCst) {
                let became_dead = queue
                    .fail_event(
                        name,
                        &ids,
                        "error",
                        None,
                        "replace requires an ACP agent",
                        retry_policy,
                    )
                    .unwrap_or(false);
                if became_dead {
                    core::emit_alert(
                        "webhook_failed",
                        json!({
                            "job": name,
                            "error": "ValueError",
                        }),
                    );
                }
                jobs::auto_prune_runs(Some(name));
                return;
            }
            let st = record
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("error");
            let rid = record.get("run_id").and_then(Value::as_str);
            if st == "interrupted" {
                let _ = queue.release(name, &ids);
            } else if matches!(st, "error" | "timeout") {
                let detail = record
                    .get("stderr_tail")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(st);
                let became_dead = queue
                    .fail_event(name, &ids, st, rid, detail, retry_policy)
                    .unwrap_or(false);
                if became_dead {
                    core::emit_alert(
                        "webhook_failed",
                        json!({
                            "job": name,
                            "run_id": rid,
                            "status": st,
                            "error": core::truncate_head_chars(detail, 200),
                        }),
                    );
                }
            } else {
                let _ = queue.finish(name, &ids, st, rid);
            }
            jobs::auto_prune_runs(Some(name));
        }
        Err(_) => {
            let became_dead = queue
                .fail_event(name, &ids, "error", None, "RuntimeError", retry_policy)
                .unwrap_or(false);
            if became_dead {
                core::emit_alert(
                    "webhook_failed",
                    json!({
                        "job": name,
                        "error": "RuntimeError",
                    }),
                );
            }
            jobs::auto_prune_runs(Some(name));
        }
    }
}

fn load_startup_secret(secret_file: Option<&str>) -> Result<Option<Vec<u8>>, String> {
    if let Some(sf) = secret_file.filter(|s| !s.is_empty()) {
        return read_key(Path::new(sf)).map(Some);
    }
    let global_path = key_path(None)?;
    if fs::symlink_metadata(&global_path).is_ok() {
        return read_key(&global_path).map(Some);
    }
    let secrets_dir = core::home().join("secrets");
    let mut per_job = Vec::new();
    if let Ok(entries) = fs::read_dir(&secrets_dir) {
        for e in entries.flatten() {
            let p = e.path();
            let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if fname.starts_with("webhook-") && fname.ends_with(".key") {
                per_job.push(p);
            }
        }
    }
    per_job.sort();
    if per_job.is_empty() {
        return read_key(&global_path).map(Some);
    }
    for path in per_job {
        read_key(&path)?;
    }
    Ok(None)
}

struct SignalGuard {
    old_int: libc::sigaction,
    old_term: libc::sigaction,
}

impl SignalGuard {
    fn install() -> Self {
        SIGNAL_STOP.store(false, Ordering::SeqCst);
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handle_stop_signal as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = 0; // 不设置 SA_RESTART，使 poll 立即中断退出
            let mut old_int: libc::sigaction = std::mem::zeroed();
            let mut old_term: libc::sigaction = std::mem::zeroed();
            libc::sigaction(libc::SIGINT, &sa, &mut old_int);
            libc::sigaction(libc::SIGTERM, &sa, &mut old_term);
            Self { old_int, old_term }
        }
    }
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        unsafe {
            libc::sigaction(libc::SIGINT, &self.old_int, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &self.old_term, std::ptr::null_mut());
        }
    }
}

pub fn serve(port: i64, workers: i64, secret_file: Option<&str>) -> Result<(), String> {
    if !(0..=65535).contains(&port) || !(1..=32).contains(&workers) {
        return Err("expected --port 0..65535 and --workers 1..32".to_string());
    }
    let _ = core::ensure_dirs();
    let default_secret = load_startup_secret(secret_file)?;
    let explicit_secret_file = secret_file.is_some_and(|s| !s.is_empty());

    let lock_path = core::home().join("locks").join("webhook.serve");
    let lock_file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .map_err(|e| format!("cannot open webhook lock {}: {e}", lock_path.display()))?;
    unsafe {
        if libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 {
            return Err("webhook service already running for this home".to_string());
        }
    }

    let queue = open_queue()?;
    queue.recover().map_err(|e| e.to_string())?;

    let default_secret_arc = Arc::new(default_secret);
    let resolve_auth = Arc::new(move |name: &str| -> TargetAuth {
        let Some(job) = load_webhook_job(name) else {
            return ("okron".to_string(), (*default_secret_arc).clone(), false);
        };
        let source = job
            .get("webhook_source")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("okron")
            .to_string();
        let enabled = job.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        if explicit_secret_file {
            return (source, (*default_secret_arc).clone(), enabled);
        }
        if let Ok(per_job_path) = key_path(Some(name)) {
            if fs::symlink_metadata(&per_job_path).is_ok() {
                return match read_key(&per_job_path) {
                    Ok(k) => (source, Some(k), enabled),
                    Err(err) => {
                        core::append_log(json!({
                            "kind": "alert",
                            "code": "webhook_key_invalid",
                            "job": name,
                            "error": err,
                        }));
                        (source, None, false)
                    }
                };
            }
        }
        (source, (*default_secret_arc).clone(), enabled)
    });

    let resolve_filter = Arc::new(move |name: &str| -> Option<Value> {
        load_webhook_job(name).and_then(|job| job.get("webhook_filter").cloned())
    });
    let resolve_spec =
        Arc::new(|name: &str| -> Option<Map<String, Value>> { load_webhook_job(name) });

    let server = WebhookHttpServer::bind(
        ("127.0.0.1", port as u16),
        queue.clone(),
        resolve_auth,
        resolve_spec,
        resolve_filter,
    )?;
    let stopping = Arc::new(AtomicBool::new(false));
    let mut dispatcher = Dispatcher::new(queue, workers as usize, stopping.clone());
    let _sig_guard = SignalGuard::install();

    println!(
        "okron webhook listening on http://127.0.0.1:{}",
        server.port()
    );
    let _ = std::io::Write::flush(&mut std::io::stdout());

    while !stopping.load(Ordering::SeqCst) {
        if SIGNAL_STOP.load(Ordering::SeqCst) {
            stopping.store(true, Ordering::SeqCst);
            break;
        }
        dispatcher.dispatch();
        server.poll_once(40);
        if SIGNAL_STOP.load(Ordering::SeqCst) {
            stopping.store(true, Ordering::SeqCst);
            break;
        }
    }

    dispatcher.close();
    unsafe {
        let _ = libc::flock(lock_file.as_raw_fd(), libc::LOCK_UN);
    }
    Ok(())
}
