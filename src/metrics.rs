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
    let state = core::home().join("state");
    let Ok(entries) = fs::read_dir(state) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort();
    files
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
    ] {
        let value = log_counter(&core::home(), kind, action);
        out.push_str(&format!(
            "# HELP {metric} {help}\n# TYPE {metric} counter\n{metric} {value}\n"
        ));
    }

    out
}

fn log_counter(home: &std::path::Path, kind: &str, action: &str) -> u64 {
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
            let matches = if kind == "alert" {
                row.get("kind").and_then(Value::as_str) == Some("alert")
                    && row.get("code").and_then(Value::as_str) == Some(action)
            } else {
                row.get("kind").and_then(Value::as_str) == Some(kind)
                    && row.get("action").and_then(Value::as_str) == Some(action)
            };
            if matches {
                count += 1;
            }
        }
    }
    count
}
