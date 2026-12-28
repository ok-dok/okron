//! Webhook 事件的 SQLite 持久化队列：幂等去重、容量保护、分批领取与终态保留裁剪。

use crate::core;
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{hash_map::Entry, HashMap};
use std::ffi::CString;
use std::fmt;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

pub const MAX_EVENT_BYTES: usize = 32 * 1024;
pub const MAX_ACTIVE_EVENTS: usize = 1024;
pub const MAX_BATCH_EVENTS: usize = 16;
pub const MAX_BATCH_BYTES: usize = 64 * 1024;
pub const MAX_TERMINAL_PER_JOB: usize = 1000;

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub auto_retries: u32,
    pub backoff_s: f64,
    pub jitter_s: f64,
}

fn retry_jitter(jitter_s: f64) -> f64 {
    if jitter_s <= 0.0 {
        return 0.0;
    }
    let mut bytes = [0u8; 8];
    if getrandom::getrandom(&mut bytes).is_err() {
        return 0.0;
    }
    let ratio = u64::from_le_bytes(bytes) as f64 / u64::MAX as f64;
    ratio * jitter_s.clamp(0.0, 3600.0)
}

pub fn event_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-zA-Z0-9_-]{1,128}$").unwrap())
}

#[derive(Debug, Clone)]
pub enum WebhookQueueError {
    Invalid(String),
    QueueFull,
    Sqlite(String),
}

impl fmt::Display for WebhookQueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "{msg}"),
            Self::QueueFull => write!(f, "webhook queue is full"),
            Self::Sqlite(msg) => write!(f, "{msg}"),
        }
    }
}

impl From<rusqlite::Error> for WebhookQueueError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err.to_string())
    }
}

