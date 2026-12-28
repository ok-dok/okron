//! 宿主无关的基础设施：单一 `OKRON_*` 命名空间、状态目录、原子写、跨进程锁、流式审计日志与 Cron 解析。

use chrono::{DateTime, Datelike, Local, NaiveDateTime, TimeZone, Timelike};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static HOME_OVERRIDE: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
static THREAD_LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
static HELD_LOCKS: OnceLock<Mutex<HashMap<PathBuf, File>>> = OnceLock::new();

fn normalize_home(path: PathBuf) -> PathBuf {
    let expanded = expand_tilde(&path);
    if expanded.is_absolute() {
        expanded
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(expanded)
    }
}

pub fn set_home_override(path: Option<PathBuf>) {
    let lock = HOME_OVERRIDE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        let normalized = path.map(normalize_home);
        if let Some(ref p) = normalized {
            let s = p.to_string_lossy().to_string();
            // SAFETY: set once at CLI startup on main thread before worker threads spawn.
            env::set_var("OKRON_HOME", &s);
        }
        *guard = normalized;
    }
}

pub fn user_home_dir() -> PathBuf {
    if let Some(h) = env::var_os("HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    PathBuf::from(".")
}

/// 读取环境变量（仅认单一 `OKRON_*` 命名空间）。
pub fn env_value(name: &str) -> Option<String> {
    env::var(name).ok()
}

pub fn env_value_or(name: &str, default: &str) -> String {
    env_value(name).unwrap_or_else(|| default.to_string())
}

pub fn env_int(name: &str, default: i64) -> i64 {
    env_value(name)
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(default)
}

pub fn env_float(name: &str, default: f64) -> f64 {
    env_value(name)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .unwrap_or(default)
}

/// 状态目录：`--home` → `OKRON_HOME` → `~/.okron`。
pub fn home() -> PathBuf {
    if let Some(lock) = HOME_OVERRIDE.get() {
        if let Ok(guard) = lock.lock() {
            if let Some(ref p) = *guard {
                return p.clone();
            }
        }
    }
    if let Some(explicit) = env_value("OKRON_HOME") {
        if !explicit.is_empty() {
            return normalize_home(PathBuf::from(explicit));
        }
    }
    user_home_dir().join(".okron")
}

pub fn expand_tilde(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s == "~" {
        return user_home_dir();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return user_home_dir().join(rest);
    }
    path.to_path_buf()
}

/// 门控搜索路径：`OKRON_GATE_DIRS` → `$OKRON_HOME/gates` → `<可执行文件同级或仓库>/gates`，按真实路径去重。
pub fn gate_dirs() -> Vec<PathBuf> {
    let mut raw: Vec<PathBuf> = Vec::new();
    if let Some(extra) = env_value("OKRON_GATE_DIRS") {
        for part in env::split_paths(&extra) {
            if !part.as_os_str().is_empty() {
                raw.push(part);
            }
        }
    }
    raw.push(home().join("gates"));
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            let sibling = parent.join("gates");
            if sibling.exists() {
                raw.push(sibling);
            }
            let share = parent.join("../share/okron/gates");
            if share.exists() {
                raw.push(share);
            }
        }
    }

    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for p in raw {
        let expanded = expand_tilde(&p);
        let key = fs::canonicalize(&expanded).unwrap_or_else(|_| {
            if expanded.is_absolute() {
                expanded.clone()
            } else {
                env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(&expanded)
            }
        });
        if seen.insert(key) {
            unique.push(p);
        }
    }
    unique
}

pub fn on_error_policy() -> String {
    env_value("OKRON_ON_ERROR")
        .unwrap_or_else(|| "open".to_string())
        .trim()
        .to_lowercase()
}

pub fn ensure_dirs() -> std::io::Result<()> {
    let root = home();
    fs::create_dir_all(&root)?;
    let _ = fs::set_permissions(&root, fs::Permissions::from_mode(0o700));
    for sub in [
        "agents", "mcp", "jobs", "state", "internal", "runs", "locks", "gates", "secrets",
    ] {
        let dir = root.join(sub);
        fs::create_dir_all(&dir)?;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let sentinel = root.join("internal").join(".sentinel");
    if fs::symlink_metadata(&sentinel).is_err() {
        if let Ok(mut f) = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&sentinel)
        {
            let _ = f.write_all(b"okron\n");
        }
    }
    Ok(())
}

pub fn now_epoch_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

// ------------------------------------------------------------------ 运维配置与统一告警

pub fn config_path() -> PathBuf {
    home().join("config.json")
}

