//! Okron 命令行解析、详尽帮助手册、Shell 命令补全安装与各子命令入口。

use crate::service::{ServiceBackend, ServiceOptions, ServiceTarget};
use crate::{agents, call, core, gate, hub, jobs, mcp, metrics, service, webhook};
use chrono::Local;
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{generate, Shell};
use serde_json::{json, Map, Value};
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ROOT_ABOUT: &str = "本地零 Token 门控（Gate）驱动的 AI Agent 定时与 Webhook 任务编排器。\n\
将「何时触发 (schedule) + 该不该跑 (gate, $0 探针) + 谁来执行 (agent) + 用哪些工具 (mcp)」\n\
绑定为单一流水线：平时由轻量门控静默巡检零 Token 开销，检测到真实变更或合法签名事件时才唤醒 Agent。";

const ROOT_AFTER_HELP: &str = "典型工作流示例:\n  \
  1. 初始化与环境自检:\n     \
     okron init && okron doctor\n  \
  2. 注册 Agent（支持内置预设 claude / codex / hermes / hermes-acp / opencode-acp 等）:\n     \
     okron agent add coder --preset opencode-acp --mcp-hub agent --permission-policy read\n  \
  3. 注册 MCP 工具服务并在门控中单次只读调用:\n     \
     okron mcp add github --url https://api.githubcopilot.com/mcp/\n     \
     okron call github list_issues --args '{\"state\":\"open\"}'\n  \
  4. 编排定时或 Webhook 任务:\n     \
     okron job add triage --schedule '*/15 * * * *' --gate inbox --agent coder --prompt '处理新工单'\n     \
     okron job add pr-hook --schedule webhook --webhook-source github --after-agent replace --agent coder --prompt '评审 PR'\n  \
  5. 注册系统后台自启服务（Linux systemd / macOS launchd）并查看运行状态:\n     \
     okron service enable && okron service status\n     \
     okron status\n  \
  6. 安装当前 Shell 的 Tab 命令自动补全:\n     \
     okron completions --install";

