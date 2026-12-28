//! 任务管理、tick 调度执行与运行记录裁剪命令。

use super::args::{JobCommands, RunsCommands};
use crate::{core, jobs};
use serde_json::{json, Map, Value};

pub fn cmd_job(cmd: JobCommands) -> i32 {
    match cmd {
        JobCommands::List => {
            let list = jobs::load_all(false);
            if list.is_empty() {
                println!("no jobs registered (okron job add ...)");
                return 0;
            }
            for j in &list {
                println!("{}", jobs::summary(j));
            }
            0
        }
        JobCommands::Show { name } => match jobs::load(&name) {
            Ok(j) => {
                println!("{}", serde_json::to_string_pretty(&j).unwrap_or_default());
                0
            }
            Err(err) => {
                eprintln!("{err}");
                1
            }
        },
        JobCommands::Remove { name } => {
            println!(
                "{}",
                if jobs::remove(&name) {
                    "removed"
                } else {
                    "not found"
                }
            );
            0
        }
        JobCommands::Pause { name } => match jobs::set_enabled(&name, false) {
            Ok(spec) => {
                println!(
                    "{} paused",
                    spec.get("name").and_then(Value::as_str).unwrap_or(&name)
                );
                0
            }
            Err(err) => {
                eprintln!("{err}");
                1
            }
        },
        JobCommands::Resume { name } => match jobs::set_enabled(&name, true) {
            Ok(spec) => {
                println!(
                    "{} enabled",
                    spec.get("name").and_then(Value::as_str).unwrap_or(&name)
                );
                0
            }
            Err(err) => {
                eprintln!("{err}");
                1
            }
        },
        JobCommands::Add {
            name,
            schedule,
            timezone,
            after_agent,
            webhook_source,
            gate: gate_name,
            agent,
            prompt,
            timeout,
            notify_cmd,
            allow_write,
            mcp: mcp_servers,
            require_mcp,
            max_retries,
            retry_backoff,
            retry_jitter,
            filter_event,
            filter_action,
            filter_branch,
            filter_path,
            filter_label,
            filter_comment,
            exclude_event,
            exclude_action,
            exclude_branch,
            exclude_path,
            exclude_label,
            exclude_comment,
            webhook_rate_per_min,
        } => {
            let mut spec = Map::new();
            spec.insert("name".to_string(), json!(name));
            spec.insert("schedule".to_string(), json!(schedule));
            if let Some(aa) = after_agent {
                spec.insert("after_agent".to_string(), json!(aa));
            }
            if let Some(ws) = webhook_source {
                spec.insert("webhook_source".to_string(), json!(ws));
            }
            if let Some(tz) = timezone {
                spec.insert("timezone".to_string(), json!(tz));
            }
            let mut filter = Map::new();
            for (key, values) in [
                ("events", filter_event),
                ("actions", filter_action),
                ("branches", filter_branch),
                ("paths", filter_path),
                ("labels", filter_label),
                ("comment_contains", filter_comment),
                ("exclude_events", exclude_event),
                ("exclude_actions", exclude_action),
                ("exclude_branches", exclude_branch),
                ("exclude_paths", exclude_path),
                ("exclude_labels", exclude_label),
                ("exclude_comment_contains", exclude_comment),
            ] {
                if let Some(vals) = values {
                    if !vals.is_empty() {
                        filter.insert(key.to_string(), json!(vals));
                    }
                }
            }
            if !filter.is_empty() {
                spec.insert("webhook_filter".to_string(), Value::Object(filter));
            }
            if let Some(g) = gate_name {
                spec.insert("gate".to_string(), json!(g));
            }
            if let Some(a) = agent {
                spec.insert("agent".to_string(), json!(a));
            }
            spec.insert("prompt".to_string(), json!(prompt));
            if let Some(t) = timeout {
                spec.insert("timeout_s".to_string(), json!(t));
            }
            if let Some(nc) = notify_cmd {
                spec.insert("notify_command".to_string(), json!(nc));
            }
            spec.insert("allow_write".to_string(), json!(allow_write));
            if let Some(vals) = mcp_servers {
                if !vals.is_empty() {
                    spec.insert("mcp".to_string(), json!(vals));
                }
            }
            if let Some(vals) = require_mcp {
                if !vals.is_empty() {
                    spec.insert("require_mcp".to_string(), json!(vals));
                }
            }
            if let Some(n) = max_retries {
                spec.insert("max_retries".to_string(), json!(n));
            }
            if let Some(n) = retry_backoff {
                spec.insert("retry_backoff_s".to_string(), json!(n));
            }
            if let Some(n) = retry_jitter {
                spec.insert("retry_jitter_s".to_string(), json!(n));
            }
            if let Some(n) = webhook_rate_per_min {
                spec.insert("webhook_rate_per_min".to_string(), json!(n));
            }

            match jobs::add(&spec) {
                Ok(saved) => {
                    let raw = saved
                        .get("schedule")
                        .and_then(Value::as_object)
                        .and_then(|s| s.get("raw"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    println!(
                        "job {} registered ({raw})",
                        saved.get("name").and_then(Value::as_str).unwrap_or("")
                    );
                    0
                }
                Err(err) => {
                    eprintln!("{err}");
                    2
                }
            }
        }
        JobCommands::Run { name, force } => {
            let job = match jobs::load(&name) {
                Ok(j) => j,
                Err(err) => {
                    eprintln!("{err}");
                    return 1;
                }
            };
            match jobs::run_job_locked(&job, force, None, None, None) {
                Ok(None) => {
                    println!("job {name} is already running (locked); nothing started");
                    1
                }
                Ok(Some(rec)) => {
                    let out = json!({
                        "run_id": rec.get("run_id"),
                        "status": rec.get("status"),
                        "exit": rec.get("exit"),
                        "ms": rec.get("ms"),
                        "gate": rec.get("gate"),
                    });
                    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
                    if let Some(st_out) = rec
                        .get("stdout_tail")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        let (tail, _) = core::truncate_tail_chars(st_out, 2000);
                        println!("--- stdout ---\n{tail}");
                    }
                    if let Some(st_err) = rec
                        .get("stderr_tail")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        let (tail, _) = core::truncate_tail_chars(st_err, 1000);
                        println!("--- stderr ---\n{tail}");
                    }
                    let st = rec.get("status").and_then(Value::as_str).unwrap_or("");
                    if st == "ok" || st == "skipped" {
                        0
                    } else {
                        1
                    }
                }
                Err(err) => {
                    eprintln!("{err}");
                    1
                }
            }
        }
        JobCommands::Logs { name, limit } => {
            if limit < 1 {
                eprintln!("okron: --limit must be >= 1");
                return 2;
            }
            let rows = jobs::recent_runs(name.as_deref(), limit as usize);
            if rows.is_empty() {
                println!("no runs yet");
                return 0;
            }
            for rec in rows {
                let rid = rec.get("run_id").and_then(Value::as_str).unwrap_or("?");
                let st = rec.get("status").and_then(Value::as_str).unwrap_or("?");
                let g = rec
                    .get("gate")
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("decision"))
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let ex = rec
                    .get("exit")
                    .map(|v| {
                        if v.is_null() {
                            "None".to_string()
                        } else {
                            v.to_string()
                        }
                    })
                    .unwrap_or_else(|| "None".to_string());
                let ms = rec.get("ms").and_then(Value::as_u64).unwrap_or(0);
                println!("{rid:34} {st:8} gate={g:5} exit={ex} {ms}ms");
            }
            0
        }
    }
}