pub fn config_load() -> Map<String, Value> {
    match read_json(&config_path()) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn normalize_config_value(key: &str, raw: &str) -> Result<Value, String> {
    match key {
        "alert_command" => {
            let value = raw.trim();
            if value.is_empty() {
                return Err(
                    "alert_command cannot be empty (use `okron config unset alert_command`)"
                        .to_string(),
                );
            }
            if value.len() > 4096 {
                return Err("alert_command is too long (max 4096 bytes)".to_string());
            }
            Ok(Value::String(value.to_string()))
        }
        "gate_sandbox" | "hook_sandbox" => {
            let value = raw.trim().to_ascii_lowercase();
            match value.as_str() {
                "off" | "disabled" | "none" | "auto" | "sandbox-exec" | "sandbox_exec" | "bwrap"
                | "bubblewrap" => {
                    let canonical = match value.as_str() {
                        "sandbox_exec" => "sandbox-exec",
                        "bubblewrap" => "bwrap",
                        "disabled" | "none" => "off",
                        _ => value.as_str(),
                    };
                    Ok(Value::String(canonical.to_string()))
                }
                _ => Err(format!(
                    "invalid {key} {value:?} (supported: off, auto, sandbox-exec, bwrap)"
                )),
            }
        }
        "broker_socket" => {
            let value = raw.trim();
            if value.is_empty() {
                return Err(
                    "broker_socket cannot be empty (use `okron config unset broker_socket`)"
                        .to_string(),
                );
            }
            if value.len() > 4096 {
                return Err("broker_socket must be <= 4096 bytes".to_string());
            }
            Ok(Value::String(value.to_string()))
        }
        "sampling_command" => {
            let value = raw.trim();
            if value.is_empty() {
                return Err(
                    "sampling_command cannot be empty (use `okron config unset sampling_command`)"
                        .to_string(),
                );
            }
            if value.len() > 4096 {
                return Err("sampling_command is too long (max 4096 bytes)".to_string());
            }
            Ok(Value::String(value.to_string()))
        }
        "runs_keep" => {
            let n: i64 = raw
                .trim()
                .parse()
                .map_err(|_| "runs_keep must be a non-negative integer".to_string())?;
            if !(0..=1_000_000).contains(&n) {
                return Err("runs_keep must be between 0 and 1000000".to_string());
            }
            Ok(json!(n))
        }
        "runs_max_age_days" => {
            let n: i64 = raw
                .trim()
                .parse()
                .map_err(|_| "runs_max_age_days must be a non-negative integer".to_string())?;
            if !(0..=3650).contains(&n) {
                return Err("runs_max_age_days must be between 0 and 3650".to_string());
            }
            Ok(json!(n))
        }
        _ => Err(format!(
            "unknown config key {key:?} (supported: alert_command, runs_keep, runs_max_age_days, sampling_command, broker_socket, gate_sandbox, hook_sandbox)"
        )),
    }
}

pub fn config_set(key: &str, raw: &str) -> Result<Map<String, Value>, String> {
    let _ = ensure_dirs();
    let value = normalize_config_value(key, raw)?;
    let mut map = config_load();
    map.insert(key.to_string(), value);
    write_json(&config_path(), &map)
        .map_err(|e| format!("cannot write {}: {e}", config_path().display()))?;
    Ok(map)
}

pub fn config_unset(key: &str) -> Result<Map<String, Value>, String> {
    if !matches!(
        key,
        "alert_command"
            | "runs_keep"
            | "runs_max_age_days"
            | "sampling_command"
            | "broker_socket"
            | "gate_sandbox"
            | "hook_sandbox"
    ) {
        return Err(format!(
            "unknown config key {key:?} (supported: alert_command, runs_keep, runs_max_age_days, sampling_command, broker_socket, gate_sandbox, hook_sandbox)"
        ));
    }
    let mut map = config_load();
    map.remove(key);
    if config_path().exists() {
        write_json(&config_path(), &map)
            .map_err(|e| format!("cannot write {}: {e}", config_path().display()))?;
    }
    Ok(map)
}

pub fn runs_keep() -> usize {
    if let Some(raw) = env_value("OKRON_RUNS_KEEP") {
        if let Ok(n) = raw.trim().parse::<i64>() {
            if n >= 0 {
                return n as usize;
            }
        }
    }
    config_load()
        .get("runs_keep")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .map(|n| n as usize)
        .unwrap_or(200)
}

pub fn runs_max_age_days() -> u64 {
    if let Some(raw) = env_value("OKRON_RUNS_MAX_AGE_DAYS") {
        if let Ok(n) = raw.trim().parse::<i64>() {
            if n >= 0 {
                return n as u64;
            }
        }
    }
    config_load()
        .get("runs_max_age_days")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .map(|n| n as u64)
        .unwrap_or(0)
}

pub fn alert_command() -> Option<String> {
    if std::env::var_os("OKRON_IN_ALERT_HOOK").is_some() {
        // 防止告警钩子内部再次触发 okron 告警形成递归调用。
        return None;
    }
    if let Some(raw) = env_value("OKRON_ALERT_COMMAND") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    config_load()
        .get("alert_command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub fn broker_socket() -> Option<PathBuf> {
    let raw = if let Some(v) = env_value("OKRON_BROKER_SOCKET") {
        if !v.trim().is_empty() {
            Some(v)
        } else {
            None
        }
    } else {
        config_load()
            .get("broker_socket")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    }?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(expand_tilde(Path::new(trimmed)))
}

pub fn sampling_command() -> Option<String> {
    if let Some(raw) = env_value("OKRON_HUB_SAMPLING_COMMAND") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    config_load()
        .get("sampling_command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub fn run_hook_command(
    command: &str,
    payload: &str,
    extra_env: Option<(&str, &str)>,
    timeout_s: f64,
) {
    let mut cmd = match crate::sandbox::hook_command("/bin/sh", &["-c", command]) {
        Ok(cmd) => cmd,
        Err(err) => {
            append_log(json!({
                "kind": "sandbox",
                "action": "hook_failed",
                "hook": "alert",
                "error": truncate_head_chars(&err, 200),
            }));
            return;
        }
    };
    cmd.env("OKRON_IN_ALERT_HOOK", "1");
    if let Some((k, v)) = extra_env {
        cmd.env(k, v);
    }
    let mut input = payload.as_bytes().to_vec();
    input.push(b'\n');
    let _ = crate::process::run_command(
        cmd,
        Some(input),
        Duration::from_secs_f64(timeout_s.max(0.1)),
        0,
        false,
        None,
    );
}

struct AlertJob {
    command: String,
    code: String,
    payload: String,
}

#[derive(Default)]
struct AlertInner {
    queue: VecDeque<AlertJob>,
    active: usize,
    dropped: u64,
}

struct AlertDispatcher {
    inner: Mutex<AlertInner>,
    cvar: Condvar,
}

const MAX_PENDING_ALERTS: usize = 64;

static ALERT_DISPATCHER: OnceLock<Arc<AlertDispatcher>> = OnceLock::new();

fn alert_dispatcher() -> &'static Arc<AlertDispatcher> {
    ALERT_DISPATCHER.get_or_init(|| {
        let dispatcher = Arc::new(AlertDispatcher {
            inner: Mutex::new(AlertInner::default()),
            cvar: Condvar::new(),
        });
        let worker = dispatcher.clone();
        let _ = std::thread::Builder::new()
            .name("okron-alert".to_string())
            .spawn(move || loop {
                let job = {
                    let Ok(mut state) = worker.inner.lock() else {
                        return;
                    };
                    while state.queue.is_empty() {
                        state = match worker.cvar.wait(state) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                    let job = state.queue.pop_front();
                    if job.is_some() {
                        state.active += 1;
                    }
                    job
                };
                if let Some(job) = job {
                    run_hook_command(
                        &job.command,
                        &job.payload,
                        Some(("OKRON_ALERT_CODE", &job.code)),
                        10.0,
                    );
                    if let Ok(mut state) = worker.inner.lock() {
                        state.active = state.active.saturating_sub(1);
                        if state.queue.is_empty() && state.active == 0 {
                            worker.cvar.notify_all();
                        }
                    }
                }
            });
        dispatcher
    })
}

/// 等待当前命令行过程中排队的告警钩子全部执行完成（最多等待 `timeout`）。
pub fn flush_alert_hooks(timeout: Duration) {
    let Some(dispatcher) = ALERT_DISPATCHER.get() else {
        return;
    };
    let Ok(mut state) = dispatcher.inner.lock() else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while (!state.queue.is_empty() || state.active > 0) && Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match dispatcher.cvar.wait_timeout(state, remaining) {
            Ok((g, _)) => state = g,
            Err(_) => return,
        }
    }
}

/// 统一告警入口：写入 `log.jsonl`（kind=alert）；配置 `alert_command` 时交给有界后台队列执行。
pub fn emit_alert(code: &str, fields: Value) {
    let mut row = fields.as_object().cloned().unwrap_or_default();
    row.insert("kind".to_string(), json!("alert"));
    row.insert("code".to_string(), json!(code));
    let payload = Value::Object(row);
    append_log(payload.clone());
    let Some(command) = alert_command() else {
        return;
    };
    let text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    let dispatcher = alert_dispatcher();
    let mut dropped = false;
    if let Ok(mut state) = dispatcher.inner.lock() {
        if state.queue.len() >= MAX_PENDING_ALERTS {
            state.queue.pop_front();
            state.dropped += 1;
            dropped = true;
        }
        state.queue.push_back(AlertJob {
            command,
            code: code.to_string(),
            payload: text,
        });
        dispatcher.cvar.notify_one();
    }
    if dropped {
        append_log(json!({
            "kind": "alert_hook",
            "action": "dropped",
            "code": code,
        }));
    }
}

pub fn iso(ts: Option<f64>) -> String {
    let Some(secs) = ts else {
        return String::new();
    };
    if secs <= 0.0 {
        return String::new();
    }
    let whole = secs.floor() as i64;
    let nanos = ((secs - secs.floor()) * 1e9) as u32;
    match Local.timestamp_opt(whole, nanos.min(999_999_999)).single() {
        Some(dt) => dt.format("%Y-%m-%dT%H:%M:%S%z").to_string(),
        None => String::new(),
    }
}

pub fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn load_definition(path: &Path) -> Result<Map<String, Value>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let val: Value = serde_json::from_str(&text).map_err(|e| format!("bad JSON: {e}"))?;
    match val {
        Value::Object(map) => Ok(map),
        other => Err(format!(
            "expected a JSON object, got {}",
            json_type_name(&other)
        )),
    }
}

pub fn json_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn defect_path(kind: &str, key: &str) -> PathBuf {
    static SAFE_RE: OnceLock<Regex> = OnceLock::new();
    let re = SAFE_RE.get_or_init(|| Regex::new(r"[^a-zA-Z0-9_.-]+").unwrap());
    let replaced = re.replace_all(key, "_");
    let safe: String = replaced.chars().take(80).collect();
    let name = if safe.is_empty() { "unknown" } else { &safe };
    home()
        .join("internal")
        .join("defects")
        .join(kind)
        .join(format!("{name}.json"))
}

pub fn note_problem(kind: &str, key: &str, problem: &str) {
    let path = defect_path(kind, key);
    if let Some(Value::Object(prev)) = read_json(&path) {
        if prev.get("problem").and_then(Value::as_str) == Some(problem) {
            return;
        }
    }
    emit_alert(
        &format!("{kind}_invalid"),
        json!({
            "name": key,
            "error": problem,
        }),
    );
    let _ = write_json(
        &path,
        &json!({
            "problem": problem,
            "at": now_epoch_f64(),
        }),
    );
}

pub fn clear_problem(kind: &str, key: &str) {
    let path = defect_path(kind, key);
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_file() {
            let _ = fs::remove_file(&path);
        }
    }
}

