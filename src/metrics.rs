//! 本地可观测性：Prometheus 文本指标（gates / jobs / webhook 队列与服务状态）。

use crate::{core, jobs, webhook};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn sorted_state_json_files() -> Vec<PathBuf> {
    let mut by_stem: BTreeMap<String, PathBuf> = BTreeMap::new();
    let legacy = core::home().join("state");
    if let Ok(entries) = fs::read_dir(legacy) {
        for path in entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json"))
        {
            if let Some(Value::Object(obj)) = core::read_json(&path) {
                if obj.contains_key("last_decision") || obj.contains_key("consecutive_errors") {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        by_stem.insert(stem.to_string(), path);
                    }
                }
            }
        }
    }
    let gates = core::home().join("internal").join("gates");
    if let Ok(entries) = fs::read_dir(gates) {
        for path in entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json"))
        {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                by_stem.insert(stem.to_string(), path);
            }
        }
    }
    by_stem.into_values().collect()
}

pub fn render_prometheus() -> String {
    let mut out = String::new();
    out.push_str("# HELP okron_build_info Build information.\n");
    out.push_str("# TYPE okron_build_info gauge\n");
    out.push_str(&format!(
        "okron_build_info{{version=\"{}\"}} 1\n",
        env!("CARGO_PKG_VERSION")
    ));

    out.push_str("# HELP okron_gate_runs_total Total gate run decisions.\n");
    out.push_str("# TYPE okron_gate_runs_total counter\n");
    out.push_str("# HELP okron_gate_skips_total Total gate skip decisions.\n");
    out.push_str("# TYPE okron_gate_skips_total counter\n");
    out.push_str("# HELP okron_gate_consecutive_errors Current consecutive gate errors.\n");
    out.push_str("# TYPE okron_gate_consecutive_errors gauge\n");
    out.push_str(
        "# HELP okron_gate_circuit_open Whether a gate circuit breaker is currently open.\n",
    );
    out.push_str("# TYPE okron_gate_circuit_open gauge\n");
    out.push_str("# HELP okron_gate_last_decision Last recorded gate decision.\n");
    out.push_str("# TYPE okron_gate_last_decision gauge\n");

    let now = core::now_epoch_f64();
    let mut gate_rows = Vec::new();
    for path in sorted_state_json_files() {
        let Some(Value::Object(st)) = core::read_json(&path) else {
            continue;
        };
        let gate = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        if gate.is_empty() {
            continue;
        }
        let g = escape_label(&gate);
        let runs = st.get("total_runs").and_then(Value::as_i64).unwrap_or(0);
        let skips = st.get("total_skips").and_then(Value::as_i64).unwrap_or(0);
        let errors = st
            .get("consecutive_errors")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let not_before = st.get("not_before").and_then(Value::as_f64).unwrap_or(0.0);
        let circuit_open = if not_before > now && errors > 0 { 1 } else { 0 };
        gate_rows.push((g, runs, skips, errors, circuit_open));
        if let Some(decision) = st
            .get("last_decision")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.push_str(&format!(
                "okron_gate_last_decision{{gate=\"{}\",decision=\"{}\"}} 1\n",
                escape_label(&gate),
                escape_label(decision)
            ));
        }
    }
    for (g, runs, skips, errors, open) in gate_rows {
        out.push_str(&format!("okron_gate_runs_total{{gate=\"{g}\"}} {runs}\n"));
        out.push_str(&format!("okron_gate_skips_total{{gate=\"{g}\"}} {skips}\n"));
        out.push_str(&format!(
            "okron_gate_consecutive_errors{{gate=\"{g}\"}} {errors}\n"
        ));
        out.push_str(&format!("okron_gate_circuit_open{{gate=\"{g}\"}} {open}\n"));
    }

    out.push_str("# HELP okron_job_enabled Whether a job definition is enabled.\n");
    out.push_str("# TYPE okron_job_enabled gauge\n");
    out.push_str("# HELP okron_job_last_status Last observed job status.\n");
    out.push_str("# TYPE okron_job_last_status gauge\n");
    for job in jobs::load_for_readonly() {
        let Some(name) = job.get("name").and_then(Value::as_str) else {
            continue;
        };
        let n = escape_label(name);
        let enabled = job.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        out.push_str(&format!(
            "okron_job_enabled{{job=\"{n}\"}} {}\n",
            if enabled { 1 } else { 0 }
        ));
        if let Some(status) = job
            .get("last_status")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.push_str(&format!(
                "okron_job_last_status{{job=\"{n}\",status=\"{}\"}} 1\n",
                escape_label(status)
            ));
        }
    }

    let (queued, running, terminal) = if core::home().join("webhook.sqlite3").exists() {
        webhook::open_queue()
            .and_then(|q| q.counts().map_err(|e| e.to_string()))
            .unwrap_or((0, 0, 0))
    } else {
        (0, 0, 0)
    };
    let status_counts: BTreeMap<String, usize> = if core::home().join("webhook.sqlite3").exists() {
        webhook::open_queue()
            .and_then(|q| q.status_counts().map_err(|e| e.to_string()))
            .unwrap_or_default()
            .into_iter()
            .collect()
    } else {
        BTreeMap::new()
    };
    out.push_str("# HELP okron_webhook_queue_events Webhook queue events by state.\n");
    out.push_str("# TYPE okron_webhook_queue_events gauge\n");
    out.push_str(&format!(
        "okron_webhook_queue_events{{status=\"queued\"}} {queued}\n"
    ));
    out.push_str(&format!(
        "okron_webhook_queue_events{{status=\"running\"}} {running}\n"
    ));
    out.push_str(&format!(
        "okron_webhook_queue_events{{status=\"terminal\"}} {terminal}\n"
    ));
    out.push_str("# HELP okron_webhook_events Webhook events by exact status.\n");
    out.push_str("# TYPE okron_webhook_events gauge\n");
    for (status, count) in &status_counts {
        out.push_str(&format!(
            "okron_webhook_events{{status=\"{}\"}} {count}\n",
            escape_label(status)
        ));
    }
    out.push_str("# HELP okron_webhook_dead_events Dead-letter webhook events.\n");
    out.push_str("# TYPE okron_webhook_dead_events gauge\n");
    out.push_str(&format!(
        "okron_webhook_dead_events {}\n",
        status_counts.get("dead").copied().unwrap_or(0)
    ));
    out.push_str(
        "# HELP okron_webhook_service_running Whether webhook serve holds the home lock.\n",
    );
    out.push_str("# TYPE okron_webhook_service_running gauge\n");
    out.push_str(&format!(
        "okron_webhook_service_running {}\n",
        if webhook::is_service_running() { 1 } else { 0 }
    ));

    out.push_str("# HELP okron_gate_sandbox_active Whether gate script sandboxing is active.\n");
    out.push_str("# TYPE okron_gate_sandbox_active gauge\n");
    out.push_str("# HELP okron_gate_sandbox_available Whether a configured gate sandbox backend is available.\n");
    out.push_str("# TYPE okron_gate_sandbox_available gauge\n");
    out.push_str("# HELP okron_gate_sandbox_configured Whether gate_sandbox is configured to a non-off mode.\n");
    out.push_str("# TYPE okron_gate_sandbox_configured gauge\n");
    let sbx = crate::sandbox::status_json();
    let sbx_setting = sbx.get("setting").and_then(Value::as_str).unwrap_or("off");
    let sbx_ok = sbx.get("ok").and_then(Value::as_bool) == Some(true);
    let sbx_active = sbx.get("active").and_then(Value::as_bool).unwrap_or(false);
    let sbx_available = sbx
        .get("available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    out.push_str(&format!(
        "okron_gate_sandbox_active {}\n",
        if sbx_active { 1 } else { 0 }
    ));
    out.push_str(&format!(
        "okron_gate_sandbox_available {}\n",
        if sbx_available { 1 } else { 0 }
    ));
    out.push_str(&format!(
        "okron_gate_sandbox_configured {}\n",
        if !sbx_ok || sbx_setting != "off" {
            1
        } else {
            0
        }
    ));
    let hook_sbx = sbx.get("hook").cloned().unwrap_or(Value::Null);
    let hook_setting = hook_sbx
        .get("setting")
        .and_then(Value::as_str)
        .unwrap_or("off");
    let hook_ok = hook_sbx.get("ok").and_then(Value::as_bool) == Some(true);
    let hook_active = hook_sbx.get("active").and_then(Value::as_bool) == Some(true);
    let hook_available = hook_sbx
        .get("available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    out.push_str("# HELP okron_hook_sandbox_active Whether hook command sandboxing is active.\n");
    out.push_str("# TYPE okron_hook_sandbox_active gauge\n");
    out.push_str("# HELP okron_hook_sandbox_available Whether a configured hook sandbox backend is available.\n");
    out.push_str("# TYPE okron_hook_sandbox_available gauge\n");
    out.push_str("# HELP okron_hook_sandbox_configured Whether hook_sandbox is configured to a non-off mode.\n");
    out.push_str("# TYPE okron_hook_sandbox_configured gauge\n");
    out.push_str(&format!(
        "okron_hook_sandbox_active {}\n",
        if hook_active { 1 } else { 0 }
    ));
    out.push_str(&format!(
        "okron_hook_sandbox_available {}\n",
        if hook_available { 1 } else { 0 }
    ));
    out.push_str(&format!(
        "okron_hook_sandbox_configured {}\n",
        if !hook_ok || hook_setting != "off" {
            1
        } else {
            0
        }
    ));
    out.push_str("# HELP okron_broker_configured Whether broker_socket is configured.\n");
    out.push_str("# TYPE okron_broker_configured gauge\n");
    out.push_str(&format!(
        "okron_broker_configured {}\n",
        if core::broker_socket().is_some() {
            1
        } else {
            0
        }
    ));

    for (metric, help, kind, action) in [
        (
            "okron_alert_hook_dropped_total",
            "Alert hook jobs dropped because the bounded queue was full.",
            "alert_hook",
            "dropped",
        ),
        (
            "okron_oauth_refresh_failures_total",
            "OAuth token refresh failures.",
            "oauth",
            "refresh_failed",
        ),
        (
            "okron_mcp_upstream_failures_total",
            "MCP upstream connection/initialization failures.",
            "hub",
            "upstream_failed",
        ),
        (
            "okron_mcp_upstream_reconnects_total",
            "MCP upstream successful automatic reconnects.",
            "hub",
            "upstream_reconnected",
        ),
        (
            "okron_mcp_upstream_reconnect_failures_total",
            "MCP upstream automatic reconnect failures.",
            "hub",
            "upstream_reconnect_failed",
        ),
        (
            "okron_webhook_failures_total",
            "Webhook execution failure alerts.",
            "alert",
            "webhook_failed",
        ),
        (
            "okron_webhook_rate_limited_total",
            "Webhook requests rejected by per-job rate limiting.",
            "webhook",
            "rate_limited",
        ),
        (
            "okron_webhook_files_fetched_total",
            "Successful changed-files API fallback fetches.",
            "webhook",
            "files_fetched",
        ),
        (
            "okron_webhook_file_fetch_failures_total",
            "Failed changed-files API fallback fetches.",
            "webhook",
            "files_fetch_failed",
        ),
        (
            "okron_oauth_discoveries_total",
            "Successful automatic OAuth metadata discoveries.",
            "oauth",
            "discovered",
        ),
        (
            "okron_oauth_discovery_failures_total",
            "Failed automatic OAuth metadata discoveries.",
            "oauth",
            "discovery_failed",
        ),
    ] {
        let value = log_counter(&core::home(), kind, action);
        out.push_str(&format!(
            "# HELP {metric} {help}\n# TYPE {metric} counter\n{metric} {value}\n"
        ));
    }
    for (metric, help, kind, action, want_ok) in [
        (
            "okron_broker_http_mcp_requests_total",
            "Successful broker HTTP MCP proxy requests.",
            "broker",
            "http_mcp",
            true,
        ),
        (
            "okron_broker_http_mcp_failures_total",
            "Failed broker HTTP MCP proxy requests.",
            "broker",
            "http_mcp",
            false,
        ),
        (
            "okron_mcp_sampling_requests_total",
            "Successful MCP sampling/createMessage local responses.",
            "hub",
            "sampling",
            true,
        ),
        (
            "okron_mcp_sampling_failures_total",
            "Failed MCP sampling/createMessage local responses.",
            "hub",
            "sampling",
            false,
        ),
    ] {
        let value = log_bool_counter(&core::home(), kind, action, want_ok);
        out.push_str(&format!(
            "# HELP {metric} {help}\n# TYPE {metric} counter\n{metric} {value}\n"
        ));
    }

    out
}

