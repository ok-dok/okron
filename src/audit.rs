//! 审计日志导出：按时间、类型、任务、门控与告警码过滤 `log.jsonl`（含轮转备份）。

use crate::core;
use chrono::{DateTime, Duration as ChronoDuration, Local};
use regex::Regex;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    pub since: Option<DateTime<Local>>,
    pub until: Option<DateTime<Local>>,
    pub kind: Option<String>,
    pub job: Option<String>,
    pub gate: Option<String>,
    pub code: Option<String>,
    pub limit: Option<usize>,
}

fn relative_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([0-9]+)\s*([smhd])$").unwrap())
}

/// 解析 `--since/--until`：支持相对现在的时间（`30s` / `15m` / `2h` / `7d`）与本地/RFC3339 时间。
pub fn parse_time_bound(raw: &str, now: DateTime<Local>) -> Result<DateTime<Local>, String> {
    let text = raw.trim();
    if let Some(caps) = relative_re().captures(text) {
        let n: i64 = caps[1]
            .parse()
            .map_err(|_| format!("invalid relative time {raw:?}"))?;
        let secs = match &caps[2] {
            "s" => n,
            "m" => n * 60,
            "h" => n * 3600,
            "d" => n * 86400,
            _ => n,
        };
        return Ok(now - ChronoDuration::seconds(secs));
    }
    core::parse_iso_local(text).map_err(|e| format!("invalid time bound {raw:?}: {e}"))
}

fn log_files(home: &std::path::Path) -> Vec<PathBuf> {
    let backups = core::env_int("OKRON_LOG_BACKUPS", 3).max(0);
    let mut files = Vec::new();
    for i in (1..=backups).rev() {
        let p = home.join(format!("log.jsonl.{i}"));
        if p.exists() {
            files.push(p);
        }
    }
    let main = home.join("log.jsonl");
    if main.exists() {
        files.push(main);
    }
    files
}

fn row_time(row: &Value) -> Option<DateTime<Local>> {
    let raw = row.get("ts").and_then(Value::as_str)?;
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .or_else(|| DateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%z").ok())
        .map(|dt| dt.with_timezone(&Local))
        .or_else(|| core::parse_iso_local(raw).ok())
}

fn row_matches(row: &Value, filter: &AuditFilter) -> bool {
    if filter.since.is_some() || filter.until.is_some() {
        let Some(ts) = row_time(row) else {
            return false;
        };
        if let Some(since) = filter.since {
            if ts < since {
                return false;
            }
        }
        if let Some(until) = filter.until {
            if ts > until {
                return false;
            }
        }
    }
    let str_field = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("");
    if let Some(ref kind) = filter.kind {
        if str_field("kind") != kind {
            return false;
        }
    }
    if let Some(ref job) = filter.job {
        if str_field("job") != job {
            return false;
        }
    }
    if let Some(ref gate) = filter.gate {
        if str_field("gate") != gate {
            return false;
        }
    }
    if let Some(ref code) = filter.code {
        if str_field("code") != code {
            return false;
        }
    }
    true
}

pub fn export(filter: &AuditFilter) -> Result<Vec<Value>, String> {
    if let (Some(s), Some(u)) = (filter.since, filter.until) {
        if s > u {
            return Err("--since must not be later than --until".to_string());
        }
    }
    let home = core::home();
    let files = log_files(&home);
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    for path in files {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(Value::Object(row)) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let row = Value::Object(row);
            if row_matches(&row, filter) {
                rows.push(row);
            }
        }
    }
    if let Some(limit) = filter.limit {
        if rows.len() > limit {
            rows.drain(..rows.len() - limit);
        }
    }
    Ok(rows)
}

fn bump(map: &mut std::collections::BTreeMap<String, u64>, key: &str) {
    *map.entry(key.to_string()).or_insert(0) += 1;
}

/// 按 kind / 告警码 / gate 判定 / job 状态 / call 结果聚合审计日志。
pub fn summary(filter: &AuditFilter) -> Result<Value, String> {
    let rows = export(&AuditFilter {
        limit: None,
        ..filter.clone()
    })?;
    let mut by_kind = std::collections::BTreeMap::<String, u64>::new();
    let mut alerts_by_code = std::collections::BTreeMap::<String, u64>::new();
    let mut gates =
        std::collections::BTreeMap::<String, std::collections::BTreeMap<String, u64>>::new();
    let mut jobs =
        std::collections::BTreeMap::<String, std::collections::BTreeMap<String, u64>>::new();
    let mut calls = std::collections::BTreeMap::<String, u64>::new();
    let mut hub_actions = std::collections::BTreeMap::<String, u64>::new();
    let mut first_ts: Option<String> = None;
    let mut last_ts: Option<String> = None;

    for row in &rows {
        let kind = row.get("kind").and_then(Value::as_str).unwrap_or("unknown");
        bump(&mut by_kind, kind);
        if let Some(ts) = row.get("ts").and_then(Value::as_str) {
            if first_ts.is_none() {
                first_ts = Some(ts.to_string());
            }
            last_ts = Some(ts.to_string());
        }
        match kind {
            "alert" => {
                if let Some(code) = row.get("code").and_then(Value::as_str) {
                    bump(&mut alerts_by_code, code);
                }
            }
            "gate" => {
                if let Some(gate) = row.get("gate").and_then(Value::as_str) {
                    let decision = row
                        .get("decision")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    *gates
                        .entry(gate.to_string())
                        .or_default()
                        .entry(decision.to_string())
                        .or_insert(0) += 1;
                }
            }
            "run" => {
                if let Some(job) = row.get("job").and_then(Value::as_str) {
                    let status = row
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    *jobs
                        .entry(job.to_string())
                        .or_default()
                        .entry(status.to_string())
                        .or_insert(0) += 1;
                }
            }
            "call" => {
                let key = if row.get("ok").and_then(Value::as_bool) == Some(true) {
                    "ok"
                } else {
                    "error"
                };
                bump(&mut calls, key);
            }
            "hub" => {
                if let Some(action) = row.get("action").and_then(Value::as_str) {
                    bump(&mut hub_actions, action);
                }
            }
            _ => {}
        }
    }

    Ok(serde_json::json!({
        "since": first_ts,
        "until": last_ts,
        "total": rows.len(),
        "by_kind": by_kind,
        "alerts_by_code": alerts_by_code,
        "gates": gates,
        "jobs": jobs,
        "calls": calls,
        "hub_actions": hub_actions,
    }))
}