pub fn write_json<T: Serialize + ?Sized>(path: &Path, obj: &T) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(obj)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_text_atomic(path, &text, 0o600)
}

pub fn write_text_atomic(path: &Path, text: &str, mode: u32) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let mut rnd = [0u8; 6];
    let _ = getrandom::getrandom(&mut rnd);
    let suffix = hex::encode(rnd);
    let tmp_path = parent.join(format!(".{base_name}.{}.{suffix}.tmp", std::process::id()));

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp_path)?;
    if let Err(err) = file
        .write_all(text.as_bytes())
        .and_then(|_| fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode)))
        .and_then(|_| fs::rename(&tmp_path, path))
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

pub fn normalize_args(values: &[String]) -> Vec<String> {
    if values.len() == 1 && values[0].trim_start().starts_with('[') {
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&values[0]) {
            return arr
                .into_iter()
                .map(|v| match v {
                    Value::String(s) => s,
                    other => other.to_string(),
                })
                .collect();
        }
    }
    values.to_vec()
}

// ------------------------------------------------------------------ 进程内 + 跨进程锁

pub struct FileLockGuard {
    _file: Option<File>,
    _thread_guard: std::sync::MutexGuard<'static, ()>,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        if let Some(ref f) = self._file {
            unsafe {
                libc::flock(f.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

fn get_thread_mutex(name: &str) -> &'static Mutex<()> {
    let reg = THREAD_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = reg.lock().unwrap_or_else(|e| e.into_inner());
    let arc = map
        .entry(name.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    // Leak one static reference per distinct lock key (bounded small set of gate/job names).
    let ptr = Arc::as_ptr(&arc);
    // Keep the Arc alive inside THREAD_LOCKS map forever; dereferencing ptr is valid for program lifetime.
    unsafe { &*ptr }
}

pub fn file_lock(name: &str) -> FileLockGuard {
    let mutex = get_thread_mutex(name);
    let thread_guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let lock_path = home()
        .join("internal")
        .join("locks")
        .join(format!("{name}.lock"));
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .ok();
    if let Some(ref f) = file {
        unsafe {
            libc::flock(f.as_raw_fd(), libc::LOCK_EX);
        }
    }
    FileLockGuard {
        _file: file,
        _thread_guard: thread_guard,
    }
}

/// RAII 独占文件锁（`O_NOFOLLOW`、`0o600`、inode 校验，析构时先删路径再释放锁）。
pub struct ExclusiveFlock {
    path: PathBuf,
    file: Option<File>,
}

impl ExclusiveFlock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ExclusiveFlock {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = fs::remove_file(&self.path);
            drop(file);
        }
    }
}

/// 在指定路径获取非阻塞独占 `flock`；已被持有或打开失败时返回 `None`。
pub fn acquire_lock_at(path: &Path) -> Option<ExclusiveFlock> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut probe_retries = 0u8;
    for _ in 0..16 {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .ok()?;
        let fd = file.as_raw_fd();
        let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == std::io::ErrorKind::WouldBlock && probe_retries < 3 {
                probe_retries += 1;
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            return None;
        }
        let same_inode = match (file.metadata(), fs::metadata(path)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        };
        if !same_inode {
            unsafe {
                libc::flock(fd, libc::LOCK_UN);
            }
            continue;
        }
        let _ = file.set_len(0);
        let _ = write!(
            file,
            "{} {}",
            std::process::id(),
            iso(Some(now_epoch_f64()))
        );
        return Some(ExclusiveFlock {
            path: path.to_path_buf(),
            file: Some(file),
        });
    }
    None
}

