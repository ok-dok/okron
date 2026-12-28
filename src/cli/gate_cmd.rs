//! 门控执行、试跑、状态统计、游标提交与模板初始化命令。

use super::args::GateCommands;
use crate::{core, gate};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

pub fn cmd_run(gate_name: &str, protocol: Option<&str>) -> i32 {
    let proto = protocol
        .map(ToString::to_string)
        .unwrap_or_else(|| core::env_value_or("OKRON_PROTOCOL", "hermes"));
    match gate::evaluate_gate(gate_name, None) {
        Ok(verdict) => gate::emit(&verdict, &proto),
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

pub fn cmd_check(gate_name: &str, env: Option<Vec<String>>) -> i32 {
    let gate_path = match gate::resolve_gate(gate_name) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };
    let mut extra_env = HashMap::new();
    extra_env.insert("GATE_DRY_RUN".to_string(), "1".to_string());
    for item in env.unwrap_or_default() {
        let Some((k, v)) = item.split_once('=') else {
            eprintln!("okron: bad --env {item:?} (want K=V)");
            return 2;
        };
        if k.is_empty() {
            eprintln!("okron: bad --env {item:?} (want K=V)");
            return 2;
        }
        extra_env.insert(k.to_string(), v.to_string());
    }
    let st = gate::load_gate_state(gate_name);
    let verdict = gate::decide(gate_name, &gate_path, &st, Some(&extra_env));
    println!("gate        : {gate_name}");
    println!(
        "decision    : {}",
        verdict
            .get("decision")
            .and_then(Value::as_str)
            .unwrap_or("skip")
    );
    println!(
        "reason      : {}",
        verdict.get("reason").and_then(Value::as_str).unwrap_or("")
    );
    println!(
        "source      : {}",
        verdict.get("source").and_then(Value::as_str).unwrap_or("")
    );
    println!(
        "duration    : {} ms",
        verdict.get("ms").and_then(Value::as_u64).unwrap_or(0)
    );
    println!(
        "skips-so-far: {}",
        st.get("consecutive_skips")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    );
    println!(
        "errors-so-far: {}",
        st.get("consecutive_errors")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    );
    if let Some(err) = verdict
        .get("error")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        println!("error       : {err}");
    }
    let body = gate::format_context(verdict.get("context"));
    if !body.is_empty() {
        println!("context     :\n{body}");
    }
    println!("(dry run — no state or log written)");
    0
}