fn log_counter(home: &std::path::Path, kind: &str, action: &str) -> u64 {
    log_matching_count(home, |row| {
        if kind == "alert" {
            row.get("kind").and_then(Value::as_str) == Some("alert")
                && row.get("code").and_then(Value::as_str) == Some(action)
        } else {
            row.get("kind").and_then(Value::as_str) == Some(kind)
                && row.get("action").and_then(Value::as_str) == Some(action)
        }
    })
}

fn log_bool_counter(home: &std::path::Path, kind: &str, action: &str, want_ok: bool) -> u64 {
    log_matching_count(home, |row| {
        row.get("kind").and_then(Value::as_str) == Some(kind)
            && row.get("action").and_then(Value::as_str) == Some(action)
            && row.get("ok").and_then(Value::as_bool) == Some(want_ok)
    })
}

fn log_matching_count<F>(home: &std::path::Path, mut pred: F) -> u64
where
    F: FnMut(&serde_json::Map<String, Value>) -> bool,
{
    let backups = core::env_int("OKRON_LOG_BACKUPS", 3).max(0);
    let mut files: Vec<PathBuf> = Vec::new();
    for i in 1..=backups {
        let p = home.join(format!("log.jsonl.{i}"));
        if p.exists() {
            files.push(p);
        }
    }
    let main_log = home.join("log.jsonl");
    if main_log.exists() {
        files.push(main_log);
    }
    let mut count = 0u64;
    for path in files {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines() {
            let Ok(Value::Object(row)) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if pred(&row) {
                count += 1;
            }
        }
    }
    count
}