/// 以非阻塞共享 `flock` 探测指定锁文件是否被其他进程持有。
pub fn is_locked_at(path: &Path) -> bool {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    else {
        return false;
    };
    let fd = file.as_raw_fd();
    let rc = unsafe { libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) };
    if rc == 0 {
        unsafe {
            libc::flock(fd, libc::LOCK_UN);
        }
        false
    } else {
        std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
    }
}

/// 单任务单飞锁：持有进程内 `flock` 文件描述符，进程退出/崩溃时由内核自动释放。
pub fn acquire_lock(name: &str) -> Option<PathBuf> {
    let path = home().join("locks").join(format!("{name}.lock"));
    let held = HELD_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    if held.lock().map(|g| g.contains_key(&path)).unwrap_or(false) {
        return None;
    }
    let mut flock = acquire_lock_at(&path)?;
    let file = flock.file.take()?;
    // 防止 Drop 删除刚获取的锁文件；所有权移交给 HELD_LOCKS。
    std::mem::forget(flock);
    if let Ok(mut guard) = held.lock() {
        if guard.contains_key(&path) {
            drop(file);
            return None;
        }
        guard.insert(path.clone(), file);
        return Some(path);
    }
    drop(file);
    None
}

pub fn is_locked(name: &str) -> bool {
    let path = home().join("locks").join(format!("{name}.lock"));
    if let Some(held) = HELD_LOCKS.get() {
        if held.lock().map(|g| g.contains_key(&path)).unwrap_or(false) {
            return true;
        }
    }
    is_locked_at(&path)
}

