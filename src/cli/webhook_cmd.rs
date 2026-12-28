//! Webhook 密钥初始化、事件查看、裁剪、重放与服务启动命令。

use super::args::WebhookCommands;
use crate::{agents, webhook};
use serde_json::json;

pub fn cmd_webhook(cmd: WebhookCommands) -> i32 {
    let res: Result<(), String> = (|| match cmd {
        WebhookCommands::Init { job } => {
            let path = webhook::init_key(job.as_deref())?;
            println!("webhook key: {}", path.display());
            Ok(())
        }
        WebhookCommands::Events { job, status, limit } => {
            if limit < 1 {
                return Err("--limit must be >= 1".to_string());
            }
            let status = status.filter(|s| !s.is_empty());
            if let Some(ref st) = status {
                if st.len() > 32
                    || !st
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    return Err(format!("bad event status filter {st:?}"));
                }
            }
            let rows = webhook::open_queue()?
                .recent_with_status(job.as_deref(), status.as_deref(), limit as usize)
                .map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&rows).unwrap_or_default()
            );
            Ok(())
        }
        WebhookCommands::Prune { keep, job, dry_run } => {
            if keep < 0 {
                return Err("keep must be >= 0".to_string());
            }
            let result = webhook::open_queue()?
                .prune(keep as usize, job.as_deref(), dry_run)
                .map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&result).unwrap_or_default()
            );
            Ok(())
        }
        WebhookCommands::Retry {
            event_id,
            all_dead,
            job,
            limit,
        } => {
            if let Some(ref j) = job {
                if !agents::name_re().is_match(j) {
                    return Err(format!("bad job name {j:?}"));
                }
            }
            if all_dead {
                if event_id.is_some() {
                    return Err("cannot combine <event_id> with --all-dead".to_string());
                }
                if !(1..=10_000).contains(&limit) {
                    return Err("--limit must be between 1 and 10000".to_string());
                }
                let n = webhook::open_queue()?
                    .retry_all_dead(job.as_deref(), limit as usize)
                    .map_err(|e| e.to_string())?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "retried": n,
                        "all_dead": true,
                        "job": job,
                        "limit": limit,
                    }))
                    .unwrap_or_default()
                );
                return Ok(());
            }
            let Some(event_id) = event_id else {
                return Err("provide <event_id> or --all-dead".to_string());
            };
            let n = webhook::open_queue()?
                .retry(job.as_deref(), &event_id)
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err(format!(
                    "no retryable dead/interrupted event {event_id:?} found{}",
                    job.as_deref()
                        .map(|j| format!(" for job {j:?}"))
                        .unwrap_or_default()
                ));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "retried": n,
                    "event_id": event_id,
                    "job": job,
                }))
                .unwrap_or_default()
            );
            Ok(())
        }
        WebhookCommands::Serve {
            port,
            workers,
            secret_file,
        } => webhook::serve(port, workers, secret_file.as_deref()),
    })();
    match res {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("okron: {err}");
            2
        }
    }
}
