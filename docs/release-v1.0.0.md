# Release v1.0.0

`okron v1.0.0` 是首个 Rust 原生单二进制正式版本（当前支持 macOS 与 Linux），零外部运行时依赖，内置门控引擎、Cron/Interval 调度、ACP 运行时、MCP Hub、SQLite Webhook 队列与 `systemd`/`launchd` 服务管理。

## 安装

- **源码安装（需要 Rust ≥ 1.88）**

```bash
git clone https://github.com/ok-dok/okron.git
cd okron
make install     # 编译 release、安装到 ~/.local/bin/okron 并自动安装 Shell 补全
okron doctor
```

- **GitHub Releases**：从本页 Assets 下载对应 `macOS arm64/x86_64` 或 `Linux x86_64` 的压缩包，解压后将 `okron` 放入 `PATH`，再执行 `okron completions --install`。

## 快速开始

```bash
okron init
okron gate init basic --name my-check
okron agent add coder --preset opencode-acp --mcp-hub gate --permission-policy read
okron job add hourly --schedule '0 * * * *' --gate my-check --agent coder --prompt '处理新变更'
okron service enable        # Linux systemd / macOS launchd
okron status
```

## 主要能力

- **零 Token 门控前置**：门控脚本本地判定 `run|skip`，跳过时不唤起任何 Agent；支持水位线、跳过预算、失败策略与指数退避断路器。
- **ACP 与 CLI 执行器**：内嵌 ACP JSON-RPC 客户端，支持会话复用、取消替换、`session/load` 恢复、权限白名单与审计；内置 `opencode-acp`、`hermes-acp`、`qoder-acp`、`claude`、`codex`、`hermes` 等预设。
- **MCP Hub**：单二进制聚合 stdio 与 Streamable HTTP MCP 上游，`gate`/`agent` 双视图、工具级只读保护、按上游配置超时、非阻塞 `initialize` 与后台发现；代理 tools / resources / prompts，支持本地 `sampling_command` 应答采样请求、上游断线自动重连，以及 HTTP 上游 OAuth 2.0（client_credentials / refresh_token / PKCE）。
- **多源 Webhook**：仅监听 `127.0.0.1`，支持 `okron`/`github`/`gitlab`/`codeup` 验签、SQLite 持久去重（独立 dedupe 表）、事件过滤、自动退避重试与死信人工重放、`/healthz` 与 `/metrics` 端点。
- **生产运维**：`config` 配置（`alert_command`/`runs_keep`）、统一告警钩子、`metrics` Prometheus 指标、`doctor` 体检、任务失败重试退避、runs 自动裁剪、`service` 生命周期管理与 Shell 补全。
- **门控模板**：`okron gate init basic|git-changes|http-json`。

## 安全边界

`okron` 运行在当前用户权限下，权限白名单与审计为**同 UID 策略边界而非沙箱**；公网 Webhook 请置于 TLS 反向代理之后。详见 `SECURITY.md` 与 `docs/providers.md`。

## 兼容性

- 状态目录 `~/.okron`（及旧 `~/.okcron`、`~/.okdokit` 回退）、JSON 定义、`webhook.sqlite3`（自动迁移列）与 `OKRON_*`/`OKCRON_*`/`OKDO_*` 环境变量保持兼容。
- 本版本不支持 Windows；跨平台支持将在后续版本另行评估。