pub fn release_lock(path: Option<&Path>) {
    let Some(p) = path else { return };
    let held = HELD_LOCKS
        .get()
        .and_then(|m| m.lock().ok().and_then(|mut g| g.remove(p)));
    if let Some(file) = held {
        // 仍持有 flock 时删除路径；随后 drop(file) 释放锁，等待者会重新创建/校验 inode。
        let _ = fs::remove_file(p);
        drop(file);
    }
}

// ------------------------------------------------------------------ 审计日志、流式读取与单调轮转

/// 按从旧到新顺序返回活跃审计日志文件（`log.jsonl.<keep>` ... `log.jsonl.1`, `log.jsonl`）。
pub fn log_files(home_dir: &Path) -> Vec<PathBuf> {
    let backups = env_int("OKRON_LOG_BACKUPS", 3).max(0);
    let mut files = Vec::new();
    for i in (1..=backups).rev() {
        let p = home_dir.join(format!("log.jsonl.{i}"));
        if p.is_file() {
            files.push(p);
        }
    }
    let main = home_dir.join("log.jsonl");
    if main.is_file() {
        files.push(main);
    }
    files
}

fn scan_single_log_file<F>(path: &Path, visit: &mut F)
where
    F: FnMut(Value),
{
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    else {
        return;
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(val @ Value::Object(_)) = serde_json::from_str::<Value>(trimmed) {
                    visit(val);
                }
            }
        }
    }
}

/// 单遍流式扫描所有活跃审计日志文件（按旧到新顺序）。
pub fn scan_log_rows<F>(home_dir: &Path, mut visit: F)
where
    F: FnMut(Value),
{
    for path in log_files(home_dir) {
        scan_single_log_file(&path, &mut visit);
    }
}

/// 将单条日志行映射到单调 Prometheus 计数器名（供 `rotate_log` 与 `metrics` 共用）。
pub fn metric_counter_key(row: &Value) -> Option<&'static str> {
    let kind = row.get("kind").and_then(Value::as_str)?;
    if kind == "alert" {
        return match row.get("code").and_then(Value::as_str) {
            Some("webhook_failed") => Some("okron_webhook_failures_total"),
            Some("mcp_required_unavailable") => Some("okron_mcp_required_unavailable_total"),
            _ => None,
        };
    }
    let action = row.get("action").and_then(Value::as_str)?;
    match (kind, action) {
        ("alert_hook", "dropped") => Some("okron_alert_hook_dropped_total"),
        ("oauth", "refresh_failed") => Some("okron_oauth_refresh_failures_total"),
        ("hub", "upstream_failed") => Some("okron_mcp_upstream_failures_total"),
        ("hub", "upstream_reconnected") => Some("okron_mcp_upstream_reconnects_total"),
        ("hub", "upstream_reconnect_failed") => Some("okron_mcp_upstream_reconnect_failures_total"),
        ("webhook", "rate_limited") => Some("okron_webhook_rate_limited_total"),
        ("oauth", "discovered") => Some("okron_oauth_discoveries_total"),
        ("oauth", "discovery_failed") => Some("okron_oauth_discovery_failures_total"),
        ("broker", "http_mcp") => match row.get("ok").and_then(Value::as_bool) {
            Some(true) => Some("okron_broker_http_mcp_requests_total"),
            Some(false) => Some("okron_broker_http_mcp_failures_total"),
            None => None,
        },
        ("broker", "stdio_mcp") => match row.get("ok").and_then(Value::as_bool) {
            Some(true) => Some("okron_broker_stdio_mcp_requests_total"),
            Some(false) => Some("okron_broker_stdio_mcp_failures_total"),
            None => None,
        },
        ("hub", "sampling") => match row.get("ok").and_then(Value::as_bool) {
            Some(true) => Some("okron_mcp_sampling_requests_total"),
            Some(false) => Some("okron_mcp_sampling_failures_total"),
            None => None,
        },
        _ => None,
    }
}