fn ensure_private_db_file(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("invalid path {}", path.display()))?;
    unsafe {
        let fd = libc::open(
            c_path.as_ptr(),
            libc::O_CREAT | libc::O_RDWR | libc::O_NOFOLLOW,
            0o600,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "cannot open webhook queue {}: {err}",
                path.display()
            ));
        }
        let chmod_rc = libc::fchmod(fd, 0o600);
        let chmod_err = std::io::Error::last_os_error();
        libc::close(fd);
        if chmod_rc != 0 {
            return Err(format!(
                "cannot chmod webhook queue {}: {chmod_err}",
                path.display()
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct WebhookQueue {
    path: PathBuf,
    read_only: bool,
}

impl WebhookQueue {
    /// 以严格只读模式打开队列（不建表、不迁移、不切换 WAL）；文件不存在返回 `Ok(None)`。
    pub fn open_readonly(path: &Path) -> Result<Option<Self>, String> {
        if !path.is_file() {
            return Ok(None);
        }
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(|e| {
            format!(
                "cannot open webhook queue read-only {}: {e}",
                path.display()
            )
        })?;
        let _ = conn.busy_timeout(Duration::from_secs(2));
        Ok(Some(Self {
            path: path.to_path_buf(),
            read_only: true,
        }))
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        ensure_private_db_file(path)?;
        let q = Self {
            path: path.to_path_buf(),
            read_only: false,
        };
        let conn = q.connect().map_err(|e| e.to_string())?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
            .map_err(|e| format!("cannot enable WAL on webhook queue: {e}"))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS events (
                seq INTEGER PRIMARY KEY,
                job TEXT NOT NULL,
                id TEXT NOT NULL,
                event_type TEXT,
                payload TEXT,
                status TEXT NOT NULL,
                run_id TEXT,
                received_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                UNIQUE(job, id)
            );
            CREATE INDEX IF NOT EXISTS events_active ON events(status, job, seq);
            CREATE TABLE IF NOT EXISTS webhook_dedupe (
                job TEXT NOT NULL,
                id TEXT NOT NULL,
                first_seen REAL NOT NULL,
                PRIMARY KEY(job, id)
            );",
        )
        .map_err(|e| format!("cannot initialize webhook queue schema: {e}"))?;
        conn.execute(
            "INSERT OR IGNORE INTO webhook_dedupe(job, id, first_seen)
             SELECT job, id, received_at FROM events",
            [],
        )
        .map_err(|e| format!("cannot migrate webhook dedupe table: {e}"))?;

        let mut columns = std::collections::HashSet::new();
        {
            let mut stmt = conn
                .prepare("PRAGMA table_info(events)")
                .map_err(|e| e.to_string())?;
            let names = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| e.to_string())?;
            for col in names.flatten() {
                columns.insert(col);
            }
        }
        for (col, ddl) in [
            (
                "event_type",
                "ALTER TABLE events ADD COLUMN event_type TEXT",
            ),
            (
                "attempts",
                "ALTER TABLE events ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "last_error",
                "ALTER TABLE events ADD COLUMN last_error TEXT",
            ),
            (
                "next_retry_at",
                "ALTER TABLE events ADD COLUMN next_retry_at REAL",
            ),
        ] {
            if !columns.contains(col) {
                conn.execute(ddl, [])
                    .map_err(|e| format!("cannot migrate webhook queue schema: {e}"))?;
            }
        }
        Ok(q)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn connect(&self) -> Result<Connection, WebhookQueueError> {
        let conn = if self.read_only {
            let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
            Connection::open_with_flags(&self.path, flags)?
        } else {
            Connection::open(&self.path)?
        };
        conn.busy_timeout(Duration::from_secs(if self.read_only { 2 } else { 5 }))?;
        Ok(conn)
    }

    pub fn enqueue(
        &self,
        job: &str,
        event_id: &str,
        payload: &Map<String, Value>,
        event_type: Option<&str>,
    ) -> Result<bool, WebhookQueueError> {
        if !event_id_re().is_match(event_id) {
            return Err(WebhookQueueError::Invalid("invalid event id".to_string()));
        }
        let encoded = serde_json::to_string(payload)
            .map_err(|e| WebhookQueueError::Invalid(format!("invalid payload: {e}")))?;
        if encoded.len() > MAX_EVENT_BYTES {
            return Err(WebhookQueueError::Invalid(
                "event payload exceeds queue limit".to_string(),
            ));
        }

        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res: Result<bool, WebhookQueueError> = (|| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM webhook_dedupe WHERE job = ?1 AND id = ?2",
                    params![job, event_id],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_some() {
                return Ok(false);
            }
            let active: i64 = conn.query_row(
                "SELECT COUNT(*) FROM events WHERE status IN ('queued', 'running')",
                [],
                |row| row.get(0),
            )?;
            if active as usize >= MAX_ACTIVE_EVENTS {
                return Err(WebhookQueueError::QueueFull);
            }
            let now = core::now_epoch_f64();
            let ev_type = event_type.filter(|s| !s.is_empty());
            conn.execute(
                "INSERT INTO webhook_dedupe(job, id, first_seen) VALUES (?1, ?2, ?3)",
                params![job, event_id, now],
            )?;
            conn.execute(
                "INSERT INTO events(job, id, event_type, payload, status, received_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6)",
                params![job, event_id, ev_type, encoded, now, now],
            )?;
            Ok(true)
        })();

        match res {
            Ok(v) => {
                conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    pub fn pending_jobs(&self) -> Result<Vec<String>, WebhookQueueError> {
        let now = core::now_epoch_f64();
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT job FROM events
             WHERE status = 'queued' AND (next_retry_at IS NULL OR next_retry_at <= ?1)
             GROUP BY job ORDER BY MIN(seq)",
        )?;
        let rows = stmt.query_map(params![now], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn has_pending(&self, job: &str) -> Result<bool, WebhookQueueError> {
        let now = core::now_epoch_f64();
        let conn = self.connect()?;
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM events
                 WHERE job = ?1 AND status = 'queued' AND (next_retry_at IS NULL OR next_retry_at <= ?2)
                 LIMIT 1",
                params![job, now],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn latest_pending(&self, job: &str) -> Result<i64, WebhookQueueError> {
        let now = core::now_epoch_f64();
        let conn = self.connect()?;
        let seq: Option<i64> = conn.query_row(
            "SELECT MAX(seq) FROM events
             WHERE job = ?1 AND status = 'queued' AND (next_retry_at IS NULL OR next_retry_at <= ?2)",
            params![job, now],
            |row| row.get(0),
        )?;
        Ok(seq.unwrap_or(0))
    }

    pub fn claim(&self, job: &str, merge: bool) -> Result<Vec<Value>, WebhookQueueError> {
        self.claim_for_policy(job, merge, false)
            .map(|(events, _)| events)
    }

    pub fn claim_for_policy(
        &self,
        job: &str,
        merge: bool,
        replace: bool,
    ) -> Result<(Vec<Value>, i64), WebhookQueueError> {
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res: Result<(Vec<Value>, i64), WebhookQueueError> = (|| {
            let running: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM events WHERE job = ?1 AND status = 'running' LIMIT 1",
                    params![job],
                    |row| row.get(0),
                )
                .optional()?;
            if running.is_some() {
                return Ok((Vec::new(), 0));
            }

            let now = core::now_epoch_f64();
            let fetched: Vec<(i64, String, Option<String>, String)> = if replace {
                let mut stmt = conn.prepare(
                    "SELECT seq, id, event_type, payload FROM events
                     WHERE job = ?1 AND status = 'queued'
                       AND (next_retry_at IS NULL OR next_retry_at <= ?2)
                     ORDER BY seq ASC",
                )?;
                let rows = stmt
                    .query_map(params![job, now], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?
                                .unwrap_or_else(|| "{}".to_string()),
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            } else {
                let limit = if merge { MAX_BATCH_EVENTS } else { 1 } as i64;
                let mut stmt = conn.prepare(
                    "SELECT seq, id, event_type, payload FROM events
                     WHERE job = ?1 AND status = 'queued'
                       AND (next_retry_at IS NULL OR next_retry_at <= ?2)
                     ORDER BY seq LIMIT ?3",
                )?;
                let rows = stmt
                    .query_map(params![job, now, limit], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?
                                .unwrap_or_else(|| "{}".to_string()),
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            };

            let mut events: Vec<Value> = Vec::new();
            let mut sequences: Vec<i64> = Vec::new();
            let mut bytes_used = b"{\"events\":[]}".len();

            if replace {
                // 积压超过单批上限时，从最新事件往前取满一批，旧积压标记为 replaced。
                for (seq, id, ev_type, raw_payload) in fetched.iter().rev() {
                    if events.len() >= MAX_BATCH_EVENTS {
                        break;
                    }
                    let parsed: Value =
                        serde_json::from_str(raw_payload).unwrap_or_else(|_| json!({}));
                    let mut ev = Map::new();
                    ev.insert("id".to_string(), json!(id));
                    ev.insert("payload".to_string(), parsed);
                    if let Some(et) = ev_type.as_deref().filter(|s| !s.is_empty()) {
                        ev.insert("event".to_string(), json!(et));
                    }
                    let ev_val = Value::Object(ev);
                    let encoded_len = serde_json::to_string(&ev_val).map(|s| s.len()).unwrap_or(0);
                    bytes_used += encoded_len + usize::from(!events.is_empty());
                    if bytes_used > MAX_BATCH_BYTES && !events.is_empty() {
                        break;
                    }
                    events.push(ev_val);
                    sequences.push(*seq);
                }
                events.reverse();
                sequences.reverse();
                let claimed_set: std::collections::HashSet<i64> =
                    sequences.iter().copied().collect();
                for (seq, _, _, _) in &fetched {
                    if !claimed_set.contains(seq) {
                        conn.execute(
                            "UPDATE events SET status = 'replaced', payload = NULL, updated_at = ?1
                             WHERE seq = ?2 AND status = 'queued'",
                            params![now, seq],
                        )?;
                    }
                }
            } else {
                for (seq, id, ev_type, raw_payload) in fetched {
                    let parsed: Value =
                        serde_json::from_str(&raw_payload).unwrap_or_else(|_| json!({}));
                    let mut ev = Map::new();
                    ev.insert("id".to_string(), json!(id));
                    ev.insert("payload".to_string(), parsed);
                    if let Some(et) = ev_type.filter(|s| !s.is_empty()) {
                        ev.insert("event".to_string(), json!(et));
                    }
                    let ev_val = Value::Object(ev);
                    let encoded_len = serde_json::to_string(&ev_val).map(|s| s.len()).unwrap_or(0);
                    bytes_used += encoded_len + usize::from(!events.is_empty());
                    if bytes_used > MAX_BATCH_BYTES {
                        break;
                    }
                    events.push(ev_val);
                    sequences.push(seq);
                }
            }

            let max_seq = sequences.iter().copied().max().unwrap_or(0);
            let now = core::now_epoch_f64();
            for seq in sequences {
                conn.execute(
                    "UPDATE events SET status = 'running', attempts = attempts + 1,
                     next_retry_at = NULL, updated_at = ?1 WHERE seq = ?2",
                    params![now, seq],
                )?;
            }
            Ok((events, max_seq))
        })();

        match res {
            Ok(v) => {
                conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    pub fn finish(
        &self,
        job: &str,
        ids: &[String],
        status: &str,
        run_id: Option<&str>,
    ) -> Result<(), WebhookQueueError> {
        self.finish_with_cap(job, ids, status, run_id, Some(MAX_TERMINAL_PER_JOB))
    }

    pub fn finish_with_cap(
        &self,
        job: &str,
        ids: &[String],
        status: &str,
        run_id: Option<&str>,
        max_terminal_per_job: Option<usize>,
    ) -> Result<(), WebhookQueueError> {
        if status.is_empty() || status == "queued" || status == "running" {
            return Err(WebhookQueueError::Invalid(
                "final event status must be terminal".to_string(),
            ));
        }
        let now = core::now_epoch_f64();
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res: Result<(), WebhookQueueError> = (|| {
            for event_id in ids {
                conn.execute(
                    "UPDATE events SET status = ?1, run_id = ?2, updated_at = ?3, payload = NULL
                     WHERE job = ?4 AND id = ?5 AND status = 'running'",
                    params![status, run_id, now, job, event_id],
                )?;
            }
            if let Some(cap) = max_terminal_per_job {
                Self::prune_terminal_in_tx(&conn, job, cap)?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    fn prune_terminal_in_tx(
        conn: &Connection,
        job: &str,
        cap: usize,
    ) -> Result<(), WebhookQueueError> {
        conn.execute(
            "DELETE FROM events
             WHERE job = ?1
               AND status NOT IN ('queued', 'running', 'dead')
               AND NOT (status = 'interrupted' AND payload IS NOT NULL)
               AND seq NOT IN (
                   SELECT seq FROM events
                   WHERE job = ?2
                     AND status NOT IN ('queued', 'running', 'dead')
                     AND NOT (status = 'interrupted' AND payload IS NOT NULL)
                   ORDER BY seq DESC LIMIT ?3
               )",
            params![job, job, cap as i64],
        )?;
        Ok(())
    }

    /// 将失败事件标记为死信：保留 payload 与 attempts/last_error，供 `webhook retry` 重放。
    pub fn fail_dead(
        &self,
        job: &str,
        ids: &[String],
        status: &str,
        run_id: Option<&str>,
        error: &str,
    ) -> Result<(), WebhookQueueError> {
        self.fail_event(
            job,
            ids,
            status,
            run_id,
            error,
            RetryPolicy {
                auto_retries: 0,
                backoff_s: 0.0,
                jitter_s: 0.0,
            },
        )
        .map(|_| ())
    }

    /// 记录失败：未超过 `auto_retries` 时带指数退避 + 随机抖动重新排队，否则进入 `dead` 死信。
    /// 返回是否有事件耗尽重试并实际进入 `dead`。
    pub fn fail_event(
        &self,
        job: &str,
        ids: &[String],
        status: &str,
        run_id: Option<&str>,
        error: &str,
        policy: RetryPolicy,
    ) -> Result<bool, WebhookQueueError> {
        let now = core::now_epoch_f64();
        let err_text = core::truncate_head_chars(&format!("{status}: {error}"), 500);
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let mut became_dead = false;
        let res: Result<(), WebhookQueueError> = (|| {
            for event_id in ids {
                let attempts: Option<i64> = conn
                    .query_row(
                        "SELECT attempts FROM events WHERE job = ?1 AND id = ?2 AND status = 'running'",
                        params![job, event_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(attempts) = attempts else {
                    continue;
                };
                if attempts >= 1 && (attempts as u32) <= policy.auto_retries {
                    let exp = (attempts - 1).clamp(0, 6) as i32;
                    let delay =
                        policy.backoff_s.max(0.0) * 2f64.powi(exp) + retry_jitter(policy.jitter_s);
                    let next_retry = now + delay;
                    conn.execute(
                        "UPDATE events SET status = 'queued', run_id = ?1, updated_at = ?2,
                         last_error = ?3, next_retry_at = ?4
                         WHERE job = ?5 AND id = ?6 AND status = 'running'",
                        params![run_id, now, err_text, next_retry, job, event_id],
                    )?;
                } else {
                    let changed = conn.execute(
                        "UPDATE events SET status = 'dead', run_id = ?1, updated_at = ?2,
                         last_error = ?3, next_retry_at = NULL
                         WHERE job = ?4 AND id = ?5 AND status = 'running'",
                        params![run_id, now, err_text, job, event_id],
                    )?;
                    if changed > 0 {
                        became_dead = true;
                    }
                }
            }
            Self::prune_terminal_in_tx(&conn, job, MAX_TERMINAL_PER_JOB)?;
            Ok(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(became_dead)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// 将 dead 或仍保留 payload 的 interrupted 事件重新入队等待执行。
    pub fn retry(&self, job: Option<&str>, event_id: &str) -> Result<usize, WebhookQueueError> {
        if !event_id_re().is_match(event_id) {
            return Err(WebhookQueueError::Invalid("invalid event id".to_string()));
        }
        let now = core::now_epoch_f64();
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res: Result<usize, WebhookQueueError> = (|| {
            let changed = if let Some(j) = job {
                conn.execute(
                    "UPDATE events SET status = 'queued', last_error = NULL,
                     next_retry_at = NULL, updated_at = ?1
                     WHERE job = ?2 AND id = ?3
                       AND status IN ('dead', 'interrupted') AND payload IS NOT NULL",
                    params![now, j, event_id],
                )?
            } else {
                conn.execute(
                    "UPDATE events SET status = 'queued', last_error = NULL,
                     next_retry_at = NULL, updated_at = ?1
                     WHERE id = ?2
                       AND status IN ('dead', 'interrupted') AND payload IS NOT NULL",
                    params![now, event_id],
                )?
            };
            Ok(changed)
        })();
        match res {
            Ok(n) => {
                conn.execute_batch("COMMIT")?;
                Ok(n)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    pub fn prune(
        &self,
        keep: usize,
        job: Option<&str>,
        dry_run: bool,
    ) -> Result<Value, WebhookQueueError> {
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let mut kept = 0usize;
        let mut removed = 0usize;

        let res: Result<(), WebhookQueueError> = (|| {
            let targets: Vec<String> = if let Some(j) = job {
                vec![j.to_string()]
            } else {
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT job FROM events
                     WHERE status NOT IN ('queued', 'running', 'dead')
                       AND NOT (status = 'interrupted' AND payload IS NOT NULL)
                     ORDER BY job",
                )?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                rows.collect::<Result<Vec<_>, _>>()?
            };

            for target in targets {
                let mut stmt = conn.prepare(
                    "SELECT seq FROM events
                     WHERE job = ?1
                       AND status NOT IN ('queued', 'running', 'dead')
                       AND NOT (status = 'interrupted' AND payload IS NOT NULL)
                     ORDER BY seq DESC",
                )?;
                let seqs: Vec<i64> = stmt
                    .query_map(params![target], |row| row.get::<_, i64>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                kept += seqs.len().min(keep);
                let stale = if seqs.len() > keep {
                    &seqs[keep..]
                } else {
                    &[]
                };
                removed += stale.len();
                if !stale.is_empty() && !dry_run {
                    for seq in stale {
                        conn.execute("DELETE FROM events WHERE seq = ?1", params![seq])?;
                    }
                }
            }
            Ok(())
        })();

        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(json!({
                    "job": job.unwrap_or("*"),
                    "kept": kept,
                    "removed": removed,
                    "dry_run": dry_run,
                }))
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    pub fn counts(&self) -> Result<(usize, usize, usize), WebhookQueueError> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare("SELECT status, COUNT(*) AS n FROM events GROUP BY status")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut queued = 0usize;
        let mut running = 0usize;
        let mut terminal = 0usize;
        for row in rows {
            let (st, n) = row?;
            let cnt = n.max(0) as usize;
            match st.as_str() {
                "queued" => queued += cnt,
                "running" => running += cnt,
                _ => terminal += cnt,
            }
        }
        Ok((queued, running, terminal))
    }

    pub fn status_counts(&self) -> Result<HashMap<String, usize>, WebhookQueueError> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare("SELECT status, COUNT(*) AS n FROM events GROUP BY status")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (status, count) = row?;
            match out.entry(status) {
                Entry::Occupied(mut e) => *e.get_mut() += count.max(0) as usize,
                Entry::Vacant(e) => {
                    e.insert(count.max(0) as usize);
                }
            }
        }
        Ok(out)
    }

    pub fn release(&self, job: &str, ids: &[String]) -> Result<(), WebhookQueueError> {
        let now = core::now_epoch_f64();
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res: Result<(), WebhookQueueError> = (|| {
            for event_id in ids {
                conn.execute(
                    "UPDATE events SET status = 'queued',
                     attempts = CASE WHEN attempts > 0 THEN attempts - 1 ELSE 0 END,
                     next_retry_at = NULL, updated_at = ?1
                     WHERE job = ?2 AND id = ?3 AND status = 'running'",
                    params![now, job, event_id],
                )?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// 将指定任务（或全部任务）的 dead 事件按 seq 顺序批量重新入队。
    pub fn retry_all_dead(
        &self,
        job: Option<&str>,
        limit: usize,
    ) -> Result<usize, WebhookQueueError> {
        let limit = limit.clamp(1, 10_000) as i64;
        let now = core::now_epoch_f64();
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res: Result<usize, WebhookQueueError> = (|| {
            let mut stmt = conn.prepare(
                "SELECT seq FROM events
                 WHERE status = 'dead' AND (?1 IS NULL OR job = ?1)
                 ORDER BY seq LIMIT ?2",
            )?;
            let seqs: Vec<i64> = stmt
                .query_map(params![job, limit], |row| row.get::<_, i64>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut changed = 0usize;
            for seq in seqs {
                changed += conn.execute(
                    "UPDATE events SET status = 'queued', last_error = NULL,
                     next_retry_at = NULL, updated_at = ?1
                     WHERE seq = ?2 AND status = 'dead'",
                    params![now, seq],
                )?;
            }
            Ok(changed)
        })();
        match res {
            Ok(n) => {
                conn.execute_batch("COMMIT")?;
                Ok(n)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    pub fn recover(&self) -> Result<(), WebhookQueueError> {
        let now = core::now_epoch_f64();
        let conn = self.connect()?;
        conn.execute(
            "UPDATE events SET status = 'interrupted', updated_at = ?1 WHERE status = 'running'",
            params![now],
        )?;
        Ok(())
    }

    pub fn recent(&self, job: Option<&str>, limit: usize) -> Result<Vec<Value>, WebhookQueueError> {
        self.recent_with_status(job, None, limit)
    }

    pub fn recent_with_status(
        &self,
        job: Option<&str>,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>, WebhookQueueError> {
        let conn = self.connect()?;
        let lim = limit as i64;
        let mut rows_out = Vec::new();

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
            let job_s: String = row.get(0)?;
            let id_s: String = row.get(1)?;
            let ev_type: Option<String> = row.get(2)?;
            let status_s: String = row.get(3)?;
            let run_id: Option<String> = row.get(4)?;
            let received_at: f64 = row.get(5)?;
            let updated_at: f64 = row.get(6)?;
            let attempts: i64 = row.get(7)?;
            let last_error: Option<String> = row.get(8)?;
            let next_retry_at: Option<f64> = row.get(9)?;

            let mut obj = Map::new();
            obj.insert("job".to_string(), json!(job_s));
            obj.insert("id".to_string(), json!(id_s));
            if let Some(et) = ev_type {
                obj.insert("event_type".to_string(), json!(et));
            }
            obj.insert("status".to_string(), json!(status_s));
            obj.insert(
                "run_id".to_string(),
                run_id.map(Value::String).unwrap_or(Value::Null),
            );
            obj.insert("attempts".to_string(), json!(attempts));
            if let Some(err) = last_error {
                obj.insert("last_error".to_string(), json!(err));
            }
            if let Some(next) = next_retry_at {
                obj.insert("next_retry_at".to_string(), json!(next));
            }
            obj.insert("received_at".to_string(), json!(received_at));
            obj.insert("updated_at".to_string(), json!(updated_at));
            Ok(Value::Object(obj))
        };

        let mut stmt = conn.prepare(
            "SELECT job, id, event_type, status, run_id, received_at, updated_at,
                    attempts, last_error, next_retry_at
             FROM events
             WHERE (?1 IS NULL OR job = ?1) AND (?2 IS NULL OR status = ?2)
             ORDER BY seq DESC LIMIT ?3",
        )?;
        let iter = stmt.query_map(params![job, status, lim], map_row)?;
        for item in iter {
            rows_out.push(item?);
        }
        Ok(rows_out)
    }
}