pub fn cmd_status(as_json: bool) -> i32 {
    let home = core::home();
    let main_log = home.join("log.jsonl");
    if core::log_files(&home).is_empty() {
        if as_json {
            let empty = json!({"gates": {}, "open_circuits": [], "alerts": []});
            println!(
                "{}",
                serde_json::to_string_pretty(&empty).unwrap_or_default()
            );
            return 0;
        }
        println!("no log yet at {}", main_log.display());
        return 0;
    }

    #[derive(Default)]
    struct GateAgg {
        run: u64,
        skip: u64,
        error: u64,
        ms: u64,
        last: String,
    }

    let mut agg: BTreeMap<String, GateAgg> = BTreeMap::new();
    let mut alerts: Vec<Value> = Vec::new();

    core::scan_log_rows(&home, |row_val| {
        let Some(row) = row_val.as_object() else {
            return;
        };
        let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "alert" {
            alerts.push(row_val);
            return;
        }
        if kind != "gate" {
            return;
        }
        let Some(gate_name) = row
            .get("gate")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let g = agg.entry(gate_name.to_string()).or_default();
        match row.get("decision").and_then(Value::as_str) {
            Some("run") => g.run += 1,
            Some("skip") => g.skip += 1,
            _ => g.error += 1,
        }
        if row
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        {
            g.error += 1;
        }
        if let Some(ms) = row.get("ms").and_then(Value::as_u64) {
            g.ms += ms;
        }
        if let Some(ts) = row
            .get("ts")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            g.last = ts.to_string();
        }
    });

    let now = core::now_epoch_f64();
    let mut open_circuits: Vec<(String, f64, String)> = Vec::new();
    let mut gate_state_files: BTreeMap<String, PathBuf> = BTreeMap::new();
    if let Ok(entries) = fs::read_dir(home.join("state")) {
        for path in entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json"))
        {
            if let Some(Value::Object(obj)) = core::read_json(&path) {
                if obj.contains_key("last_decision") || obj.contains_key("consecutive_errors") {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        gate_state_files.insert(stem.to_string(), path);
                    }
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(home.join("internal").join("gates")) {
        for path in entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json"))
        {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                gate_state_files.insert(stem.to_string(), path);
            }
        }
    }
    for (stem, path) in gate_state_files {
        let Some(Value::Object(st)) = core::read_json(&path) else {
            continue;
        };
        let until = st.get("not_before").and_then(Value::as_f64).unwrap_or(0.0);
        let errs = st
            .get("consecutive_errors")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if until > now && errs > 0 {
            let last_err = st
                .get("last_error")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            open_circuits.push((stem, until, last_err));
        }
    }

    let open_names: HashSet<&str> = open_circuits.iter().map(|(n, _, _)| n.as_str()).collect();
    let filtered_alerts: Vec<Value> = alerts
        .into_iter()
        .filter(|row| {
            let is_open_dup = row.get("code").and_then(Value::as_str) == Some("circuit_open")
                && row
                    .get("gate")
                    .and_then(Value::as_str)
                    .is_some_and(|g| open_names.contains(g));
            !is_open_dup
        })
        .collect();
    let start_idx = filtered_alerts.len().saturating_sub(5);
    let recent_alerts = &filtered_alerts[start_idx..];

    if as_json {
        let mut gates_out = Map::new();
        for (name, g) in &agg {
            let n = g.run + g.skip;
            let skip_rate = if n > 0 {
                let r = (g.skip as f64 / n as f64 * 10000.0).round() / 10000.0;
                json!(r)
            } else {
                Value::Null
            };
            let avg_ms = g.ms.checked_div(n).map(|v| json!(v)).unwrap_or(Value::Null);
            gates_out.insert(
                name.clone(),
                json!({
                    "run": g.run,
                    "skip": g.skip,
                    "error": g.error,
                    "skip_rate": skip_rate,
                    "avg_ms": avg_ms,
                    "last": g.last,
                }),
            );
        }
        let circuits_out: Vec<Value> = open_circuits
            .iter()
            .map(|(name, until, last_err)| {
                json!({
                    "gate": name,
                    "retry_after": core::iso(Some(*until)),
                    "last_error": last_err,
                })
            })
            .collect();
        let out = json!({
            "gates": gates_out,
            "open_circuits": circuits_out,
            "alerts": recent_alerts,
        });
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        return 0;
    }

    println!(
        "{:28} {:>5} {:>5} {:>6} {:>4} {:>7}  last",
        "gate", "run", "skip", "skip%", "err", "avg ms"
    );
    for (name, g) in &agg {
        let n = g.run + g.skip;
        let pct = if n > 0 {
            format!("{:.0}%", 100.0 * (g.skip as f64) / (n as f64))
        } else {
            "-".to_string()
        };
        let avg =
            g.ms.checked_div(n)
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".to_string());
        println!(
            "{name:28} {:5} {:5} {pct:>6} {:4} {avg:>7}  {}",
            g.run, g.skip, g.error, g.last
        );
    }
    if !open_circuits.is_empty() {
        println!("\n⚠ circuit open (门控连续失败后已暂停):");
        for (name, until, last_error) in &open_circuits {
            println!(
                "  {name:28} retry after {}  {}",
                core::iso(Some(*until)),
                core::truncate_head_chars(last_error, 80)
            );
        }
    }
    if !recent_alerts.is_empty() {
        println!("\n最近告警（log.jsonl，最多 5 条）:");
        for row in recent_alerts {
            let target = row
                .get("name")
                .or_else(|| row.get("gate"))
                .or_else(|| row.get("server"))
                .or_else(|| row.get("job"))
                .and_then(Value::as_str)
                .unwrap_or("-");
            let detail = row
                .get("error")
                .or_else(|| row.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let ts = row.get("ts").and_then(Value::as_str).unwrap_or("-");
            let code = row.get("code").and_then(Value::as_str).unwrap_or("?");
            println!(
                "  {:19}  {code:32} {target:16} {}",
                core::truncate_head_chars(ts, 19),
                core::truncate_head_chars(detail, 70)
            );
        }
    }
    0
}

pub fn cmd_commit(gate_name: &str, cursor: Option<String>, admit: bool) -> i32 {
    if !gate::gate_state_path(gate_name).exists() {
        if let Err(err) = gate::resolve_gate(gate_name) {
            eprintln!("{err}");
            return 1;
        }
    }
    let mut cleared = false;
    let last_admit;
    {
        let _guard = core::file_lock(&format!("gate-{gate_name}"));
        let mut st = gate::load_gate_state(gate_name);
        if admit {
            st.insert("last_admit_at".to_string(), json!(core::now_epoch_f64()));
            let had_nb = st
                .remove("not_before")
                .and_then(|v| v.as_f64())
                .is_some_and(|v| v > 0.0);
            let had_err = st
                .get("consecutive_errors")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                > 0;
            cleared = had_nb || had_err;
            st.remove("consecutive_errors");
            st.remove("last_error");
        }
        if let Some(ref c) = cursor {
            st.insert("cursor".to_string(), json!(c));
        }
        last_admit = st.get("last_admit_at").and_then(Value::as_f64);
        gate::save_gate_state(gate_name, &st);
    }
    println!(
        "{}",
        json!({
            "committed": true,
            "gate": gate_name,
            "cursor": cursor,
            "last_admit_at": core::iso(last_admit),
            "circuit_cleared": cleared,
        })
    );
    0
}

pub fn cmd_gate(cmd: GateCommands) -> i32 {
    match cmd {
        GateCommands::Init {
            template,
            name,
            force,
        } => {
            let gate_name = name.unwrap_or_else(|| template.clone());
            match gate::write_template(&template, &gate_name, force) {
                Ok(path) => {
                    println!("gate template written: {}", path.display());
                    println!(
                        "next: edit {} and run `okron check {gate_name}`",
                        path.display()
                    );
                    0
                }
                Err(err) => {
                    eprintln!("{err}");
                    1
                }
            }
        }
    }
}