fn retired_metrics_path() -> PathBuf {
    home().join("internal").join("metrics_retired.json")
}

pub fn load_retired_metric_counters() -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    if let Some(Value::Object(map)) = read_json(&retired_metrics_path()) {
        for (k, v) in map {
            if let Some(n) = v.as_u64() {
                out.insert(k, n);
            }
        }
    }
    out
}

fn retire_log_metrics(path: &Path) {
    let mut delta = BTreeMap::<String, u64>::new();
    scan_single_log_file(path, &mut |row| {
        if let Some(key) = metric_counter_key(&row) {
            *delta.entry(key.to_string()).or_insert(0) += 1;
        }
    });
    if delta.is_empty() {
        return;
    }
    let mut totals = load_retired_metric_counters();
    for (k, v) in delta {
        *totals.entry(k).or_insert(0) += v;
    }
    let _ = write_json(&retired_metrics_path(), &totals);
}

pub fn append_log(mut row: Value) {
    let path = home().join("log.jsonl");
    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    if let Some(obj) = row.as_object_mut() {
        obj.entry("ts")
            .or_insert_with(|| Value::String(iso(Some(now_epoch_f64()))));
    }
    let Ok(serialized) = serde_json::to_string(&row) else {
        return;
    };
    let line = format!("{serialized}\n");
    let _guard = get_thread_mutex("log")
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for _ in 0..4 {
        let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        else {
            return;
        };
        let fd = f.as_raw_fd();
        unsafe {
            libc::flock(fd, libc::LOCK_EX);
        }
        let same_inode = match (f.metadata(), fs::symlink_metadata(&path)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        };
        if !same_inode {
            unsafe {
                libc::flock(fd, libc::LOCK_UN);
            }
            continue;
        }
        if rotate_log(&path) {
            unsafe {
                libc::flock(fd, libc::LOCK_UN);
            }
            continue;
        }
        let _ = f.write_all(line.as_bytes());
        unsafe {
            libc::flock(fd, libc::LOCK_UN);
        }
        return;
    }
}

fn rotate_log(path: &Path) -> bool {
    let max_bytes = env_int("OKRON_LOG_MAX_BYTES", 5 * 1024 * 1024);
    let keep = env_int("OKRON_LOG_BACKUPS", 3).max(0);
    if max_bytes <= 0 || keep == 0 {
        return false;
    }
    let size = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() => m.len() as i64,
        _ => return false,
    };
    if size < max_bytes {
        return false;
    }
    // 先将当前文件移至临时名；Linux bwrap 单文件 bind mount 下若返回 EBUSY，则保持现有备份原样。
    let staging = path.with_file_name(format!(".log.jsonl.rotate.{}.tmp", std::process::id()));
    if fs::rename(path, &staging).is_err() {
        return false;
    }
    let oldest = path.with_file_name(format!("log.jsonl.{keep}"));
    if fs::symlink_metadata(&oldest).is_ok_and(|m| m.file_type().is_file()) {
        retire_log_metrics(&oldest);
    }
    for i in (1..keep).rev() {
        let src = path.with_file_name(format!("log.jsonl.{i}"));
        if fs::symlink_metadata(&src).is_ok() {
            let dst = path.with_file_name(format!("log.jsonl.{}", i + 1));
            let _ = fs::rename(src, dst);
        }
    }
    let first = path.with_file_name("log.jsonl.1");
    if fs::rename(&staging, &first).is_err() {
        let _ = fs::rename(&staging, path);
        return false;
    }
    true
}

// ------------------------------------------------------------------ 写操作标记

fn writes_path(run_id: &str) -> PathBuf {
    home()
        .join("internal")
        .join("writes")
        .join(format!("{run_id}.jsonl"))
}

pub fn mark_write(run_id: Option<&str>, tool: &str) {
    let Some(rid) = run_id else { return };
    if rid.is_empty() {
        return;
    }
    let path = writes_path(rid);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    let line = json!({
        "ts": iso(Some(now_epoch_f64())),
        "tool": tool,
    });
    if let Ok(mut fh) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
    {
        let _ = writeln!(fh, "{line}");
    }
}