pub fn cmd_tick(now: Option<&str>, quiet: bool) -> i32 {
    let parsed_now = if let Some(raw) = now {
        match core::parse_iso_local(raw) {
            Ok(dt) => Some(dt),
            Err(err) => {
                eprintln!("okron: invalid --now {err}");
                return 2;
            }
        }
    } else {
        None
    };
    let done = jobs::tick(parsed_now, None);
    if quiet {
        return 0;
    }
    for rec in &done {
        let jname = rec.get("job").and_then(Value::as_str).unwrap_or("?");
        let st = rec.get("status").and_then(Value::as_str).unwrap_or("?");
        let g = rec
            .get("gate")
            .and_then(Value::as_object)
            .and_then(|o| o.get("decision"))
            .and_then(Value::as_str)
            .unwrap_or("-");
        println!("{jname}: {st} ({g})");
    }
    if done.is_empty() {
        println!("no due jobs");
    }
    0
}

pub fn cmd_runs(cmd: RunsCommands) -> i32 {
    match cmd {
        RunsCommands::Prune {
            keep,
            max_age_days,
            job,
            dry_run,
        } => {
            if keep < 0 {
                eprintln!("okron: --keep must be >= 0");
                return 2;
            }
            let max_age = match max_age_days {
                Some(n) if !(0..=3650).contains(&n) => {
                    eprintln!("okron: --max-age-days must be between 0 and 3650");
                    return 2;
                }
                Some(n) => n as u64,
                None => core::runs_max_age_days(),
            };
            match jobs::prune_runs_with(keep as usize, max_age, job.as_deref(), dry_run) {
                Ok(result) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&result).unwrap_or_default()
                    );
                    0
                }
                Err(err) => {
                    eprintln!("{err}");
                    2
                }
            }
        }
    }
}