#[derive(Parser, Debug)]
#[command(
    name = "okron",
    version,
    about = ROOT_ABOUT,
    after_help = ROOT_AFTER_HELP,
    arg_required_else_help = true,
    propagate_version = true
)]
pub struct Cli {
    /// 指定状态与配置目录（默认 ~/.okron，兼容回退 ~/.okcron、~/.okdokit；仅限子命令前使用）
    #[arg(long = "home", value_name = "DIR", global = false)]
    pub home: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Commands {
    /// 执行指定门控（Gate）并写入状态与日志，按调度器协议输出放行/跳过结果
    #[command(
        after_help = "示例:\n  okron run inbox\n  okron run inbox --protocol exit\n  okron run inbox --protocol json"
    )]
    Run {
        /// 门控名称（在 $OKRON_GATE_DIRS 或 ~/.okron/gates 中解析同名脚本/目录）
        gate: String,
        /// 输出协议：hermes 输出 {\"wakeAgent\":bool}；exit 以退出码 0=放行 / 10=跳过；json 输出完整裁决
        #[arg(short = 'p', long = "protocol", value_parser = ["hermes", "exit", "json"])]
        protocol: Option<String>,
    },

    /// 试跑门控脚本（Dry-run）：展示裁决、耗时、跳过计数与注入上下文，不改写任何状态或日志
    #[command(
        after_help = "示例:\n  okron check inbox\n  okron check inbox --env CHECK_URL=http://127.0.0.1:8080/status\n  okron check feed --env FEED_URL=file:///tmp/feed.xml"
    )]
    Check {
        /// 门控名称
        gate: String,
        /// 额外环境变量 K=V（可多次传入，仅本次试跑生效）
        #[arg(long = "env", value_name = "K=V", action = clap::ArgAction::Append)]
        env: Option<Vec<String>>,
    },

    /// 查看所有门控的放行/跳过率统计表、断路器打开状态及最近告警
    #[command(after_help = "示例:\n  okron status\n  okron status --json")]
    Status {
        /// 输出机器可读的结构化 JSON（包含 gates、open_circuits、alerts）
        #[arg(long)]
        json: bool,
    },

    /// 手工推进门控水位游标（cursor）或人工确认放行并重置已打开的断路器
    #[command(
        after_help = "示例:\n  okron commit inbox --cursor 'id_9821'\n  okron commit inbox --admit"
    )]
    Commit {
        /// 门控名称
        gate: String,
        /// 写入门控状态的新游标值（下次门控通过 OKRON_CURSOR 读取）
        #[arg(long)]
        cursor: Option<String>,
        /// 记录人工放行时间戳并立即闭合该门控的错误断路器
        #[arg(long)]
        admit: bool,
    },

    /// 管理 AI Agent 执行器（支持传统 CLI 子进程与内嵌 ACP JSON-RPC 会话协议）
    #[command(
        after_help = "示例:\n  okron agent add claude --preset claude\n  okron agent add oc --preset opencode-acp --mcp-hub agent --permission-policy auto --allow-command 'git status*'\n  okron agent list\n  okron agent test oc --exec --prompt 'ping'"
    )]
    Agent {
        #[command(subcommand)]
        cmd: AgentCommands,
    },

    /// 管理 MCP 工具服务器定义，或启动内置 MCP Hub 聚合网关（无需外部 Python/Node SDK）
    #[command(
        after_help = "示例:\n  okron mcp add fs --command npx --args '[\"-y\",\"@modelcontextprotocol/server-filesystem\",\".\"]'\n  okron mcp add remote --url https://example.com/mcp --header 'Authorization: Bearer xxx'\n  okron mcp list\n  okron mcp serve --profile gate"
    )]
    Mcp {
        #[command(subcommand)]
        cmd: McpCommands,
    },

    /// 管理定时（Cron / Interval）与事件触发（Webhook）任务，手动触发或查看执行日志
    #[command(
        after_help = "示例:\n  okron job add digest --schedule '0 9 * * 1-5' --gate news --agent claude --prompt '汇总今日要闻'\n  okron job add review --schedule webhook --webhook-source codeup --after-agent merge --agent oc --prompt '审查变更'\n  okron job add pr --schedule webhook --webhook-source github --filter-event pull_request --filter-action opened,synchronize --filter-branch main --agent oc --prompt '评审 PR'\n  okron job add digest --schedule '*/10 * * * *' --gate inbox --agent coder --prompt '处理工单' --max-retries 2 --retry-backoff 30\n  okron job list\n  okron job run digest --force\n  okron job logs digest --limit 20"
    )]
    Job {
        #[command(subcommand)]
        cmd: JobCommands,
    },

    /// 初始化内置门控模板或管理门控
    #[command(
        after_help = "示例:\n  okron gate init basic --name my-check\n  okron gate init git-changes --name repo-watch\n  okron gate init http-json --name site-watch\n  okron check repo-watch"
    )]
    Gate {
        #[command(subcommand)]
        cmd: GateCommands,
    },

    /// 管理本地运维配置（alert_command / runs_keep / sampling_command / broker_socket / gate_sandbox / hook_sandbox，存储于 $OKRON_HOME/config.json）
    #[command(
        after_help = "示例:\n  okron config show\n  okron config set alert_command 'curl -fsS -X POST https://example.com/hook -d @-'\n  okron config set runs_keep 200\n  okron config set sampling_command 'python3 sampler.py'\n  okron config set broker_socket ~/.okron/run/broker.sock\n  okron config unset alert_command\n  okron config set gate_sandbox auto\n  okron config set hook_sandbox auto"
    )]
    Config {
        #[command(subcommand)]
        cmd: ConfigCommands,
    },

    /// 本地凭据 Broker：集中为 HTTP MCP 上游注入 secrets/OAuth，客户端不接触原始凭据
    #[command(
        after_help = "示例:\n  okron broker serve\n  okron broker serve --socket /tmp/okron-broker.sock\n  okron broker status\n  okron config set broker_socket ~/.okron/run/broker.sock"
    )]
    Broker {
        #[command(subcommand)]
        cmd: BrokerCommands,
    },

    /// 查看门控与钩子执行沙箱配置及后端可用性（gate_sandbox / hook_sandbox）
    #[command(
        after_help = "示例:\n  okron sandbox status\n  okron config set gate_sandbox auto\n  okron config set gate_sandbox off"
    )]
    Sandbox {
        #[command(subcommand)]
        cmd: SandboxCommands,
    },

    /// 以 Prometheus 文本格式输出本地指标（gates / jobs / webhook 队列与服务状态）
    #[command(
        after_help = "示例:\n  okron metrics\n  okron metrics | curl --data-binary @- http://prometheus:9091/metrics/job/okron"
    )]
    Metrics,

    /// 导出与过滤审计日志（log.jsonl 及轮转备份）
    #[command(
        after_help = "示例:\n  okron audit export --since 24h --kind alert\n  okron audit export --code circuit_open --gate inbox --limit 50\n  okron audit export --since 2026-12-01T00:00 --pretty\n  okron audit summary --since 24h"
    )]
    Audit {
        #[command(subcommand)]
        cmd: AuditCommands,
    },

    /// 单次调用已注册的 MCP 工具（专为门控脚本设计：默认强制只读、自动截断超大输出并审计）
    #[command(
        after_help = "退出码说明:\n  0 = 调用成功  1 = 参数或上游错误  2 = 写操作被安全策略拒绝  3 = 调用超时\n\n示例:\n  okron call github search_issues --args '{\"q\":\"is:open label:bug\"}' --timeout 15"
    )]
    Call {
        /// 已注册的 MCP 服务器名称
        server: String,
        /// 上游原始工具名称（无需带 server__ 前缀）
        tool: String,
        /// 传给工具的 JSON 对象参数（默认 {}）
        #[arg(long)]
        args: Option<String>,
        /// 允许调用读写型工具（在任务内运行时，任务本身也必须声明 --allow-write）
        #[arg(long = "allow-write")]
        allow_write: bool,
        /// 超时时间（秒，默认 20，也可由 OKRON_CALL_TIMEOUT 指定）
        #[arg(long, allow_hyphen_values = true)]
        timeout: Option<f64>,
    },

    /// 本机回环 Webhook 签名网关与 SQLite 持久化事件队列（支持 okron / github / gitlab / codeup）
    #[command(
        after_help = "示例:\n  okron webhook init\n  okron webhook init --job pr-hook\n  okron webhook serve --port 8787 --workers 4\n  okron webhook events --limit 20\n  okron webhook prune --keep 500"
    )]
    Webhook {
        #[command(subcommand)]
        cmd: WebhookCommands,
    },

    /// 检查并并发执行当前分钟所有到期的定时任务（供 systemd timer / launchd / cron 每分钟调用）
    #[command(after_help = "示例:\n  okron tick\n  okron tick --quiet")]
    Tick {
        /// 指定用于判定到期槽位的 ISO 时间（主要用于测试回放）
        #[arg(long)]
        now: Option<String>,
        /// 静默模式：没有到期任务或执行完成时不向 stdout 打印摘要
        #[arg(long)]
        quiet: bool,
    },

    /// 管理任务运行记录（裁剪历史 runs/<job>/*.json 快照，释放磁盘空间）
    #[command(
        after_help = "示例:\n  okron runs prune --keep 50\n  okron runs prune --job triage --keep 20 --dry-run"
    )]
    Runs {
        #[command(subcommand)]
        cmd: RunsCommands,
    },

    /// 系统后台服务管理：一键注册自启、启动、重启、停止与查看状态（支持 Linux systemd 与 macOS launchd）
    #[command(
        after_help = "说明:\n  Linux 默认管理用户级 systemd 单元 (~/.config/systemd/user/okron-tick.timer 与 okron-webhook.service)，\n  传入 --system 可管理系统级 /etc/systemd/system/ 服务；macOS 自动切换为 launchd LaunchAgents。\n\n示例:\n  okron service enable\n  okron service status\n  okron service restart --target webhook\n  okron service stop\n  okron service disable --remove\n  okron service enable --backend systemd --dry-run"
    )]
    Service {
        #[command(subcommand)]
        cmd: ServiceCommands,
    },

    /// 生成或自动安装 Shell 命令自动补全脚本（支持 zsh / bash / fish）
    #[command(
        after_help = "示例:\n  okron completions --install              # 自动检测当前 Shell 并安装到标准补全目录\n  okron completions --install --shell zsh  # 指定安装 Zsh 补全\n  okron completions zsh                    # 输出补全脚本到标准输出"
    )]
    Completions {
        /// 要生成的目标 Shell（若使用 --install 且未指定，则从 $SHELL 自动识别）
        #[arg(value_enum)]
        shell: Option<CompletionShell>,
        /// 自动将补全脚本写入当前用户的标准 Shell 补全目录
        #[arg(long)]
        install: bool,
        /// 与 --install 配合使用，显式指定 Shell 类型
        #[arg(long = "shell", value_enum)]
        shell_opt: Option<CompletionShell>,
        /// 自定义补全脚本安装目录（覆盖默认搜索路径）
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },

    /// 初始化状态目录树（创建 ~/.okron 下的 agents、gates、jobs、mcp、runs、secrets、state 等子目录）
    #[command(after_help = "示例:\n  okron init\n  okron --home /srv/okron init")]
    Init,

    /// 环境与运行健康体检：检查目录可写性、密钥 0600 权限、定时器心跳、Webhook 服务与损坏配置
    #[command(
        after_help = "示例:\n  okron doctor\n  okron doctor --probe    # 额外探测每个 MCP 上游连通性"
    )]
    Doctor {
        /// 额外探测每个已启用 MCP 上游的连通性与工具/资源/提示数量
        #[arg(long)]
        probe: bool,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl CompletionShell {
    fn to_clap_shell(self) -> Shell {
        match self {
            Self::Bash => Shell::Bash,
            Self::Zsh => Shell::Zsh,
            Self::Fish => Shell::Fish,
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum AgentCommands {
    /// 注册或覆盖一个 Agent 执行器定义（可基于 --preset 快速创建）
    Add(Box<AgentAddArgs>),
    /// 列出已注册的所有 Agent
    List,
    /// 以 JSON 格式查看单个 Agent 的完整配置
    Show {
        /// Agent 名称
        name: String,
    },
    /// 删除已注册的 Agent
    Remove {
        /// Agent 名称
        name: String,
    },
    /// 预览模板展开后的命令行与权限策略；加 --exec 可真实发起一次连通性测试
    Test {
        /// Agent 名称
        name: String,
        /// 真实拉起该 Agent 并发送测试提示词
        #[arg(long)]
        exec: bool,
        /// 测试时发送的提示词（默认 "ping"）
        #[arg(long, allow_hyphen_values = true)]
        prompt: Option<String>,
        /// ACP 协议下实时把 session/update 进度行打印到 stderr（不输出附件原始数据）
        #[arg(long)]
        stream: bool,
    },
}

#[derive(Args, Debug)]
pub struct AgentAddArgs {
    /// Agent 唯一名称（小写字母、数字、- 或 _）
    pub name: String,
    /// 内置预设模板：claude | codex | hermes | hermes-acp | opencode-acp | qoder-acp | echo
    #[arg(long, value_parser = ["claude", "codex", "hermes", "hermes-acp", "opencode-acp", "qoder-acp", "echo"])]
    pub preset: Option<String>,
    /// 可执行程序名或绝对路径（未传 --preset 时必填）
    #[arg(long)]
    pub command: Option<String>,
    /// 启动参数（可多次传入，或传 JSON 数组；CLI argv 模式需含 {{prompt}}）
    #[arg(long, action = clap::ArgAction::Append, allow_hyphen_values = true)]
    pub args: Option<Vec<String>>,
    /// CLI 模式下的提示词注入方式：argv（参数占位符）或 stdin（标准输入）
    #[arg(long = "prompt-mode", value_parser = ["argv", "stdin"])]
    pub prompt_mode: Option<String>,
    /// 交互协议：cli（一次性进程）或 acp（Agent Client Protocol JSON-RPC 会话）
    #[arg(long, value_parser = ["cli", "acp"])]
    pub protocol: Option<String>,
    /// ACP 会话初始化后请求的 session/set_mode 值（取决于具体 Agent 实现）
    #[arg(long = "permission-mode")]
    pub permission_mode: Option<String>,
    /// ACP 工具权限审批策略：read（默认只读）| write（无白名单时允许编辑与执行）| auto（按白名单匹配）| bypass（全放行）
    #[arg(long = "permission-policy", value_parser = ["read", "write", "auto", "bypass"])]
    pub permission_policy: Option<String>,
    /// ACP 权限白名单规则（在 policy=auto 或 policy=write 时生效：支持 kind:<glob>、tool:<glob>、command:<glob>）
    #[arg(long = "permission-allow", value_name = "PATTERN", action = clap::ArgAction::Append)]
    pub permission_allow: Option<Vec<String>>,
    /// `--permission-allow tool:<GLOB>` 的快捷写法
    #[arg(long = "allow-tool", value_name = "GLOB", action = clap::ArgAction::Append)]
    pub allow_tool: Option<Vec<String>>,
    /// `--permission-allow command:<GLOB>` 的快捷写法（仅匹配 kind=execute 的命令请求）
    #[arg(long = "allow-command", value_name = "GLOB", action = clap::ArgAction::Append)]
    pub allow_command: Option<Vec<String>>,
    /// 附加环境变量 K=V（可多次传入）
    #[arg(long, action = clap::ArgAction::Append)]
    pub env: Vec<String>,
    /// 工作目录（支持 {{job}} 等模板变量）
    #[arg(long)]
    pub cwd: Option<String>,
    /// 单次执行超时秒数（默认 1800）
    #[arg(long, allow_hyphen_values = true)]
    pub timeout: Option<i64>,
    /// 为 ACP 会话自动挂载本地 Okron MCP Hub：gate（仅只读工具）或 agent（全部工具）
    #[arg(long = "mcp-hub", value_parser = ["gate", "agent"])]
    pub mcp_hub: Option<String>,
    /// 备注说明
    #[arg(long)]
    pub description: Option<String>,
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum McpCommands {
    /// 注册一个 stdio 或 Streamable HTTP 上游 MCP 服务器（默认标记为只读）
    Add {
        /// 服务器名称（小写字母、数字、- 或 _，不可包含双下划线 `__`）
        name: String,
        /// stdio 传输的启动命令
        #[arg(long)]
        command: Option<String>,
        /// stdio 启动参数（可多次传入或传 JSON 数组）
        #[arg(long, action = clap::ArgAction::Append, allow_hyphen_values = true)]
        args: Option<Vec<String>>,
        /// Streamable HTTP 传输的端点 URL
        #[arg(long)]
        url: Option<String>,
        /// 传输协议：stdio 或 http（默认根据 --command / --url 自动推断）
        #[arg(long, value_parser = ["stdio", "http"])]
        transport: Option<String>,
        /// 传给 stdio 上游的环境变量 K=V（敏感凭据建议放入 ~/.okron/secrets/<name>.json）
        #[arg(long, action = clap::ArgAction::Append)]
        env: Vec<String>,
        /// 传给 http 上游的请求头 'Name: value'
        #[arg(long, action = clap::ArgAction::Append)]
        header: Vec<String>,
        /// 将该服务器标记为读写型（门控 profile=gate 与默认 okron call 将自动屏蔽其写操作）
        #[arg(long = "read-write")]
        read_write: bool,
        /// 备注说明
        #[arg(long)]
        description: Option<String>,
        /// 连接/握手超时秒数（0.1..3600，默认沿用 Hub 全局 OKRON_HUB_CONNECT_TIMEOUT）
        #[arg(long = "connect-timeout", allow_hyphen_values = true)]
        connect_timeout: Option<f64>,
        /// 单次工具调用超时秒数（0.1..3600，默认沿用 Hub 全局 OKRON_HUB_CALL_TIMEOUT）
        #[arg(long = "call-timeout", allow_hyphen_values = true)]
        call_timeout: Option<f64>,
        /// OAuth 2.0 令牌端点（HTTP 上游；配合 `okron mcp oauth <name>` 获取/刷新令牌）
        #[arg(long = "oauth-token-url")]
        oauth_token_url: Option<String>,
        /// OAuth 2.0 授权端点（提供后 `mcp oauth` 使用 PKCE 浏览器登录流程）
        #[arg(long = "oauth-authorization-url")]
        oauth_authorization_url: Option<String>,
        /// OAuth 2.0 Issuer URL（自动发现 authorization/token 端点）
        #[arg(long = "oauth-issuer")]
        oauth_issuer: Option<String>,
        /// OAuth 2.0 客户端 ID
        #[arg(long = "oauth-client-id")]
        oauth_client_id: Option<String>,
        /// OAuth 2.0 Scope（可多次传入）
        #[arg(long = "oauth-scopes", action = clap::ArgAction::Append)]
        oauth_scopes: Option<Vec<String>>,
        /// OAuth 2.0 回调地址（默认自动绑定 127.0.0.1 随机端口）
        #[arg(long = "oauth-redirect-uri")]
        oauth_redirect_uri: Option<String>,
    },
    /// 列出已注册的所有 MCP 服务器
    List,
    /// 删除指定的 MCP 服务器定义
    Remove {
        /// 服务器名称
        name: String,
    },
    /// 为 HTTP MCP 上游执行 OAuth 2.0 登录/令牌刷新（client_credentials / PKCE 授权码 / refresh_token）
    #[command(
        name = "oauth",
        after_help = "示例:\n  okron mcp oauth remote --client-secret xxx\n  okron mcp oauth remote --refresh-token xxx\n  okron mcp oauth remote --no-browser"
    )]
    OAuth {
        /// 已注册的服务器名称
        name: String,
        /// OAuth client_secret（保存到 0600 的 secrets/<name>.oauth.json）
        #[arg(long = "client-secret")]
        client_secret: Option<String>,
        /// 使用 refresh_token 换取新 access_token（非交互）
        #[arg(long = "refresh-token")]
        refresh_token: Option<String>,
        /// PKCE 授权流程不自动打开浏览器（仅打印 URL）
        #[arg(long = "no-browser")]
        no_browser: bool,
    },
    /// 在 stdio 上启动内置 MCP Hub 聚合服务器，统一代理所有已注册上游并以 `<server>__<tool>` 命名空间暴露
    Serve {
        /// 暴露视图：agent 暴露全部工具；gate 严格过滤并拒绝非只读服务器与写工具
        #[arg(long, default_value = "agent", value_parser = ["agent", "gate"])]
        profile: String,
    },
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum JobCommands {
    /// 注册或更新一个任务（绑定触发计划 + 可选门控 + 目标 Agent + 提示词）
    Add {
        /// 任务名称
        name: String,
        /// 触发方式：5 段 Cron（如 '*/30 * * * *'）、Cron 宏（@hourly/@daily/@weekly/@monthly/@yearly）、固定间隔（如 'every 15m'）或 'webhook'
        #[arg(long)]
        schedule: String,
        /// Cron 调度使用的 IANA 时区（如 Asia/Shanghai、America/New_York、UTC；缺省跟随系统本地时区）
        #[arg(long, value_name = "IANA")]
        timezone: Option<String>,
        /// Webhook 并发到达策略：queue（逐条排队）| merge（合并批次）| replace（取消旧轮次，需 ACP）
        #[arg(long = "after-agent", value_parser = ["queue", "merge", "replace"])]
        after_agent: Option<String>,
        /// Webhook 验签来源格式：okron（默认 HMAC+时间戳）| github | gitlab | codeup
        #[arg(long = "webhook-source", value_parser = ["okron", "github", "gitlab", "codeup"])]
        webhook_source: Option<String>,
        /// 前置门控名称（返回 skip 时不唤醒 Agent）
        #[arg(long)]
        gate: Option<String>,
        /// 负责执行的已注册 Agent 名称
        #[arg(long)]
        agent: Option<String>,
        /// 唤醒 Agent 时发送的任务提示词
        #[arg(long, allow_hyphen_values = true)]
        prompt: String,
        /// 任务级超时秒数（覆盖 Agent 默认值）
        #[arg(long, allow_hyphen_values = true)]
        timeout: Option<i64>,
        /// 执行结束后的本地通知回调命令（通过环境变量接收 OKRON_STATUS 等结果）
        #[arg(long = "notify-cmd")]
        notify_cmd: Option<String>,
        /// 授权该任务的门控脚本在显式加 `--allow-write` 时调用写工具
        #[arg(long = "allow-write")]
        allow_write: bool,
        /// 失败后最大重试次数（0..10，默认 0）
        #[arg(long = "max-retries", allow_hyphen_values = true, default_value_t = 0)]
        max_retries: i64,
        /// 重试间隔秒数（0..3600，默认 30）
        #[arg(
            long = "retry-backoff",
            allow_hyphen_values = true,
            default_value_t = 30
        )]
        retry_backoff: i64,
        /// Webhook 事件名过滤（可多次传入或用逗号分隔，支持 glob）
        #[arg(long = "filter-event", action = clap::ArgAction::Append, value_delimiter = ',')]
        filter_event: Option<Vec<String>>,
        /// Webhook 动作过滤（如 opened,synchronize，可多次传入或用逗号分隔）
        #[arg(long = "filter-action", action = clap::ArgAction::Append, value_delimiter = ',')]
        filter_action: Option<Vec<String>>,
        /// Webhook 分支过滤（如 main,release/*，可多次传入或用逗号分隔）
        #[arg(long = "filter-branch", action = clap::ArgAction::Append, value_delimiter = ',')]
        filter_branch: Option<Vec<String>>,
        /// Webhook 变更路径过滤（如 src/*.rs，可多次传入或用逗号分隔）
        #[arg(long = "filter-path", action = clap::ArgAction::Append, value_delimiter = ',')]
        filter_path: Option<Vec<String>>,
        /// Webhook 标签过滤（可多次传入或用逗号分隔，支持 glob）
        #[arg(long = "filter-label", action = clap::ArgAction::Append, value_delimiter = ',')]
        filter_label: Option<Vec<String>>,
        /// Webhook 评论/描述/正文包含指定关键字（可多次传入，任一命中）
        #[arg(long = "filter-comment", action = clap::ArgAction::Append)]
        filter_comment: Option<Vec<String>>,
        /// 排除匹配的事件名（任一命中即过滤，可多次传入或用逗号分隔）
        #[arg(long = "exclude-event", action = clap::ArgAction::Append, value_delimiter = ',')]
        exclude_event: Option<Vec<String>>,
        /// 排除匹配的动作（任一命中即过滤，可多次传入或用逗号分隔）
        #[arg(long = "exclude-action", action = clap::ArgAction::Append, value_delimiter = ',')]
        exclude_action: Option<Vec<String>>,
        /// 排除匹配的分支（任一命中即过滤，可多次传入或用逗号分隔）
        #[arg(long = "exclude-branch", action = clap::ArgAction::Append, value_delimiter = ',')]
        exclude_branch: Option<Vec<String>>,
        /// 排除匹配的变更路径（任一命中即过滤，可多次传入或用逗号分隔）
        #[arg(long = "exclude-path", action = clap::ArgAction::Append, value_delimiter = ',')]
        exclude_path: Option<Vec<String>>,
        /// 排除匹配的标签（任一命中即过滤，可多次传入或用逗号分隔）
        #[arg(long = "exclude-label", action = clap::ArgAction::Append, value_delimiter = ',')]
        exclude_label: Option<Vec<String>>,
        /// 排除评论/描述/正文包含指定关键字（任一命中即过滤）
        #[arg(long = "exclude-comment", action = clap::ArgAction::Append)]
        exclude_comment: Option<Vec<String>>,
        /// Webhook 事件失败后的自动重试次数（0..10，默认 2；到达上限进入 dead 死信）
        #[arg(long = "webhook-max-retries", allow_hyphen_values = true)]
        webhook_max_retries: Option<i64>,
        /// 每个任务每分钟允许的 Webhook 请求数（0 表示不限；默认 0，超出返回 429 rate_limited）
        #[arg(long = "webhook-rate-per-min", allow_hyphen_values = true)]
        webhook_rate_per_min: Option<i64>,
        /// PR/MR payload 未携带变更文件列表时，经平台 API 拉取 changed files 后再匹配路径过滤（github / gitlab）
        #[arg(long = "webhook-fetch-files")]
        webhook_fetch_files: bool,
        /// 读取平台 API token 的环境变量名（默认 OKRON_WEBHOOK_API_TOKEN）
        #[arg(long = "webhook-api-token-env", value_name = "ENV")]
        webhook_api_token_env: Option<String>,
        /// 平台 API base URL（默认 github: https://api.github.com，gitlab: https://gitlab.com/api/v4；也可用 OKRON_WEBHOOK_API_BASE）
        #[arg(long = "webhook-api-base", value_name = "URL")]
        webhook_api_base: Option<String>,
        /// Webhook 事件失败重试退避秒数（0..3600，默认 30，指数退避）
        #[arg(long = "webhook-retry-backoff", allow_hyphen_values = true)]
        webhook_retry_backoff: Option<i64>,
        /// Webhook 事件失败重试随机抖动上限秒数（0..3600，默认 0，叠加在退避之上）
        #[arg(long = "webhook-retry-jitter", allow_hyphen_values = true)]
        webhook_retry_jitter: Option<i64>,
    },
    /// 列出所有有效任务及其上次执行状态
    List,
    /// 查看单个任务的完整 JSON 定义
    Show {
        /// 任务名称
        name: String,
    },
    /// 删除指定任务定义
    Remove {
        /// 任务名称
        name: String,
    },
    /// 暂停任务（不再响应 tick 调度与 webhook 投递）
    Pause {
        /// 任务名称
        name: String,
    },
    /// 恢复已暂停的任务
    Resume {
        /// 任务名称
        name: String,
    },
    /// 立即在当前终端同步运行一次指定任务（持有任务级单飞锁）
    Run {
        /// 任务名称
        name: String,
        /// 即使前置门控判定 skip 也强制唤醒 Agent 执行
        #[arg(long)]
        force: bool,
    },
    /// 查看最近的任务运行历史摘要（按时间倒序）
    Logs {
        /// 可选任务名称（省略则汇总所有任务）
        name: Option<String>,
        /// 显示条数（默认 10）
        #[arg(long, default_value_t = 10, allow_hyphen_values = true)]
        limit: i64,
    },
}

#[derive(Subcommand, Debug)]
pub enum WebhookCommands {
    /// 生成 0600 权限的私有签名密钥（若已存在则仅校验权限与长度，不覆盖）
    Init {
        /// 生成任务专属密钥（保存在 ~/.okron/secrets/webhook-<job>.key）
        #[arg(long)]
        job: Option<String>,
    },
    /// 在 127.0.0.1 启动 Webhook HTTP 接收与后台分发服务
    Serve {
        /// 本机回环监听端口（默认 8787，传 0 由操作系统分配空闲端口）
        #[arg(long, default_value_t = 8787, allow_hyphen_values = true)]
        port: i64,
        /// 最大并发任务工作线程与常驻 ACP 会话上限（1..32，默认 4）
        #[arg(long, default_value_t = 4, allow_hyphen_values = true)]
        workers: i64,
        /// 显式指定全局密钥文件路径（默认 ~/.okron/secrets/webhook.key）
        #[arg(long = "secret-file")]
        secret_file: Option<String>,
    },
    /// 查看最近的 Webhook 投递记录（出于安全审计原则，不含请求体载荷）
    Events {
        /// 按任务名称过滤
        #[arg(long)]
        job: Option<String>,
        /// 按状态过滤（如 dead / queued / running / ok / error / interrupted）
        #[arg(long)]
        status: Option<String>,
        /// 返回记录上限（默认 20）
        #[arg(long, default_value_t = 20, allow_hyphen_values = true)]
        limit: i64,
    },
    /// 按任务裁剪已处于终态的 Webhook 历史记录（queued 与 running 事件永不删除）
    Prune {
        /// 每个任务保留的最新终态事件条数（默认 500）
        #[arg(long, default_value_t = 500, allow_hyphen_values = true)]
        keep: i64,
        /// 仅裁剪指定任务
        #[arg(long)]
        job: Option<String>,
        /// 仅统计将清理的条数，不实际删除
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// 将 dead 状态的失败事件重新入队等待执行（保留原 payload；支持单个或批量 --all-dead）
    #[command(
        after_help = "示例:\n  okron webhook retry evt-123 --job pr-review\n  okron webhook retry --all-dead --job pr-review --limit 50"
    )]
    Retry {
        /// 事件 ID（投递头 X-Okron-Id / X-GitHub-Delivery 等；与 --all-dead 二选一）
        event_id: Option<String>,
        /// 批量将 dead 事件重新入队（可用 --limit 限制数量）
        #[arg(long = "all-dead")]
        all_dead: bool,
        /// 仅在指定任务中查找
        #[arg(long)]
        job: Option<String>,
        /// --all-dead 批量上限（1..10000，默认 100）
        #[arg(long, default_value_t = 100, allow_hyphen_values = true)]
        limit: i64,
    },
}

#[derive(Subcommand, Debug)]
pub enum GateCommands {
    /// 将内置门控模板写入 $OKRON_HOME/gates/<name>.py
    Init {
        /// 模板名称：basic | git-changes | http-json | rss-atom
        template: String,
        /// 生成的门控名称（默认与模板同名）
        #[arg(long)]
        name: Option<String>,
        /// 覆盖已存在的同名门控文件
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommands {
    /// 显示当前配置文件内容（$OKRON_HOME/config.json）
    Show,
    /// 设置配置项：alert_command | runs_keep | runs_max_age_days | sampling_command | broker_socket | gate_sandbox | hook_sandbox
    Set {
        /// 配置键
        key: String,
        /// 配置值
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// 删除配置项
    Unset {
        /// 配置键
        key: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum BrokerCommands {
    /// 在 Unix socket 上启动本地凭据 Broker 服务（权限 0600，仅允许当前 UID 连接）
    Serve {
        /// socket 路径（默认 $OKRON_HOME/run/broker.sock）
        #[arg(long, value_name = "PATH")]
        socket: Option<PathBuf>,
    },
    /// 探测 Broker 是否可达并输出版本信息
    Status {
        /// socket 路径（默认 $OKRON_HOME/run/broker.sock）
        #[arg(long, value_name = "PATH")]
        socket: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SandboxCommands {
    /// 输出 gate_sandbox 配置、解析出的后端、可用性与是否生效
    Status,
}

#[derive(Subcommand, Debug)]
pub enum AuditCommands {
    /// 输出过滤后的审计日志（默认 JSON Lines，按时间先后顺序）
    Export {
        /// 起始时间：相对时长（30s/15m/2h/7d）或本地/RFC3339 时间
        #[arg(long)]
        since: Option<String>,
        /// 结束时间：本地/RFC3339 时间
        #[arg(long)]
        until: Option<String>,
        /// 仅导出指定 kind（如 gate / run / alert / call / hub / oauth）
        #[arg(long)]
        kind: Option<String>,
        /// 仅导出指定任务（job 字段）
        #[arg(long)]
        job: Option<String>,
        /// 仅导出门控（gate 字段）
        #[arg(long)]
        gate: Option<String>,
        /// 仅导出指定告警/错误码（code 字段）
        #[arg(long)]
        code: Option<String>,
        /// 最多输出最近 N 条（0=不限制）
        #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
        limit: i64,
        /// 输出格式化 JSON 数组而不是 JSON Lines
        #[arg(long)]
        pretty: bool,
    },
    /// 按时间范围聚合审计日志（kind / 告警码 / 门控 / 任务 / 调用 / Hub 动作）
    Summary {
        /// 起始时间：相对时长（30s/15m/2h/7d）或本地/RFC3339 时间
        #[arg(long)]
        since: Option<String>,
        /// 结束时间：本地/RFC3339 时间
        #[arg(long)]
        until: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum RunsCommands {
    /// 每个任务仅保留最新 N 条运行记录文件（runs/<job>/*.json）
    Prune {
        /// 每个任务保留的最新记录数量（默认 50）
        #[arg(long, default_value_t = 50, allow_hyphen_values = true)]
        keep: i64,
        /// 按记录文件 mtime 删除超过 N 天的记录（0=不按时间；默认使用 config runs_max_age_days）
        #[arg(long = "max-age-days", allow_hyphen_values = true)]
        max_age_days: Option<i64>,
        /// 仅裁剪指定任务
        #[arg(long)]
        job: Option<String>,
        /// 仅计算可释放空间，不实际删除文件
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum BackendArg {
    Systemd,
    Launchd,
}

impl BackendArg {
    fn to_backend(self) -> ServiceBackend {
        match self {
            Self::Systemd => ServiceBackend::Systemd,
            Self::Launchd => ServiceBackend::Launchd,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum TargetArg {
    /// 始终包含 tick 定时器；若已配置 webhook 密钥或 webhook 任务则自动包含 webhook 服务
    Auto,
    /// 同时管理 tick 定时器与 webhook 常驻服务
    All,
    /// 仅管理每分钟定时调度器（okron-tick.timer / com.okron.tick）
    Tick,
    /// 仅管理 Webhook 常驻服务（okron-webhook.service / com.okron.webhook）
    Webhook,
}

impl TargetArg {
    fn to_target(self) -> ServiceTarget {
        match self {
            Self::Auto => ServiceTarget::Auto,
            Self::All => ServiceTarget::All,
            Self::Tick => ServiceTarget::Tick,
            Self::Webhook => ServiceTarget::Webhook,
        }
    }
}

#[derive(Args, Debug, Clone)]
pub struct CommonServiceArgs {
    /// 操作目标组件：auto（默认智能识别）| all | tick | webhook
    #[arg(long, value_enum, default_value_t = TargetArg::Auto)]
    pub target: TargetArg,
    /// 服务管理器后端：Linux 默认 systemd，macOS 默认 launchd
    #[arg(long, value_enum)]
    pub backend: Option<BackendArg>,
    /// 使用系统级服务目录（systemd: /etc/systemd/system；launchd: /Library/LaunchDaemons）
    #[arg(long)]
    pub system: bool,
    /// 使用当前用户级服务目录（默认启用）
    #[arg(long)]
    pub user: bool,
    /// 生成 webhook 服务单元时绑定的本机端口（默认 8787）
    #[arg(long, default_value_t = 8787)]
    pub port: u16,
    /// 生成 webhook 服务单元时的并发工作线程数（1..32，默认 4）
    #[arg(long, default_value_t = 4)]
    pub workers: usize,
    /// 自定义单元文件输出/读取目录（测试或打包时使用）
    #[arg(long = "unit-dir", value_name = "DIR")]
    pub unit_dir: Option<PathBuf>,
    /// 预览将写入的单元文件与将执行的 systemctl/launchctl 命令，不实际改动系统
    #[arg(long = "dry-run")]
    pub dry_run: bool,
}

impl CommonServiceArgs {
    fn into_options(self, remove_files: bool) -> Result<ServiceOptions, String> {
        if self.system && self.user {
            return Err("cannot pass both --system and --user".to_string());
        }
        if !(1..=32).contains(&self.workers) {
            return Err("expected --workers 1..32".to_string());
        }
        Ok(ServiceOptions {
            target: self.target.to_target(),
            backend: self.backend.map(BackendArg::to_backend),
            system_scope: self.system,
            port: self.port,
            workers: self.workers,
            unit_dir: self.unit_dir,
            dry_run: self.dry_run,
            remove_files,
        })
    }
}

#[derive(Subcommand, Debug)]
pub enum ServiceCommands {
    /// 生成服务单元并注册开机/登录自启，同时立即启动服务（`systemctl enable --now` / `launchctl bootstrap`）
    Enable {
        #[command(flatten)]
        common: CommonServiceArgs,
    },
    /// 停止并取消开机自启（加 `--remove` 可一并删除单元配置文件）
    Disable {
        #[command(flatten)]
        common: CommonServiceArgs,
        /// 取消自启后同步删除生成的 unit / timer / plist 文件
        #[arg(long)]
        remove: bool,
    },
    /// 启动服务（若单元文件尚未生成则自动补齐）
    Start {
        #[command(flatten)]
        common: CommonServiceArgs,
    },
    /// 终止当前运行中的定时器或 Webhook 服务进程
    Stop {
        #[command(flatten)]
        common: CommonServiceArgs,
    },
    /// 重启定时器或 Webhook 服务进程
    Restart {
        #[command(flatten)]
        common: CommonServiceArgs,
    },
    /// 查看服务单元安装路径、自启状态与当前活动状态
    Status {
        #[command(flatten)]
        common: CommonServiceArgs,
    },
}

// ---------------------------------------------------------------- 实现逻辑

fn detect_shell_from_env() -> Option<CompletionShell> {
    let sh = env::var("SHELL").ok()?;
    let base = Path::new(&sh).file_name()?.to_str()?;
    match base {
        "zsh" => Some(CompletionShell::Zsh),
        "bash" => Some(CompletionShell::Bash),
        "fish" => Some(CompletionShell::Fish),
        _ => None,
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let c_path = match std::ffi::CString::new(dir.to_string_lossy().as_bytes()) {
        Ok(c) => c,
        Err(_) => return false,
    };
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

fn default_completion_path(
    shell: CompletionShell,
    custom_dir: Option<&Path>,
) -> (PathBuf, Option<String>) {
    if let Some(dir) = custom_dir {
        let file = match shell {
            CompletionShell::Zsh => dir.join("_okron"),
            CompletionShell::Bash => dir.join("okron"),
            CompletionShell::Fish => dir.join("okron.fish"),
        };
        return (file, None);
    }

    let home = core::user_home_dir();
    match shell {
        CompletionShell::Zsh => {
            for candidate in [
                PathBuf::from("/opt/homebrew/share/zsh/site-functions"),
                PathBuf::from("/usr/local/share/zsh/site-functions"),
            ] {
                if is_dir_writable(&candidate) {
                    return (candidate.join("_okron"), None);
                }
            }
            let zfunc = home.join(".zfunc");
            let hint = format!(
                "提示: 若 ~/.zshrc 尚未包含 ~/.zfunc，请确保在 compinit 前添加: fpath=({} $fpath)",
                zfunc.display()
            );
            (zfunc.join("_okron"), Some(hint))
        }
        CompletionShell::Bash => {
            let base = env::var("XDG_DATA_HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/share"));
            (base.join("bash-completion/completions/okron"), None)
        }
        CompletionShell::Fish => {
            let base = env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"));
            (base.join("fish/completions/okron.fish"), None)
        }
    }
}

fn cmd_completions(
    pos_shell: Option<CompletionShell>,
    install: bool,
    opt_shell: Option<CompletionShell>,
    dir: Option<&Path>,
) -> i32 {
    let target_shell = opt_shell.or(pos_shell).or_else(|| {
        if install {
            detect_shell_from_env()
        } else {
            None
        }
    });

    let Some(shell) = target_shell else {
        eprintln!(
            "okron: 请指定目标 Shell（如 `okron completions zsh` 或 `okron completions --install --shell zsh`）"
        );
        return 2;
    };

    let mut cmd = Cli::command();
    let mut buf = Vec::new();
    generate(shell.to_clap_shell(), &mut cmd, "okron", &mut buf);

    if !install {
        let _ = io::Write::write_all(&mut io::stdout(), &buf);
        return 0;
    }

    let (dest, hint) = default_completion_path(shell, dir);
    if let Some(parent) = dest.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            eprintln!("okron: 无法创建补全目录 {}: {e}", parent.display());
            return 1;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    if let Err(e) = core::write_text_atomic(&dest, &text, 0o644) {
        eprintln!("okron: 无法写入补全脚本 {}: {e}", dest.display());
        return 1;
    }
    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o644));
    println!("completions installed ({:?}): {}", shell, dest.display());
    if let Some(h) = hint {
        println!("{h}");
    }
    0
}

fn cmd_status(as_json: bool) -> i32 {
    let home = core::home();
    let backups = core::env_int("OKRON_LOG_BACKUPS", 3).max(0);
    let mut files = Vec::new();
    for i in (1..=backups).rev() {
        let p = home.join(format!("log.jsonl.{i}"));
        if p.exists() {
            files.push(p);
        }
    }
    let main_log = home.join("log.jsonl");
    if main_log.exists() {
        files.push(main_log.clone());
    }

    if files.is_empty() {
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

    let mut agg: std::collections::BTreeMap<String, GateAgg> = std::collections::BTreeMap::new();
    let mut alerts: Vec<Value> = Vec::new();

    for path in files {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines() {
            let Ok(Value::Object(row)) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
            if kind == "alert" {
                alerts.push(Value::Object(row));
                continue;
            }
            if kind != "gate" {
                continue;
            }
            let Some(gate_name) = row
                .get("gate")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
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
        }
    }

    let now = core::now_epoch_f64();
    let mut open_circuits: Vec<(String, f64, String)> = Vec::new();
    let mut gate_state_files: std::collections::BTreeMap<String, PathBuf> =
        std::collections::BTreeMap::new();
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

    let open_names: std::collections::HashSet<&str> =
        open_circuits.iter().map(|(n, _, _)| n.as_str()).collect();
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

fn binary_available(name: &str) -> bool {
    let Some(paths) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&paths).any(|dir| {
        let p = dir.join(name);
        fs::metadata(&p)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    })
}

fn runs_footprint(home: &Path) -> (usize, u64) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    if let Ok(jobs) = fs::read_dir(home.join("runs")) {
        for job in jobs.flatten() {
            if let Ok(entries) = fs::read_dir(job.path()) {
                for item in entries.flatten() {
                    if item.path().extension().and_then(|s| s.to_str()) == Some("json") {
                        if let Ok(meta) = item.metadata() {
                            count += 1;
                            bytes += meta.len();
                        }
                    }
                }
            }
        }
    }
    (count, bytes)
}

fn provider_version(name: &str) -> Option<String> {
    let out = Command::new(name)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(first.chars().take(80).collect())
}

fn service_units_status() -> String {
    let user_home = core::user_home_dir();
    if cfg!(target_os = "macos") {
        let user_dir = user_home.join("Library/LaunchAgents");
        let system_dir = PathBuf::from("/Library/LaunchDaemons");
        let find = |file: &str| {
            if user_dir.join(file).is_file() {
                Some("user")
            } else if system_dir.join(file).is_file() {
                Some("system")
            } else {
                None
            }
        };
        let tick = find("com.okron.tick.plist");
        let webhook = find("com.okron.webhook.plist");
        format!(
            "launchd tick={} webhook={}",
            tick.unwrap_or("missing"),
            webhook.unwrap_or("missing")
        )
    } else {
        let user_dir = env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join(".config"))
            .join("systemd/user");
        let system_dir = PathBuf::from("/etc/systemd/system");
        let find = |file: &str| {
            if user_dir.join(file).is_file() {
                Some("user")
            } else if system_dir.join(file).is_file() {
                Some("system")
            } else {
                None
            }
        };
        let tick = find("okron-tick.timer");
        let webhook = find("okron-webhook.service");
        format!(
            "systemd tick={} webhook={}",
            tick.unwrap_or("missing"),
            webhook.unwrap_or("missing")
        )
    }
}

fn oauth_cache_summary(home: &Path) -> String {
    let mut total = 0usize;
    let mut valid = 0usize;
    let mut refreshable = 0usize;
    let mut expired = 0usize;
    let mut invalid = Vec::new();
    let Ok(entries) = fs::read_dir(home.join("secrets")) else {
        return "none".to_string();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.ends_with(".oauth.json"))
        })
        .collect();
    paths.sort();
    for path in paths {
        total += 1;
        let parsed = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let Some(obj) = parsed.as_ref().and_then(Value::as_object) else {
            invalid.push(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("?")
                    .to_string(),
            );
            continue;
        };
        let has_access = obj
            .get("access_token")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        let expires_at = obj.get("expires_at").and_then(Value::as_i64).unwrap_or(0);
        let has_refresh = obj
            .get("refresh_token")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if has_access && (expires_at == 0 || expires_at > now + 30) {
            valid += 1;
        } else if has_refresh {
            refreshable += 1;
        } else {
            expired += 1;
        }
    }
    if total == 0 {
        return "none".to_string();
    }
    let mut parts = Vec::new();
    if valid > 0 {
        parts.push(format!("{valid} valid"));
    }
    if refreshable > 0 {
        parts.push(format!("{refreshable} expired (refreshable)"));
    }
    if expired > 0 {
        parts.push(format!("⚠ {expired} expired (login required)"));
    }
    if !invalid.is_empty() {
        parts.push(format!("⚠ invalid cache: {}", invalid.join(", ")));
    }
    parts.join(", ")
}

fn broker_doctor_summary() -> String {
    match core::broker_socket() {
        None => "not configured (HTTP MCP credentials read directly)".to_string(),
        Some(path) => match crate::broker::ping(&path) {
            Ok(info) => format!(
                "ok (unix://{} version {})",
                path.display(),
                info.get("version").and_then(Value::as_str).unwrap_or("?")
            ),
            Err(err) => format!(
                "⚠ configured but unreachable: {}",
                core::truncate_head_chars(&err, 180)
            ),
        },
    }
}

fn sandbox_scope_summary(info: &Value) -> String {
    let setting = info.get("setting").and_then(Value::as_str).unwrap_or("?");
    if info.get("ok").and_then(Value::as_bool) != Some(true) {
        return format!(
            "⚠ {}",
            info.get("error")
                .and_then(Value::as_str)
                .unwrap_or("invalid configuration")
        );
    }
    if setting == "off" {
        return "off".to_string();
    }
    if info.get("active").and_then(Value::as_bool) == Some(true) {
        format!(
            "{setting} via {}",
            info.get("backend").and_then(Value::as_str).unwrap_or("?")
        )
    } else {
        format!(
            "⚠ {setting} unavailable: {}",
            info.get("error")
                .and_then(Value::as_str)
                .unwrap_or("no sandbox backend")
        )
    }
}

fn sandbox_doctor_summary() -> String {
    let info = crate::sandbox::status_json();
    let gate = sandbox_scope_summary(&info);
    let hook = info
        .get("hook")
        .map(sandbox_scope_summary)
        .unwrap_or_else(|| "?".to_string());
    format!("{gate}; hook={hook}")
}

fn cmd_doctor(probe_mcp: bool) -> i32 {
    let _ = core::ensure_dirs();
    let home = core::home();
    let exe = env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "okron".to_string());
    println!("okron  : {}", env!("CARGO_PKG_VERSION"));
    println!("home    : {}", home.display());
    println!("binary  : {exe} (rust native)");
    let gate_paths: Vec<String> = core::gate_dirs()
        .into_iter()
        .map(|p| p.display().to_string())
        .collect();
    println!("gates   : {}", gate_paths.join(", "));
    println!("agents  : {}", agents::load_all().len());
    println!("mcp     : {}", mcp::load_all(false).len());
    let all_jobs = jobs::load_all(false);
    let tz_jobs = all_jobs
        .iter()
        .filter(|j| {
            j.get("timezone")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
        .count();
    println!("jobs    : {} (timezone={})", all_jobs.len(), tz_jobs);

    let probe = home.join(".doctor-write");
    match fs::write(&probe, "ok").and_then(|_| fs::remove_file(&probe)) {
        Ok(()) => println!("writable: yes"),
        Err(exc) => println!("writable: NO — {exc}"),
    }

    let mut secret_files = Vec::new();
    if let Ok(entries) = fs::read_dir(home.join("secrets")) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if p.is_file() && !fname.starts_with('.') {
                secret_files.push(p);
            }
        }
    }
    let mut loose = Vec::new();
    for path in &secret_files {
        if let Ok(meta) = fs::metadata(path) {
            if (meta.permissions().mode() & 0o077) != 0 {
                if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                    loose.push(name.to_string());
                }
            }
        }
    }
    if !loose.is_empty() {
        println!(
            "secrets : ⚠ world/group-readable: {} (chmod 600)",
            loose.join(", ")
        );
    } else {
        println!(
            "secrets : {}",
            if secret_files.is_empty() {
                "none"
            } else {
                "ok"
            }
        );
    }

    println!("hub sdk : built-in (stdio + streamable http)");

    let tick_log = home.join("tick.log");
    if let Ok(meta) = fs::metadata(&tick_log) {
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let now_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let age = now_s.saturating_sub(mtime);
        let suffix = if age > 300 { " ⚠ looks stopped" } else { "" };
        println!("timer   : last tick {age}s ago{suffix}");
    } else {
        println!("timer   : no tick.log (not scheduled yet)");
    }

    println!("webhook : {}", webhook::doctor_summary());
    println!("oauth   : {}", oauth_cache_summary(&home));
    println!("broker  : {}", broker_doctor_summary());
    println!("sandbox : {}", sandbox_doctor_summary());
    if probe_mcp {
        for spec in mcp::load_all(false) {
            let Some(name) = spec.get("name").and_then(Value::as_str) else {
                continue;
            };
            match hub::probe_server(name, Some(3.0)) {
                Ok(info) => println!(
                    "mcp-probe: {name} ok tools={} resources={} prompts={}",
                    info.get("tools").and_then(Value::as_u64).unwrap_or(0),
                    info.get("resources").and_then(Value::as_u64).unwrap_or(0),
                    info.get("prompts").and_then(Value::as_u64).unwrap_or(0),
                ),
                Err(err) => println!("mcp-probe: {name} ⚠ {err}"),
            }
        }
    }
    let alert_cmd = core::alert_command();
    let alert_source = if env::var("OKRON_ALERT_COMMAND")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        " (from env)"
    } else {
        ""
    };
    println!(
        "alerts  : {}",
        if alert_cmd.is_some() {
            format!("configured{alert_source}")
        } else {
            "not configured (okron config set alert_command ...)".to_string()
        }
    );
    let (run_count, run_bytes) = runs_footprint(&home);
    println!(
        "runs    : {run_count} record(s), {} KB (runs_keep={})",
        run_bytes / 1024,
        core::runs_keep()
    );
    println!("services: {}", service_units_status());
    let providers: Vec<String> = ["hermes", "opencode", "claude", "codex", "qodercli"]
        .iter()
        .map(|name| {
            if !binary_available(name) {
                format!("{name}=missing")
            } else if let Some(version) = provider_version(name) {
                format!("{name}={version}")
            } else {
                format!("{name}=ok")
            }
        })
        .collect();
    println!("agents  : providers {}", providers.join(" | "));

    let mut defect_count = 0usize;
    if let Ok(kinds) = fs::read_dir(home.join("internal").join("defects")) {
        for k in kinds.flatten() {
            if let Ok(items) = fs::read_dir(k.path()) {
                for item in items.flatten() {
                    if item.path().extension().and_then(|s| s.to_str()) == Some("json") {
                        defect_count += 1;
                    }
                }
            }
        }
    }
    if defect_count > 0 {
        println!(
            "defects : ⚠ {defect_count} invalid definition(s) — see *_invalid alerts in log.jsonl"
        );
    }
    0
}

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
        Commands::Run {
            gate: gate_name,
            protocol,
        } => {
            let proto = protocol.unwrap_or_else(|| core::env_value_or("OKRON_PROTOCOL", "hermes"));
            match gate::evaluate_gate(&gate_name, None) {
                Ok(verdict) => gate::emit(&verdict, &proto),
                Err(err) => {
                    eprintln!("{err}");
                    1
                }
            }
        }
        Commands::Check {
            gate: gate_name,
            env,
        } => {
            let gate_path = match gate::resolve_gate(&gate_name) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("{err}");
                    return 1;
                }
            };
            let mut extra_env = std::collections::HashMap::new();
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
            let st = gate::load_gate_state(&gate_name);
            let verdict = gate::decide(
                &gate_name,
                &gate_path,
                &st,
                if extra_env.is_empty() {
                    None
                } else {
                    Some(&extra_env)
                },
            );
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
        Commands::Status { json } => cmd_status(json),
        Commands::Commit {
            gate: gate_name,
            cursor,
            admit,
        } => {
            if !gate::gate_state_path(&gate_name).exists() {
                if let Err(err) = gate::resolve_gate(&gate_name) {
                    eprintln!("{err}");
                    return 1;
                }
            }
            let mut cleared = false;
            let last_admit;
            {
                let _guard = core::file_lock(&format!("gate-{gate_name}"));
                let mut st = gate::load_gate_state(&gate_name);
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
                gate::save_gate_state(&gate_name, &st);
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
        Commands::Agent { cmd } => match cmd {
            AgentCommands::List => {
                let specs = agents::load_all();
                if specs.is_empty() {
                    println!("no agents registered (okron agent add <name> --preset claude)");
                    return 0;
                }
                println!("{:16} {:8} {:56} mcp", "name", "protocol", "command + args");
                for s in specs {
                    let name = s.get("name").and_then(Value::as_str).unwrap_or("");
                    let proto = s.get("protocol").and_then(Value::as_str).unwrap_or("cli");
                    let command = s.get("command").and_then(Value::as_str).unwrap_or("");
                    let args_str = s
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    let line = core::truncate_head_chars(&format!("{command} {args_str}"), 56);
                    let mcp_col = s
                        .get("mcp_hub")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                        .unwrap_or("-");
                    println!("{name:16} {proto:8} {line:56} {mcp_col}");
                }
                0
            }
            AgentCommands::Show { name } => match agents::load(&name) {
                Ok(spec) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&spec).unwrap_or_default()
                    );
                    0
                }
                Err(err) => {
                    eprintln!("{err}");
                    1
                }
            },
            AgentCommands::Remove { name } => {
                println!(
                    "{}",
                    if agents::remove(&name) {
                        "removed"
                    } else {
                        "not found"
                    }
                );
                0
            }
            AgentCommands::Add(a) => {
                let base = if let Some(ref p) = a.preset {
                    let Some(preset_map) = agents::load_preset(p) else {
                        eprintln!("okron: unknown preset {p:?}");
                        return 1;
                    };
                    preset_map
                } else {
                    let mut m = Map::new();
                    m.insert("name".to_string(), json!(a.name));
                    m
                };

                let mut allow: Vec<String> = Vec::new();
                if let Some(ref pa) = a.permission_allow {
                    allow.extend(pa.iter().cloned());
                }
                if let Some(ref at) = a.allow_tool {
                    allow.extend(at.iter().map(|i| format!("tool:{i}")));
                }
                if let Some(ref ac) = a.allow_command {
                    allow.extend(ac.iter().map(|i| format!("command:{i}")));
                }
                let allow_specified = a.permission_allow.is_some()
                    || a.allow_tool.is_some()
                    || a.allow_command.is_some();

                let mut spec = Map::new();
                spec.insert("name".to_string(), json!(a.name));
                if let Some(cmd) = a.command.or_else(|| {
                    base.get("command")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                }) {
                    spec.insert("command".to_string(), json!(cmd));
                }
                if let Some(args_vec) = a.args {
                    spec.insert("args".to_string(), json!(args_vec));
                } else if let Some(b_args) = base.get("args") {
                    spec.insert("args".to_string(), b_args.clone());
                }
                if let Some(pm) = a.prompt_mode.or_else(|| {
                    base.get("prompt_mode")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                }) {
                    spec.insert("prompt_mode".to_string(), json!(pm));
                }
                if let Some(pr) = a.protocol.or_else(|| {
                    base.get("protocol")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                }) {
                    spec.insert("protocol".to_string(), json!(pr));
                }
                if let Some(pmode) = a.permission_mode.or_else(|| {
                    base.get("permission_mode")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                }) {
                    spec.insert("permission_mode".to_string(), json!(pmode));
                }
                if let Some(ppol) = a.permission_policy.or_else(|| {
                    base.get("permission_policy")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                }) {
                    spec.insert("permission_policy".to_string(), json!(ppol));
                }
                if allow_specified {
                    spec.insert("permission_allow".to_string(), json!(allow));
                } else if let Some(b_allow) = base.get("permission_allow") {
                    spec.insert("permission_allow".to_string(), b_allow.clone());
                }
                spec.insert("env".to_string(), json!(a.env));
                if let Some(cwd) = a.cwd {
                    spec.insert("cwd".to_string(), json!(cwd));
                }
                if let Some(t) = a.timeout {
                    spec.insert("timeout_s".to_string(), json!(t));
                }
                if let Some(mh) = a.mcp_hub {
                    spec.insert("mcp_hub".to_string(), json!(mh));
                } else if let Some(b_mh) = base.get("mcp_hub") {
                    spec.insert("mcp_hub".to_string(), b_mh.clone());
                }
                if let Some(desc) = a.description.or_else(|| {
                    base.get("description")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                }) {
                    spec.insert("description".to_string(), json!(desc));
                }

                match agents::add(&spec) {
                    Ok(saved) => {
                        let sname = saved.get("name").and_then(Value::as_str).unwrap_or("");
                        println!(
                            "agent {sname} registered → {}",
                            agents::agent_path(sname).display()
                        );
                        0
                    }
                    Err(err) => {
                        eprintln!("{err}");
                        1
                    }
                }
            }
            AgentCommands::Test {
                name,
                exec,
                prompt,
                stream,
            } => {
                let spec = match agents::load(&name) {
                    Ok(s) => s,
                    Err(err) => {
                        eprintln!("{err}");
                        return 1;
                    }
                };
                let mut values = std::collections::HashMap::new();
                for k in ["prompt", "job", "run_id", "gate_context"] {
                    values.insert(k.to_string(), format!("<{k}>"));
                }
                let mut argv = vec![spec
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()];
                if let Some(Value::Array(arr)) = spec.get("args") {
                    for item in arr {
                        argv.push(agents::expand(item.as_str().unwrap_or(""), &values));
                    }
                }
                let preview = json!({
                    "argv": argv,
                    "protocol": spec.get("protocol").and_then(Value::as_str).unwrap_or("cli"),
                    "prompt_mode": spec.get("prompt_mode"),
                    "permission_mode": spec.get("permission_mode"),
                    "permission_policy": spec.get("permission_policy"),
                    "permission_allow": spec.get("permission_allow").cloned().unwrap_or_else(|| json!([])),
                    "mcp_hub": spec.get("mcp_hub"),
                    "timeout_s": spec.get("timeout_s"),
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&preview).unwrap_or_default()
                );
                if exec {
                    let p = prompt.as_deref().unwrap_or("ping");
                    let res =
                        if stream && spec.get("protocol").and_then(Value::as_str) == Some("acp") {
                            let sink: crate::acp::UpdateSink =
                                std::sync::Arc::new(|update: &serde_json::Map<String, Value>| {
                                    if let Some(line) = crate::acp::update_summary_line(update) {
                                        eprintln!("{line}");
                                        let _ = std::io::Write::flush(&mut std::io::stderr());
                                    }
                                });
                            let mut runner = crate::acp::AcpRunner::new(None);
                            runner.call_with_sink(&spec, p, None, None, None, Some(sink))
                        } else {
                            agents::spawn(&spec, p, None, None)
                        };
                    let summary = json!({
                        "status": res.get("status"),
                        "exit": res.get("exit"),
                        "ms": res.get("ms"),
                        "stdout": res.get("stdout"),
                        "stderr": res.get("stderr"),
                        "protocol": res.get("protocol"),
                        "session_id": res.get("session_id"),
                        "stop_reason": res.get("stop_reason"),
                        "attachments": res.get("attachments"),
                    });
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&summary).unwrap_or_default()
                    );
                }
                0
            }
        },
        Commands::Mcp { cmd } => match cmd {
            McpCommands::List => {
                let specs = mcp::load_all(false);
                if specs.is_empty() {
                    println!("no mcp servers registered (okron mcp add <name> --command ...)");
                    return 0;
                }
                println!("{:20} {:10} {:40} ro", "name", "transport", "target");
                for s in specs {
                    let name = s.get("name").and_then(Value::as_str).unwrap_or("");
                    let tr = s.get("transport").and_then(Value::as_str).unwrap_or("");
                    let target = if let Some(u) = s
                        .get("url")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                    {
                        u.to_string()
                    } else {
                        let c = s.get("command").and_then(Value::as_str).unwrap_or("");
                        let a = s
                            .get("args")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .unwrap_or_default();
                        format!("{c} {a}")
                    };
                    let target_col = core::truncate_head_chars(&target, 40);
                    let ro = if s.get("read_only").and_then(Value::as_bool).unwrap_or(true) {
                        "yes"
                    } else {
                        "no"
                    };
                    println!("{name:20} {tr:10} {target_col:40} {ro}");
                }
                0
            }
            McpCommands::Remove { name } => {
                println!(
                    "{}",
                    if mcp::remove(&name) {
                        "removed"
                    } else {
                        "not found"
                    }
                );
                0
            }
            McpCommands::Add {
                name,
                command,
                args,
                url,
                transport,
                env: env_vec,
                header,
                read_write,
                description,
                connect_timeout,
                call_timeout,
                oauth_token_url,
                oauth_authorization_url,
                oauth_issuer,
                oauth_client_id,
                oauth_scopes,
                oauth_redirect_uri,
            } => {
                let mut spec = Map::new();
                spec.insert("name".to_string(), json!(name));
                if let Some(c) = command {
                    spec.insert("command".to_string(), json!(c));
                }
                if let Some(a) = args {
                    spec.insert("args".to_string(), json!(a));
                }
                if let Some(u) = url {
                    spec.insert("url".to_string(), json!(u));
                }
                if let Some(t) = transport {
                    spec.insert("transport".to_string(), json!(t));
                }
                spec.insert("env".to_string(), json!(env_vec));
                spec.insert("headers".to_string(), json!(header));
                spec.insert("read_only".to_string(), json!(!read_write));
                if let Some(d) = description {
                    spec.insert("description".to_string(), json!(d));
                }
                if let Some(t) = connect_timeout {
                    spec.insert("connect_timeout".to_string(), json!(t));
                }
                if let Some(t) = call_timeout {
                    spec.insert("call_timeout".to_string(), json!(t));
                }
                let mut oauth = Map::new();
                if let Some(v) = oauth_token_url {
                    oauth.insert("token_url".to_string(), json!(v));
                }
                if let Some(v) = oauth_authorization_url {
                    oauth.insert("authorization_url".to_string(), json!(v));
                }
                if let Some(v) = oauth_issuer {
                    oauth.insert("issuer".to_string(), json!(v));
                }
                if let Some(v) = oauth_client_id {
                    oauth.insert("client_id".to_string(), json!(v));
                }
                if let Some(v) = oauth_scopes {
                    oauth.insert("scopes".to_string(), json!(v));
                }
                if let Some(v) = oauth_redirect_uri {
                    oauth.insert("redirect_uri".to_string(), json!(v));
                }
                if !oauth.is_empty() {
                    spec.insert("oauth".to_string(), Value::Object(oauth));
                }
                match mcp::add(&spec) {
                    Ok(saved) => {
                        println!(
                            "mcp {} registered ({})",
                            saved.get("name").and_then(Value::as_str).unwrap_or(""),
                            saved.get("transport").and_then(Value::as_str).unwrap_or("")
                        );
                        0
                    }
                    Err(err) => {
                        eprintln!("{err}");
                        1
                    }
                }
            }
            McpCommands::OAuth {
                name,
                client_secret,
                refresh_token,
                no_browser,
            } => {
                let spec = match mcp::load(&name) {
                    Ok(s) => s,
                    Err(err) => {
                        eprintln!("{err}");
                        return 1;
                    }
                };
                let opts = crate::oauth::LoginOptions {
                    client_secret,
                    refresh_token,
                    no_browser,
                };
                match crate::oauth::login(&name, &spec, &opts) {
                    Ok(summary) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&summary).unwrap_or_default()
                        );
                        0
                    }
                    Err(err) => {
                        eprintln!("okron: {err}");
                        1
                    }
                }
            }
            McpCommands::Serve { profile } => hub::serve(&profile),
        },
        Commands::Job { cmd } => match cmd {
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
                max_retries,
                retry_backoff,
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
                webhook_max_retries,
                webhook_retry_backoff,
                webhook_retry_jitter,
                webhook_fetch_files,
                webhook_api_token_env,
                webhook_api_base,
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
                spec.insert("max_retries".to_string(), json!(max_retries));
                spec.insert("retry_backoff_s".to_string(), json!(retry_backoff));
                if let Some(n) = webhook_max_retries {
                    spec.insert("webhook_max_retries".to_string(), json!(n));
                }
                if let Some(n) = webhook_retry_backoff {
                    spec.insert("webhook_retry_backoff_s".to_string(), json!(n));
                }
                if let Some(n) = webhook_retry_jitter {
                    spec.insert("webhook_retry_jitter_s".to_string(), json!(n));
                }
                if webhook_fetch_files {
                    spec.insert("webhook_fetch_files".to_string(), json!(true));
                }
                if let Some(env_name) = webhook_api_token_env {
                    spec.insert("webhook_api_token_env".to_string(), json!(env_name));
                }
                if let Some(base) = webhook_api_base {
                    spec.insert("webhook_api_base".to_string(), json!(base));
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
        },
        Commands::Call {
            server,
            tool,
            args,
            allow_write,
            timeout,
        } => {
            if let Some(t) = timeout {
                if t <= 0.0 {
                    eprintln!("okron: --timeout must be > 0");
                    return 2;
                }
            }
            call::execute(&server, &tool, args.as_deref(), allow_write, timeout)
        }
        Commands::Webhook { cmd } => {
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
        Commands::Tick { now, quiet } => {
            let parsed_now = if let Some(ref raw) = now {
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
        Commands::Runs { cmd } => match cmd {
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
        },
        Commands::Service { cmd } => {
            let (action, opts_res) = match cmd {
                ServiceCommands::Enable { common } => ("enable", common.into_options(false)),
                ServiceCommands::Disable { common, remove } => {
                    ("disable", common.into_options(remove))
                }
                ServiceCommands::Start { common } => ("start", common.into_options(false)),
                ServiceCommands::Stop { common } => ("stop", common.into_options(false)),
                ServiceCommands::Restart { common } => ("restart", common.into_options(false)),
                ServiceCommands::Status { common } => ("status", common.into_options(false)),
            };
            match opts_res.and_then(|opts| service::execute(action, &opts)) {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("okron: {err}");
                    1
                }
            }
        }
        Commands::Completions {
            shell,
            install,
            shell_opt,
            dir,
        } => cmd_completions(shell, install, shell_opt, dir.as_deref()),
        Commands::Init => {
            if let Err(err) = core::ensure_dirs() {
                eprintln!("okron: {err}");
                return 1;
            }
            let home = core::home();
            println!("home: {}", home.display());
            if let Ok(entries) = fs::read_dir(&home) {
                let mut subs: Vec<String> = entries
                    .flatten()
                    .filter(|e| e.path().is_dir())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect();
                subs.sort();
                for sub in subs {
                    println!("  {sub}/");
                }
            }
            0
        }
        Commands::Gate { cmd } => match cmd {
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
        },
        Commands::Config { cmd } => match cmd {
            ConfigCommands::Show => {
                let cfg = core::config_load();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&Value::Object(cfg)).unwrap_or_default()
                );
                0
            }
            ConfigCommands::Set { key, value } => match core::config_set(&key, &value) {
                Ok(_) => {
                    println!("config {key} updated");
                    0
                }
                Err(err) => {
                    eprintln!("okron: {err}");
                    2
                }
            },
            ConfigCommands::Unset { key } => match core::config_unset(&key) {
                Ok(_) => {
                    println!("config {key} removed");
                    0
                }
                Err(err) => {
                    eprintln!("okron: {err}");
                    2
                }
            },
        },
        Commands::Broker { cmd } => match cmd {
            BrokerCommands::Serve { socket } => {
                let path = socket
                    .or_else(core::broker_socket)
                    .unwrap_or_else(crate::broker::default_socket_path);
                match crate::broker::serve(&path) {
                    Ok(()) => 0,
                    Err(err) => {
                        eprintln!("okron: {err}");
                        1
                    }
                }
            }
            BrokerCommands::Status { socket } => {
                let path = socket
                    .or_else(core::broker_socket)
                    .unwrap_or_else(crate::broker::default_socket_path);
                match crate::broker::ping(&path) {
                    Ok(info) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "socket": path,
                                "version": info.get("version").cloned().unwrap_or(Value::Null),
                            }))
                            .unwrap_or_default()
                        );
                        0
                    }
                    Err(err) => {
                        eprintln!("okron: {err}");
                        1
                    }
                }
            }
        },
        Commands::Sandbox { cmd } => match cmd {
            SandboxCommands::Status => {
                let info = crate::sandbox::status_json();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&info).unwrap_or_default()
                );
                if info.get("ok").and_then(Value::as_bool) == Some(true) {
                    0
                } else {
                    2
                }
            }
        },
        Commands::Metrics => {
            print!("{}", metrics::render_prometheus());
            0
        }
        Commands::Audit { cmd } => match cmd {
            AuditCommands::Summary { since, until } => {
                let now = Local::now();
                let parse_bound =
                    |raw: Option<String>| -> Result<Option<chrono::DateTime<Local>>, String> {
                        match raw {
                            Some(text) => crate::audit::parse_time_bound(&text, now).map(Some),
                            None => Ok(None),
                        }
                    };
                let since_dt = match parse_bound(since) {
                    Ok(v) => v,
                    Err(err) => {
                        eprintln!("okron: {err}");
                        return 2;
                    }
                };
                let until_dt = match parse_bound(until) {
                    Ok(v) => v,
                    Err(err) => {
                        eprintln!("okron: {err}");
                        return 2;
                    }
                };
                let filter = crate::audit::AuditFilter {
                    since: since_dt,
                    until: until_dt,
                    ..crate::audit::AuditFilter::default()
                };
                match crate::audit::summary(&filter) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        0
                    }
                    Err(err) => {
                        eprintln!("okron: {err}");
                        1
                    }
                }
            }
            AuditCommands::Export {
                since,
                until,
                kind,
                job,
                gate,
                code,
                limit,
                pretty,
            } => {
                if limit < 0 {
                    eprintln!("okron: --limit must be >= 0");
                    return 2;
                }
                let now = Local::now();
                let since_dt = match since {
                    Some(raw) => match crate::audit::parse_time_bound(&raw, now) {
                        Ok(dt) => Some(dt),
                        Err(err) => {
                            eprintln!("okron: {err}");
                            return 2;
                        }
                    },
                    None => None,
                };
                let until_dt = match until {
                    Some(raw) => match crate::audit::parse_time_bound(&raw, now) {
                        Ok(dt) => Some(dt),
                        Err(err) => {
                            eprintln!("okron: {err}");
                            return 2;
                        }
                    },
                    None => None,
                };
                if let Some(ref j) = job {
                    if !agents::name_re().is_match(j) {
                        eprintln!("okron: bad job name {j:?}");
                        return 2;
                    }
                }
                let filter = crate::audit::AuditFilter {
                    since: since_dt,
                    until: until_dt,
                    kind: kind.filter(|s| !s.is_empty()),
                    job: job.filter(|s| !s.is_empty()),
                    gate: gate.filter(|s| !s.is_empty()),
                    code: code.filter(|s| !s.is_empty()),
                    limit: if limit > 0 {
                        Some(limit as usize)
                    } else {
                        None
                    },
                };
                match crate::audit::export(&filter) {
                    Ok(rows) => {
                        if pretty {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&Value::Array(rows))
                                    .unwrap_or_default()
                            );
                        } else {
                            for row in rows {
                                println!("{}", serde_json::to_string(&row).unwrap_or_default());
                            }
                        }
                        0
                    }
                    Err(err) => {
                        eprintln!("okron: {err}");
                        1
                    }
                }
            }
        },
        Commands::Doctor { probe } => cmd_doctor(probe),
    }
}