pub fn take_writes(run_id: Option<&str>) -> usize {
    let Some(rid) = run_id else { return 0 };
    if rid.is_empty() {
        return 0;
    }
    let path = writes_path(rid);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_file_name(format!(".{rid}.jsonl.{}.{nanos}.tmp", std::process::id()));
    if fs::rename(&path, &tmp).is_err() {
        return 0;
    }
    let count = fs::read_to_string(&tmp)
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);
    let _ = fs::remove_file(&tmp);
    count
}

// ------------------------------------------------------------------ Cron 与 Schedule

#[derive(Debug, Clone)]
pub struct ParsedCron {
    pub minutes: BTreeSet<u32>,
    pub hours: BTreeSet<u32>,
    pub doms: BTreeSet<u32>,
    pub months: BTreeSet<u32>,
    pub dows: BTreeSet<u32>,
    pub dom_restricted: bool,
    pub dow_restricted: bool,
}

fn parse_cron_field(text: &str, lo: u32, hi: u32) -> Result<BTreeSet<u32>, String> {
    let mut values = BTreeSet::new();
    for raw_part in text.split(',') {
        let part = raw_part.trim();
        if part.is_empty() {
            return Err("empty cron field".to_string());
        }
        let (range_part, step) = if let Some((lhs, step_s)) = part.split_once('/') {
            let s: i32 = step_s
                .parse()
                .map_err(|_| format!("invalid step {step_s:?}"))?;
            if s <= 0 {
                return Err("bad step".to_string());
            }
            (lhs, s as u32)
        } else {
            (part, 1u32)
        };

        let (start, end) = if range_part == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let sa: u32 = a.parse().map_err(|_| format!("bad number {a:?}"))?;
            let sb: u32 = b.parse().map_err(|_| format!("bad number {b:?}"))?;
            (sa, sb)
        } else {
            let v: u32 = range_part
                .parse()
                .map_err(|_| format!("bad number {range_part:?}"))?;
            (v, v)
        };

        if start < lo || end > hi || start > end {
            return Err(format!("out of range: {range_part}"));
        }
        let mut cur = start;
        while cur <= end {
            values.insert(cur);
            cur += step;
        }
    }
    Ok(values)
}

pub fn parse_cron(expr: &str) -> Result<ParsedCron, String> {
    let expanded = match expr.trim() {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        other => other,
    };
    let fields: Vec<&str> = expanded.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "need 5 cron fields or a macro (@hourly/@daily/@weekly/@monthly/@yearly), got {}: {expr:?}",
            fields.len()
        ));
    }
    let raw_dows = parse_cron_field(fields[4], 0, 7)?;
    let dows = raw_dows.into_iter().map(|d| d % 7).collect();
    Ok(ParsedCron {
        minutes: parse_cron_field(fields[0], 0, 59)?,
        hours: parse_cron_field(fields[1], 0, 23)?,
        doms: parse_cron_field(fields[2], 1, 31)?,
        months: parse_cron_field(fields[3], 1, 12)?,
        dows,
        dom_restricted: fields[2] != "*",
        dow_restricted: fields[4] != "*",
    })
}

fn cron_matches_dt<T: TimeZone>(parsed: &ParsedCron, dt: &DateTime<T>) -> bool {
    if !parsed.minutes.contains(&dt.minute())
        || !parsed.hours.contains(&dt.hour())
        || !parsed.months.contains(&dt.month())
    {
        return false;
    }
    let dom_ok = parsed.doms.contains(&dt.day());
    let cron_dow = dt.weekday().num_days_from_sunday(); // Sun=0 .. Sat=6
    let dow_ok = parsed.dows.contains(&cron_dow);
    if parsed.dom_restricted && parsed.dow_restricted {
        dom_ok || dow_ok
    } else {
        dom_ok && dow_ok
    }
}

pub fn cron_matches(parsed: &ParsedCron, dt: &DateTime<Local>) -> bool {
    cron_matches_dt(parsed, dt)
}

pub fn cron_matches_tz(parsed: &ParsedCron, dt: &DateTime<chrono_tz::Tz>) -> bool {
    cron_matches_dt(parsed, dt)
}

pub fn parse_timezone(name: &str) -> Result<chrono_tz::Tz, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_whitespace) {
        return Err(format!("invalid IANA timezone {name:?}"));
    }
    trimmed
        .parse::<chrono_tz::Tz>()
        .map_err(|_| format!("unknown IANA timezone {name:?}"))
}

/// 任务调度槽位（按任务时区计算到分钟）；用于 last_slot 去重。
pub fn schedule_slot(job: &Map<String, Value>, now: &DateTime<Local>) -> Result<String, String> {
    if let Some(tz_name) = job
        .get("timezone")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let tz = parse_timezone(tz_name)?;
        Ok(now.with_timezone(&tz).format("%Y-%m-%dT%H:%M").to_string())
    } else {
        Ok(now.format("%Y-%m-%dT%H:%M").to_string())
    }
}

