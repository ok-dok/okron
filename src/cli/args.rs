//! Clap 命令行参数结构与帮助说明定义。

use crate::service::{ServiceBackend, ServiceOptions, ServiceTarget};
use clap::{Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use std::path::PathBuf;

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
    /// 指定状态与配置目录（默认 ~/.okron；仅限子命令前使用）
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
        after_help = "示例:\n  okron gate init basic --name my-check\n  okron gate init git-changes --name repo-watch\n  okron gate init github-pr-files --name pr-files\n  okron gate init http-json --name site-watch\n  okron check repo-watch"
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
        /// 将完整未截断的 JSON 输出写入指定文件（0600，拒绝符号链接；stdout 返回有界摘要与路径）
        #[arg(long, value_name = "PATH")]
        output: Option<PathBuf>,
        /// stdout 输出字节上限（UTF-8 字节，256..=16777216，默认 OKRON_CALL_MAX_OUTPUT=8192）
        #[arg(long = "max-output", value_name = "BYTES", allow_hyphen_values = true)]
        max_output: Option<i64>,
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
    pub fn to_clap_shell(self) -> Shell {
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
        /// 仅挂载指定的 MCP 上游（逗号分隔或重复传入；默认挂载全部已启用上游）
        #[arg(long = "servers", action = clap::ArgAction::Append, value_delimiter = ',')]
        servers: Option<Vec<String>>,
        /// 声明必需的 MCP 上游（逗号分隔或重复传入；启动时同步校验，不可用则退出码 1）
        #[arg(long = "require", action = clap::ArgAction::Append, value_delimiter = ',')]
        require: Option<Vec<String>>,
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
        /// 仅向该任务挂载的 MCP 上游名称（逗号分隔或重复传入；缺省挂载全部已启用上游）
        #[arg(long = "mcp", action = clap::ArgAction::Append, value_delimiter = ',')]
        mcp: Option<Vec<String>>,
        /// 唤醒 Agent 前必须可用的 MCP 上游名称（逗号分隔或重复传入；不可用则阻断唤醒并告警）
        #[arg(long = "require-mcp", action = clap::ArgAction::Append, value_delimiter = ',')]
        require_mcp: Option<Vec<String>>,
        /// 失败后最大重试次数（0..10；定时/手工任务默认 0，Webhook 任务默认 2）
        #[arg(long = "max-retries", allow_hyphen_values = true)]
        max_retries: Option<i64>,
        /// 重试间隔秒数（0..3600，默认 30，Webhook 任务指数退避）
        #[arg(long = "retry-backoff", allow_hyphen_values = true)]
        retry_backoff: Option<i64>,
        /// 重试随机抖动上限秒数（0..3600，默认 0，叠加在退避之上）
        #[arg(long = "retry-jitter", allow_hyphen_values = true)]
        retry_jitter: Option<i64>,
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
        /// 每个任务每分钟允许的 Webhook 请求数（0 表示不限；默认 0，超出返回 429 rate_limited）
        #[arg(long = "webhook-rate-per-min", allow_hyphen_values = true)]
        webhook_rate_per_min: Option<i64>,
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
        /// 模板名称：basic | git-changes | github-pr-files | http-json | rss-atom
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
    pub fn to_backend(self) -> ServiceBackend {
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
    pub fn to_target(self) -> ServiceTarget {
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
    pub fn into_options(self, remove_files: bool) -> Result<ServiceOptions, String> {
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
