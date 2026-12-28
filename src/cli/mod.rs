//! Okron 命令行入口模块：参数定义与各领域子命令拆分至子模块。

mod agent_cmd;
pub mod args;
mod gate_cmd;
mod job_cmd;
mod mcp_cmd;
mod ops_cmd;
mod webhook_cmd;

pub use args::{
    AgentAddArgs, AgentCommands, AuditCommands, BackendArg, BrokerCommands, Cli, Commands,
    CommonServiceArgs, CompletionShell, ConfigCommands, GateCommands, JobCommands, McpCommands,
    RunsCommands, SandboxCommands, ServiceCommands, TargetArg, WebhookCommands,
};

use crate::core;
use clap::Parser;
use std::time::Duration;

pub fn run_from_args<I, T>(itr: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let code = run_from_args_inner(itr);
    core::flush_alert_hooks(Duration::from_secs(12));
    code
}

fn run_from_args_inner<I, T>(itr: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let cli = match Cli::try_parse_from(itr) {
        Ok(c) => c,
        Err(err) => {
            let code = err.exit_code();
            let _ = err.print();
            return code;
        }
    };

    if let Some(home_dir) = cli.home {
        core::set_home_override(Some(home_dir));
    }

    match cli.command {
        Commands::Run { gate, protocol } => gate_cmd::cmd_run(&gate, protocol.as_deref()),
        Commands::Check { gate, env } => gate_cmd::cmd_check(&gate, env),
        Commands::Status { json } => gate_cmd::cmd_status(json),
        Commands::Commit {
            gate,
            cursor,
            admit,
        } => gate_cmd::cmd_commit(&gate, cursor, admit),
        Commands::Gate { cmd } => gate_cmd::cmd_gate(cmd),
        Commands::Agent { cmd } => agent_cmd::cmd_agent(cmd),
        Commands::Mcp { cmd } => mcp_cmd::cmd_mcp(cmd),
        Commands::Call {
            server,
            tool,
            args,
            allow_write,
            timeout,
            output,
            max_output,
        } => mcp_cmd::cmd_call(
            &server,
            &tool,
            args.as_deref(),
            allow_write,
            timeout,
            output.as_deref(),
            max_output,
        ),
        Commands::Job { cmd } => job_cmd::cmd_job(cmd),
        Commands::Tick { now, quiet } => job_cmd::cmd_tick(now.as_deref(), quiet),
        Commands::Runs { cmd } => job_cmd::cmd_runs(cmd),
        Commands::Webhook { cmd } => webhook_cmd::cmd_webhook(cmd),
        Commands::Service { cmd } => ops_cmd::cmd_service(cmd),
        Commands::Completions {
            shell,
            install,
            shell_opt,
            dir,
        } => ops_cmd::cmd_completions(shell, install, shell_opt, dir.as_deref()),
        Commands::Init => ops_cmd::cmd_init(),
        Commands::Config { cmd } => ops_cmd::cmd_config(cmd),
        Commands::Broker { cmd } => ops_cmd::cmd_broker(cmd),
        Commands::Sandbox { cmd } => ops_cmd::cmd_sandbox(cmd),
        Commands::Metrics => ops_cmd::cmd_metrics(),
        Commands::Audit { cmd } => ops_cmd::cmd_audit(cmd),
        Commands::Doctor { probe } => ops_cmd::cmd_doctor(probe),
    }
}