pub fn parse_schedule(text: &str) -> Result<Value, String> {
    let trimmed = text.trim();
    if trimmed == "webhook" {
        return Ok(json!({"kind": "webhook", "raw": "webhook"}));
    }
    static INTERVAL_RE: OnceLock<Regex> = OnceLock::new();
    let re = INTERVAL_RE.get_or_init(|| Regex::new(r"^(?:every\s+)?(\d+)\s*([smh])$").unwrap());
    if let Some(caps) = re.captures(trimmed) {
        let n: i64 = caps[1]
            .parse()
            .map_err(|_| format!("invalid interval number in {trimmed:?}"))?;
        if n < 1 {
            return Err(format!("interval must be at least 1 unit in {trimmed:?}"));
        }
        let mult: i64 = match &caps[2] {
            "s" => 1,
            "m" => 60,
            "h" => 3600,
            _ => 60,
        };
        let seconds = n
            .checked_mul(mult)
            .ok_or_else(|| format!("interval is too large in {trimmed:?}"))?;
        return Ok(json!({
            "kind": "interval",
            "seconds": seconds,
            "raw": trimmed,
        }));
    }
    parse_cron(trimmed).map_err(|e| {
        format!(
            "unsupported schedule {trimmed:?}: use cron ('*/30 * * * *') or interval ('every 30m'); {e}"
        )
    })?;
    Ok(json!({
        "kind": "cron",
        "expr": trimmed,
        "raw": trimmed,
    }))
}

pub fn parse_iso_local(text: &str) -> Result<DateTime<Local>, String> {
    let s = text.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Local));
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%z",
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(s, fmt) {
            return Ok(dt.with_timezone(&Local));
        }
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            if let Some(local_dt) = Local
                .from_local_datetime(&naive)
                .earliest()
                .or_else(|| Local.from_local_datetime(&naive).latest())
            {
                return Ok(local_dt);
            }
        }
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if let Some(naive) = date.and_hms_opt(0, 0, 0) {
            if let Some(local_dt) = Local
                .from_local_datetime(&naive)
                .earliest()
                .or_else(|| Local.from_local_datetime(&naive).latest())
            {
                return Ok(local_dt);
            }
        }
    }
    Err(format!("invalid ISO datetime {s:?}"))
}

pub fn job_is_due(job: &Map<String, Value>, now: &DateTime<Local>) -> Result<bool, String> {
    let Some(sched) = job.get("schedule").and_then(Value::as_object) else {
        return Err("schedule missing".to_string());
    };
    let kind = sched.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind == "webhook" {
        return Ok(false);
    }
    if kind == "interval" {
        let last = job
            .get("last_run_at")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let secs = sched
            .get("seconds")
            .and_then(Value::as_i64)
            .unwrap_or(60)
            .max(1) as f64;
        if last <= 0.0 {
            return Ok(true);
        }
        let now_ts = now.timestamp() as f64 + (now.timestamp_subsec_millis() as f64 / 1000.0);
        let elapsed = now_ts - last;
        if elapsed < -5.0 {
            return Ok((-elapsed) >= secs);
        }
        let threshold = if secs >= 60.0 { secs - 5.0 } else { secs };
        return Ok(elapsed >= threshold);
    }
    let slot = schedule_slot(job, now)?;
    if job.get("last_slot").and_then(Value::as_str) == Some(slot.as_str()) {
        // 常规同一分钟重复 tick 应跳过；DST 回拨时同一墙上时间第二次出现相隔一小时，
        // 允许再次触发（last_run_at 超出 120s 窗口）。
        let now_ts = now.timestamp() as f64 + (now.timestamp_subsec_millis() as f64 / 1000.0);
        let recently_ran = job
            .get("last_run_at")
            .and_then(Value::as_f64)
            .is_some_and(|last| (now_ts - last).abs() < 120.0);
        if recently_ran || job.get("last_run_at").and_then(Value::as_f64).is_none() {
            return Ok(false);
        }
    }
    let expr = sched.get("expr").and_then(Value::as_str).unwrap_or("");
    let parsed = parse_cron(expr)?;
    if let Some(tz_name) = job
        .get("timezone")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let tz = parse_timezone(tz_name)?;
        let local_in_tz = now.with_timezone(&tz);
        return Ok(cron_matches_tz(&parsed, &local_in_tz));
    }
    Ok(cron_matches(&parsed, now))
}

pub fn truncate_tail_chars(s: &str, max_chars: usize) -> (String, bool) {
    let count = s.chars().count();
    if count <= max_chars {
        return (s.to_string(), false);
    }
    let skip = count - max_chars;
    let tail: String = s.chars().skip(skip).collect();
    (tail, true)
}

pub fn truncate_head_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}
