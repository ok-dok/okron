//! 本地可观测性：Prometheus 文本指标（gates / jobs / webhook 队列与服务状态）。
//!
//! 严格只读加载任务定义与 `webhook.sqlite3`（`SQLITE_OPEN_READ_ONLY`），
//! 单遍流式扫描日志并叠加 `internal/metrics_retired.json` 退役轮转计数，保证计数器跨轮转单调不倒退。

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
                let is_gate_state = (obj.contains_key("total_runs")
                    || obj.contains_key("total_skips")
                    || obj.contains_key("consecutive_errors"))
                    && obj.contains_key("last_decision");
                if is_gate_state {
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

    let status_counts: BTreeMap<String, usize> = webhook::open_queue_readonly()
        .ok()
        .flatten()
        .and_then(|q| q.status_counts().ok())
        .map(|m| m.into_iter().collect())
        .unwrap_or_default();
    let queued = status_counts.get("queued").copied().unwrap_or(0);
    let running = status_counts.get("running").copied().unwrap_or(0);
    let terminal: usize = status_counts
        .iter()
        .filter(|(k, _)| k.as_str() != "queued" && k.as_str() != "running")
        .map(|(_, v)| *v)
        .sum();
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
    out.push_str("# HELP okron_webhook_service_up Whether webhook serve holds the home lock.\n");
    out.push_str("# TYPE okron_webhook_service_up gauge\n");
    out.push_str(&format!(
        "okron_webhook_service_up {}\n",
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

    // 单遍流式扫描活跃日志文件并叠加退役轮转计数。
    let mut counters = core::load_retired_metric_counters();
    core::scan_log_rows(&core::home(), |row| {
        if let Some(key) = core::metric_counter_key(&row) {
            *counters.entry(key.to_string()).or_insert(0) += 1;
        }
    });

    for (metric, help) in [
        (
            "okron_alert_hook_dropped_total",
            "Alert hook jobs dropped because the bounded queue was full.",
        ),
        (
            "okron_oauth_refresh_failures_total",
            "OAuth token refresh failures.",
        ),
        (
            "okron_mcp_upstream_failures_total",
            "MCP upstream connection/initialization failures.",
        ),
        (
            "okron_mcp_upstream_reconnects_total",
            "MCP upstream successful automatic reconnects.",
        ),
        (
            "okron_mcp_upstream_reconnect_failures_total",
            "MCP upstream automatic reconnect failures.",
        ),
        (
            "okron_webhook_failures_total",
            "Webhook execution failure alerts.",
        ),
        (
            "okron_webhook_rate_limited_total",
            "Webhook requests rejected by per-job rate limiting.",
        ),
        (
            "okron_oauth_discoveries_total",
            "Successful automatic OAuth metadata discoveries.",
        ),
        (
            "okron_oauth_discovery_failures_total",
            "Failed automatic OAuth metadata discoveries.",
        ),
        (
            "okron_broker_http_mcp_requests_total",
            "Successful broker HTTP MCP proxy requests.",
        ),
        (
            "okron_broker_http_mcp_failures_total",
            "Failed broker HTTP MCP proxy requests.",
        ),
        (
            "okron_broker_stdio_mcp_requests_total",
            "Successful broker stdio MCP proxy requests.",
        ),
        (
            "okron_broker_stdio_mcp_failures_total",
            "Failed broker stdio MCP proxy requests.",
        ),
        (
            "okron_mcp_required_unavailable_total",
            "Alerts raised when a required MCP upstream was unavailable.",
        ),
        (
            "okron_mcp_sampling_requests_total",
            "Successful MCP sampling/createMessage local responses.",
        ),
        (
            "okron_mcp_sampling_failures_total",
            "Failed MCP sampling/createMessage local responses.",
        ),
    ] {
        let value = counters.get(metric).copied().unwrap_or(0);
        out.push_str(&format!(
            "# HELP {metric} {help}\n# TYPE {metric} counter\n{metric} {value}\n"
        ));
    }

    out
}
