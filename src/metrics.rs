//! 本地可观测性：Prometheus 文本指标（gates / jobs / webhook 队列与服务状态）。

use crate::{core, jobs, webhook};
use serde_json::Value;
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
    out.push_str(
        "# HELP okron_webhook_service_running Whether webhook serve holds the home lock.\n",
    );
    out.push_str("# TYPE okron_webhook_service_running gauge\n");
    out.push_str(&format!(
        "okron_webhook_service_running {}\n",
        if webhook::is_service_running() { 1 } else { 0 }
    ));

    out
}
