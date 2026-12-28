# Changelog

## Unreleased

## 1.1.0 — 2026-12-29

### 任务级 MCP 按需挂载与唤醒前准入预检

- **任务级作用域与预检**：`okron job add` 新增 `--mcp <s1,s2>` 与 `--require-mcp <s1>`（持久化至 `JobDef`，校验存在、启用、不含 `__` 且 `require_mcp ⊆ mcp`）。门控放行后、唤醒 Agent 前执行必需上游预检；不可用时 fail-closed 阻断唤醒，写入 `status="error"`、`attempts=0` 与 `mcp_preflight` 明细并触发 `mcp_required_unavailable` 告警。
- **Hub 按需挂载与降级提示**：`okron mcp serve` 新增 `--servers <s1,s2>` 与 `--require <s1,s2>`；必需上游失败时同步以退出码 `1` 退出并打印脱敏原因；可选上游失败时保持其余上游可用，对错误文本脱敏（移除 URL query/fragment 及长度 `>= 6` 的 secret 值并截断 180 字符）并在 `tools/call`、`prompts/get` 命中 `<failed>__*` 时返回显式降级提示。
- **ACP / CLI 透传与指纹隔离**：ACP `hub_servers` 自动透传 `--servers`/`--require`，`AcpRunner` 仅按作用域内上游计算 `mcp_digest`（修改无关上游不再触发常驻会话重启）；CLI/ACP 注入 `OKRON_MCP_SERVERS`。

### Broker 纳管 stdio MCP 与角色感知闭环

- **`stdio_mcp` 常驻池**：`okron broker serve` 新增 `stdio_mcp` 操作，配置 `broker_socket` 后 `McpSession` 将 `stdio` 与 `http` 上游均路由至 Broker（Broker 直连 `hub::StdioMcpClient::connect`，严禁递归回调自身）。支持按 `(spec, merged_secrets.env)` 指纹热轮转、整请求 `deadline` 锁等待与 RPC 超时、断线重连后强制刷新并复检只读性、收到 `SIGTERM`/`SIGINT` 时排空回收全部子进程组，并记录 `kind=broker, action=stdio_mcp` 审计。
- **HTTP/stdio 角色强制校验**：无写授权调用时在 Broker 侧执行方法白名单、`read_only` 检查与 `tools/list` annotations 自动补全（含多行 SSE 帧解析），打通 `gate_sandbox=auto` 下门控安全调用全部携带 secrets 的 stdio 与 HTTP MCP 闭环。

### `okron call` 字节级上限与受控落盘

- **UTF-8 字节计量与落盘**：`okron call` 新增 `--output <path>` 与 `--max-output <bytes>`（256..=16_777_216，默认 `OKRON_CALL_MAX_OUTPUT=8192`），统一按 UTF-8 字节数（`.len()`）计量并在安全字符边界截断。`--output` 拒绝软链并以 `O_NOFOLLOW` + `0600` 写入完整 JSON；未传 `--output` 且成功输出超限时（`OKRON_CALL_SPILL != "0"`）自动落盘至 `runs/<job>/artifacts/`（沙箱内为 `state/call-artifacts/<job>/`，无有效任务名时用 `_adhoc`），绝不写入 `runs/<job>/*.json` 以免污染 `okron job logs`。
- **自动裁剪与指标**：`okron runs prune` 一并清理产物目录并报告 `artifacts_removed`；`okron metrics` 新增 `okron_broker_stdio_mcp_requests_total`、`okron_broker_stdio_mcp_failures_total` 与 `okron_mcp_required_unavailable_total`。

## 1.1.0-alpha — 2026-12-29

### 架构减法瘦身（1B + 2B）

- **移除 Webhook 同步文件拉取客户端（1B）**：删除 `src/webhook_files.rs` 与 `--webhook-fetch-files`、`--webhook-api-token-env`、`--webhook-api-base`（旧任务定义含这些字段时显式报错并提示迁移）；新增 `okron gate init github-pr-files` 门控模板，读取 `OKRON_EVENT_FILE` 分页查询 GitHub PR changed files 并匹配 `FILTER_PATHS`/`EXCLUDE_PATHS`。
- **归并双重重试参数（1B）**：移除独立 `--webhook-max-retries`、`--webhook-retry-backoff`、`--webhook-retry-jitter`，统一收口至任务级 `--max-retries`（定时/手工默认 `0`，Webhook 默认 `2`）、`--retry-backoff`（默认 `30`）、`--retry-jitter`（默认 `0`）；兼容读取既有磁盘 JSON 中的 `webhook_*` 旧字段；Webhook 事件分发固定单次执行，交由 `WebhookQueue` 独占退避与抖动重试，消除双重重试相乘。
- **单一命名空间与 v0 遗产清理（2B）**：全局仅保留 `OKRON_*` 环境变量、`~/.okron` 状态目录与 `okron` 可执行入口；移除 `OKCRON_*`/`OKDO_*` 别名读写与子进程 3 倍环境变量注入、移除 `~/.okcron`/`~/.okdokit` 回退、`scripts/install.sh` 移除并清理指向 `okron` 的陈旧 `okcron` 软链（严禁触碰 `okdo`）。移除 `gate.rs` 中的 v0 `wakeAgent`、空输出与 `exit 10` 输入判定回退（非零退出码一律 `crashed`，空输出/缺 `decision` 一律 `parse_error`；保留 `okron run -p hermes|exit|json` 宿主输出协议）；清理 `mcp.rs` 与 OpenSpec 导出残余；使用 Release 原生 Rust 基准重写 `docs/perf.md`。

### 四大运行时原语统一

- **统一 `ProcessGroupRunner`（`src/process.rs`）**：独立进程组（`setsid`）、异步 `stdin` 写入并立即关闭管道、有界尾部环形采集（默认 `4 MiB`，排空防 `SIGPIPE` 与 OOM 并保留最后一行 JSON）、超时/中断无条件 `killpg(SIGTERM -> SIGKILL)`、有限超时等待管道防逃逸孙进程卡死，以及 `cleanup_unconfirmed` 检测。统一迁移 `gate`、`agents`（新增 `spawn_interruptible` 支持 `SIGTERM` 打断 CLI Webhook 任务并退回 `queued`）、`core::run_hook_command`、`jobs::notify`、`hub::run_command_input`；加固 `StdioMcpClient::shutdown` 无条件回收进程组、`hub::serve` 信号与晚到初始化目录清理及 `acp.rs` 单轮 `2 MiB` 输出上限（`truncated` 准确反映）。
- **统一 `StreamableHttpTransport`（`src/http_mcp.rs`）**：由 `hub.rs` 与 `broker.rs` 共用，禁用 HTTP 重定向、`16 MiB` 响应/SSE 总字节上限、多行 `data:` SSE 帧拼接、`sampling/createMessage` 单请求上限 8 与 `OKRON_IN_SAMPLING_HOOK=1` 递归阻断、URL query/fragment 错误脱敏、`401` 加锁强制 OAuth 刷新重试（`oauth::force_refresh_bearer_token`）、`404` `Mcp-Session-Id` 会话重建重试及会话关闭时 `HTTP DELETE`（1s 超时）。
- **统一 RAII `ExclusiveFlock`、强类型模型与模块化 CLI**：新增 `core::acquire_lock_at` / `is_locked_at`，移除废弃 `_stale_s` 参数与 `jobs::lock_stale_seconds`；新增 `AgentDef`、`McpServerDef`、`JobDef` 强类型单点校验模型；将 3,006 行 `src/cli.rs` 拆分为 `src/cli/{mod,args,gate_cmd,agent_cmd,mcp_cmd,job_cmd,webhook_cmd,ops_cmd}.rs`。
- **流式日志扫描、单调计数与只读队列**：修复 `core::rotate_log` 跳过 `i == 1` 的备份移位缺陷，并在覆写最旧备份前累加至 `internal/metrics_retired.json`；新增 `core::scan_log_rows` 流式扫描（供 `metrics.rs`、`audit.rs` 与 `status` 共用）；新增 `WebhookQueue::open_readonly`（`SQLITE_OPEN_READ_ONLY`）消除 `metrics`/`doctor` 写副作用；统一指标名 `okron_webhook_service_up`（替代 `okron_webhook_service_running`），移除 `okron_webhook_files_fetched_total` / `okron_webhook_file_fetch_failures_total`。

## 1.0.2 — 2026-12-29

### 安全边界加固（阶段 0 / P0 止血）

- **沙箱与引擎内部状态隔离**：新增 `$OKRON_HOME/internal/`（`0700`，沙箱内禁止读写），迁入 `internal/gates/`、`internal/webhook/`、`internal/defects/`、`internal/writes/`、`internal/locks/`、`internal/.sentinel`、`internal/broker.token` 与临时写授权 `internal/grants/`（保留 `$OKRON_HOME/state/` 作为 `GATE_STATE` 可写草稿区并兼容读取旧状态）。强制目录 `0700`、敏感/日志文件 `0600`、`O_NOFOLLOW` 并拒绝软链；修复 `$OKRON_HOME` 位于 `/tmp` 或 `$TMPDIR` 下时的只读重锁；移除沙箱对 `locks/`、`run/` 目录级可写权限（仅按需放行单文件 `broker.sock`）；收敛 macOS `mach-lookup`；为 Linux `bwrap` 补齐 `--unshare-pid --unshare-ipc --new-session` 与轮转日志绑定；修复 `sandbox status` 顶层 `ok` 与退出码；补充 `sampling` 沙箱失败 `hook_failed` 审计。
- **Broker 与 `okron call` 写保护闭环**：`okron call` 结合 `internal/.sentinel`、`OKRON_IN_GATE` 与一次性 `OKRON_WRITE_GRANT` 阻断 `env -u OKRON_JOB` 绕过；Broker 新增客户端 `peer_uid` 校验、`ActiveConnGuard` RAII 守卫、5s 请求行读取截止时间、禁用服务拒绝，并对无写授权请求强制单对象 JSON-RPC、只读方法白名单及工具级只读拦截。
- **ACP 权限与常驻会话修复**：`command:<glob>` 禁回退 `title` 并拦截引号外 shell 元字符、双引号内命令替换、换行/NUL 与未闭合引号；拼接 `rawInput.command` + `args`；非空未知 `rawInput` 禁回退 `title`；无 `kind` 且带命令或执行工具名时拒绝 `read:title`；非 `bypass` 严格限定 `allow_once`；常驻 `AcpRunner` 指纹忽略每轮变化的 `run_id`/`gate_context` 并纳入已启用 MCP 注册表摘要；致命错误清理检查点并按 `Arc::ptr_eq` 注销对应 `Turn`。
- **MCP 只读判定、Hub 与 OAuth 安全**：`tool_is_read_only` 改为 `destructiveHint` 优先、不剥原始 `__`、先按 `camelCase`/缩略词切词、扩充写词并默认保守归写；Hub 全部告警统一走 `core::emit_alert`、重连重建索引后重检 `cat.blocked`、`resources/read` 未知 URI 仅按匹配 `resourceTemplates` 前缀转发；OAuth 非回环强制 `https://`、阻断私网/回环 SSRF、校验 RFC 9728 `resource` 与 RFC 8414 `issuer`、`bearer_token` 刷新锁定缓存 `token_url`、校验 `getrandom`/`redirect_uri`/`open_browser` scheme，并修复 PKCE 回调阻塞模式与 `/favicon.ico` 预连接容错。

### 可靠性、丢数据修复与 CLI/CI 门禁

- **Webhook 队列与调度**：SQLite 启用 WAL；正常停机 `interrupted` 通过 `release()` 退回 `queued`（保留 `payload` 并回退 `attempts`），崩溃 `recover()` 保留 `payload`；`prune` 显式保护 `dead` 与未清空 `payload` 的 `interrupted`；`retry` 支持重放两者；任务缺失时记 `invalid` 死信保留 `payload`；耗尽重试进入 `dead` 时补发 `webhook_failed` 告警；仅对 ACP 任务创建常驻 `AcpRunner`；修复 `replace` 积压水位；HTTP 剥离 `?query` 并将 header 数组扩至 128。
- **调度、门控、服务与时间戳**：`is_locked` 与 `webhook::is_service_running` 改为只读 `LOCK_SH` 探测并配合 `acquire_lock` 短重试消除撞车；`every Nm`（`>=60s`）允许 5s 抖动容差并处理时钟回拨；`launchd` tick 改为 `StartCalendarInterval`（`Second=0`）整分对齐；校验 `jobs/` 文件名与 `name` 一致；手工 `job run` 不污染 cron `last_slot`；`--force` 不递增门控跳过计数；断路器 `budget` 恢复清零并修复 `opened` 跃迁判定；`okron check` 默认注入 `GATE_DRY_RUN=1` 阻止内置模板写盘污染；`service.rs` 补齐 `systemd` 转义、macOS `start` 不覆盖自定义配置、`disable` 调 `launchctl disable`、`--dry-run` 不建目录及 `--target auto` 识别已装 webhook 单元；`parse_iso_local` 统一支持 `+0800` 与 `YYYY-MM-DD`。
- **CLI 与 CI**：`--filter-*`/`--exclude-*`（除评论关键字外）支持 `value_delimiter = ','`；修正 `okron agent -h` 示例与策略帮助文案；GitHub Actions `ci.yml` / `release.yml` 与 `codeup-flow.yml` 补齐测试与 `openspec validate --all --strict` 门禁。

### 钩子命令可选沙箱（P0 安全边界扩展）

- **`hook_sandbox` 配置**：新增 `hook_sandbox=off|auto|sandbox-exec|bwrap`（环境变量 `OKRON_HOOK_SANDBOX` 可覆盖，默认 `off`），把 `alert_command`、`notify_command`、`sampling_command` 纳入与门控相同的 macOS `sandbox-exec` / Linux `bwrap` 文件边界：禁读 `secrets/`、禁止改写定义/配置，仅允许写 `state/`、`locks/`、`run/`、`log.jsonl` 与临时目录，保留网络与子进程。
- **fail-closed 与审计**：钩子沙箱配置非法或后端不可用时对应命令不执行并记录 `kind=sandbox, action=hook_failed`；`notify_command` 仍走 3 次重试与 `notify_failed` 告警，sampling 返回 JSON-RPC error。
- **可观测性与测试**：`okron sandbox status` 增加 `hook` 对象；`doctor` 的 `sandbox` 行显示 `gate` 与 `hook` 状态；`metrics` 增加 `okron_hook_sandbox_active|available|configured`；新增 `hook_sandbox` 测试覆盖配置/状态/doctor/metrics、notify/alert/sampling 三类钩子拦截 secrets 与定义写入、保留 state 写入以及后端缺失 fail-closed。

## 1.0.1 — 2026-12-24

### 审计汇总（后续迭代）

- **`okron audit summary [--since <time>] [--until <time>]`**：按时间范围聚合审计日志，输出 `total`、`by_kind`、`alerts_by_code`、`gates`（按 decision 统计）、`jobs`（按 status 统计）、`calls`（ok/error）与 `hub_actions`，便于值班复盘与后续控制面接入。

### Webhook 死信运维与重试抖动

- **事件状态过滤**：`okron webhook events --status <status>` 可按 `dead` / `queued` / `ok` 等精确状态过滤最近投递记录。
- **批量死信重放**：`okron webhook retry --all-dead [--job <name>] [--limit N]` 按 seq 顺序批量将 `dead` 事件重新入队（默认上限 100，1..10000），单事件 `okron webhook retry <id>` 保持兼容。
- **重试抖动**：任务新增 `webhook_retry_jitter_s`（0..3600，默认 0）及 `--webhook-retry-jitter`；失败重试延迟为 `backoff * 2^(attempt-1) + random(0..jitter)`，避免多任务同时重试造成惊群。事件记录新增 `next_retry_at` 便于排查。

### 新能力可观测性（P2 运维）

- **Doctor 扩展**：`okron doctor` 新增 `broker` 行（未配置/可达版本/不可达告警，5s 探测）、`sandbox` 行（off/生效后端/后端不可用或配置非法告警），`jobs` 行追加 `timezone=N` 展示使用 IANA 时区的任务数。
- **Metrics 扩展**：`okron metrics` 新增 gauge `okron_gate_sandbox_active|available|configured` 与 `okron_broker_configured`；新增日志计数器 `okron_webhook_rate_limited_total`、`okron_webhook_files_fetched_total`、`okron_webhook_file_fetch_failures_total`、`okron_oauth_discoveries_total`、`okron_oauth_discovery_failures_total`，以及按 `ok=true/false` 拆分的 `okron_broker_http_mcp_requests_total|failures_total` 与 `okron_mcp_sampling_requests_total|failures_total`。
- **审计与测试**：采样应答新增 `hub.sampling`（`ok=true/false`）审计，OAuth 自动发现失败新增 `oauth.discovery_failed` 审计；新增 `observability_new_features` 测试覆盖 doctor Broker 可达/不可达、sandbox、timezone 计数与 metrics 全部新计数/ gauge，并扩展 sampling/oauth 测试验证审计落盘。

### 实机 CLI Provider 矩阵（Claude / Codex，P2 生态）

- **可门控实机 CLI E2E**：新增 `tests/real_cli_providers.rs`，设置 `OKRON_REAL_CLI_TESTS=1` 且本机存在 `claude`/`codex` 时，通过 `okron agent add --preset ...` 与 `okron agent test --exec` 真实拉起 Claude Code 与 Codex CLI：本地 mock Anthropic/OpenAI Responses SSE 服务、隔离临时 `HOME`/`CLAUDE_CONFIG_DIR`/`CODEX_HOME`、dummy API key，不读取宿主登录态、不发起付费调用；验证 argv 提示词投递、stdout 采集、退出码与请求体。未设置环境变量或缺少二进制时自动跳过。
- **矩阵更新**：`docs/providers.md` 将 `claude`（Claude Code v2.1.352）与 `codex`（Codex CLI v0.179.0）标记为实机 CLI 端到端已验证，`hermes-acp` 版本更新为 `v1.0.4+1498.ge84079c`，`qoder-acp` 标注本机未安装 `qodercli` 的环境阻塞；说明与 ACP 本地 mock 测试的边界。

### 调度时区与 DST（P2 调度）

- **Cron 任务级时区**：`okron job add ... --timezone <IANA>`（`timezone` 字段，IANA 名称最长 128 字符，仅适用于 cron 任务）按指定时区计算 Cron 字段与 `last_slot`，缺省保持系统本地时区；`job add` 与加载定义时校验非法/非 cron 时区。
- **DST 语义**：春季前跳被跳过的不存在墙上时间不触发；秋季回拨时同一墙上分钟在两次真实时间（相隔一小时）分别触发，同分钟重复 tick 仍通过 `last_slot` + 120 秒 `last_run_at` 窗口去重，兼容历史 `last_slot` 格式。
- **测试与依赖**：引入编译期 `chrono-tz` 时区库（无额外运行时依赖）；新增 `schedule_timezone` 测试覆盖配置/字段校验、Asia/Shanghai 跨日 tick、America/New_York 春季前跳/秋季回拨端到端 tick、核心 DST 去重窗口与 `cron_matches_tz` 星期字段。

### MCP HTTP Sampling（P2 生态）

- **HTTP POST SSE 采样请求**：HTTP MCP 上游在工具调用的 `text/event-stream` 响应流中发起 `sampling/createMessage` 时，Hub 按事件流读取服务端请求，调用本地 `sampling_command`，并通过独立 POST（携带协议头、会话 ID 与 secrets/OAuth）回传 JSON-RPC 应答，再继续读取直到匹配的最终响应；未配置 sampling command 时回传 `-32601` 错误而非挂起。
- **Broker 侧转发**：启用 `broker_socket` 时由 Broker 在上游侧解析 SSE 采样请求并执行本地命令/回传应答，Hub 客户端只接收最终响应；继续复用 Broker 注入的 secrets 与 OAuth 头。
- **解析加固**：SSE 响应解析仅匹配无 `method` 字段且 id 对应的 JSON-RPC 响应，避免与服务端请求 id 冲突；新增 `http_sampling` 端到端测试覆盖直连 SSE 采样往返、会话头、未配置命令错误回传，以及 Broker 模式采样与自定义凭据头。

### MCP HTTP OAuth 自动发现（P2 生态）

- **无 issuer 自动发现**：`okron mcp add <name> --url <http(s) url> --oauth-client-id <id>` 现可省略 `--oauth-token-url` / `--oauth-issuer`；`okron mcp oauth` / Broker 刷新时自动探测：GET MCP 端点解析 `WWW-Authenticate: Bearer resource_metadata=...`，否则尝试 `/.well-known/oauth-protected-resource<path>` 与 `/.well-known/oauth-protected-resource`，按 `authorization_servers` 拉取授权服务器元数据（OAuth/OIDC discovery），并用进程内 1 小时缓存避免重复探测；发现成功写 `kind=oauth action=discovered` 审计。
- **安全与兼容**：发现与令牌请求禁用 HTTP 重定向；`bearer_token` 在检查缓存前不触发发现，有效缓存命中零额外请求；`mcp add --oauth-issuer` 与显式 token/authorization URL 行为保持兼容。新增 `oauth_auto_discovery` 端到端测试覆盖 WWW-Authenticate、path-aware well-known 回退、client_credentials 登录、缓存 0600、审计与自动发现失败无缓存。

### Webhook 任务级限流与反代模板（P2 运维）

- **令牌桶限流**：任务新增 `webhook_rate_per_min`（CLI `--webhook-rate-per-min`，0..60000，默认 0 不限）；Webhook 服务对验签通过且启用的请求按任务扣减令牌，超出返回 `429 {"status":"rate_limited"}` 与 `Retry-After: 1`，写 `webhook.rate_limited` 审计；未通过验签的请求不消耗配额。令牌桶支持按时间补充，含时间注入单元测试。
- **反向代理模板**：`docs/install.md` 新增 Nginx（`limit_req` + 32k 体积限制 + 签名头透传）与 Caddy 2 模板及部署注意事项；README 补充限流参数与 429 响应契约。新增 `webhook_rate_limit` 测试覆盖参数校验、无效签名不扣配额、超限 429、事件不落库与令牌桶补充。

### ACP 流式进度与附件元数据（P2 生态）

- **流式进度**：`okron agent test <name> --exec --stream` 在 stderr 实时输出 ACP `session/update` 精简进度行（`[message]` / `[thought]` / `[tool]`），stdout 仍只输出最终 JSON 摘要；`AcpRunner::call_with_sink` 提供增量回调，不改变默认调用行为。
- **附件支持**：`agent_message_chunk` 与 `tool_call_update` 支持 `image` / `audio` / `resource_link` / `resource` ContentBlock，输出占位符与资源文本；ACP 结果与 run record 新增 `attachments` 元数据数组（去重上限 50，含类型/mime/uri/text_chars/blob_bytes/短 sha256），永不保存或输出 base64 `data` 与 blob 原始内容。新增 `acp_stream_attachments` 测试覆盖流式顺序、附件元数据、原始数据不泄露与 run record 持久化。

### Webhook PR/MR 变更文件 API 回退（P1 生态）

- **changed files 自动拉取**：任务新增 `--webhook-fetch-files`、`--webhook-api-token-env`、`--webhook-api-base`（`webhook_fetch_files` / `webhook_api_token_env` / `webhook_api_base`）。当 `github` / `gitlab` PR/MR payload 不含变更文件且过滤规则包含 `paths` 或 `exclude_paths` 时，Webhook 服务经平台 API 拉取 changed files 再过滤：GitHub 分页最多 1000 条并校验响应结构，GitLab `/changes` 校验 changes 数组；token 仅从环境变量读取，不落日志。
- **fail-closed 与可观测性**：API 失败、token 缺失、响应过大/畸形或 GitHub 超过 1000 个文件时返回 `503 file_fetch_failed` 不入队，记录 `webhook.files_fetch_failed` 审计与 `webhook_file_fetch_failed` 告警；成功记录 `files_fetched` 计数。仅支持 `github` / `gitlab` 源，其他源或非法 env 名/base 在 `job add` 时拒绝。新增 `webhook_files_api` 测试覆盖参数校验、GitHub/GitLab 端到端回退、路径过滤、API 失败 fail-closed 与解析器。

### 门控执行沙箱（P0 安全边界）

- **可选系统沙箱**：新增配置 `gate_sandbox`（`off`/`auto`/`sandbox-exec`/`bwrap`，环境变量 `OKRON_GATE_SANDBOX` 可覆盖）与 `okron sandbox status`。启用后 `okron check`/`tick`/Webhook 唤醒的门控脚本在 macOS `sandbox-exec` 或 Linux `bwrap` 中执行：禁止读取 `$OKRON_HOME/secrets` 与改写任务/门控/MCP 定义和配置，仅允许写 `state/`、`locks/`、`run/`、`log.jsonl` 与临时目录；保留网络与子进程，门控内仍可调用 `okron call`。
- **fail-closed 与回归测试**：配置的后端不可用时门控直接失败而不是无沙箱执行；新增 `sandbox_gate` 测试覆盖配置校验、`sandbox status`、secrets/定义写入拦截、状态目录可写、内置模板与 `okron call` 兼容以及缺失后端 fail-closed。文档与 `SECURITY.md` 同步说明沙箱仅覆盖门控进程及与凭据 Broker 的组合方式。

### 凭据 Broker（P0 安全边界 MVP）

- **HTTP MCP 凭据外置**：新增 `okron broker serve [--socket <path>]` 与 `okron broker status`，在 `0600` Unix socket 上代理 HTTP MCP 请求；配置 `broker_socket`（或 `OKRON_BROKER_SOCKET`）后，Hub 只发送 JSON-RPC 与白名单协议头，由 Broker 读取 `secrets/<server>.json`、注入 `Authorization`/自定义头并按需刷新 OAuth 令牌，客户端不接触原始凭据。
- **约束与审计**：Broker 仅允许访问 `mcp` 注册表中的 HTTP(S) 上游、丢弃客户端自带凭据头、校验对端 UID、限制单实例与 32 路并发、拒绝删除非 socket 路径，且仅记录 `kind=broker` 元数据审计；不可达时 fail-closed。`broker_mcp` 测试覆盖静态密钥注入、客户端伪造头被忽略、OAuth 过期刷新、单实例互斥、非 socket 保护与 0600 权限。

### 调度可靠性与门控工具链（后续迭代）

- **Cron 宏**：调度表达式支持 `@hourly` / `@daily` / `@midnight` / `@weekly` / `@monthly` / `@yearly` / `@annually`，与 5 段 Cron 等价解析。
- **runs 年龄保留**：新增配置 `runs_max_age_days`（环境变量 `OKRON_RUNS_MAX_AGE_DAYS`）与 `runs prune --max-age-days N`，按文件 mtime 删除过期 run record，可与 `runs_keep` 同时生效。
- **通知可靠性**：`notify_command` 失败自动重试至多 3 次（带退避并记录 `kind=notify action=retry`），全部失败触发 `notify_failed` 告警。
- **门控试跑与模板**：`okron check <gate> --env K=V` 支持注入额外环境变量；新增 `rss-atom` 门控模板（`FEED_URL` 的 RSS/Atom 条目变化检测），模板库达到 4 个。

### 后续迭代（审计导出与排除过滤）

- **审计日志导出**：新增 `okron audit export`，按 `--since/--until`（相对时长或本地/RFC3339）、`--kind`、`--job`、`--gate`、`--code` 过滤，按时间先后读取 `log.jsonl` 与轮转备份，支持 `--limit` 与 `--pretty` JSON 数组输出。
- **Webhook 排除过滤**：过滤规则新增 `exclude_events` / `exclude_actions` / `exclude_branches` / `exclude_paths` / `exclude_labels` / `exclude_comment_contains` 六类排除字段及对应 CLI `--exclude-*` 参数；正向与排除规则可叠加，任一排除命中即返回 `202 filtered` 且不入队。

## 1.0.0 — 2026-12-17

### 生产运维与可观测性

- **配置与统一告警**：新增 `okron config show|set|unset`（`$OKRON_HOME/config.json`，0600，支持 `alert_command`、`runs_keep`，环境变量 `OKRON_ALERT_COMMAND` / `OKRON_RUNS_KEEP` 可覆盖）；断路器打开、任务失败、Webhook 失败与配置缺陷统一写 `kind=alert` 日志，并在配置 `alert_command` 时以 JSON 行调用本地钩子（10s 超时，失败不影响主流程）。
- **指标与健康**：新增 `okron metrics`（Prometheus 文本，覆盖 gate 计数/断路器、job 状态、Webhook 队列与服务状态）；Webhook 服务新增回环 `GET /healthz` 与 `GET /metrics`；`doctor` 新增告警配置、runs 占用、服务单元与 Provider 可用性检查。
- **调度运维**：任务新增 `max_retries` / `retry_backoff_s`（`--max-retries` / `--retry-backoff`）对 `error`/`timeout` 重试并在 run record 记录 `attempts`；`tick` 与 Webhook 分发后按 `runs_keep` 自动裁剪运行记录；`notify_command` 现在真正传入 `OKRON_JOB` / `OKRON_RUN_ID` / `OKRON_STATUS` / `OKRON_EXIT` 环境变量。
- **门控模板**：新增 `okron gate init basic|git-changes|http-json [--name <gate>] [--force]` 内置模板库。

### Webhook 生产化

- **入队前事件过滤**：`job add` 支持 `--filter-event` / `--filter-action` / `--filter-branch` / `--filter-path` / `--filter-label` / `--filter-comment`（支持 glob）；未命中返回 `202 {"status":"filtered"}` 且不落库、不唤醒 Agent。
- **死信与重放**：失败事件（`error`/`timeout`）进入 `dead` 终态，SQLite 自动迁移新增 `attempts` / `last_error` 列并保留 payload；新增 `okron webhook retry <event_id> [--job <name>]` 重新入队。

### MCP Hub / Agent 生态与 v1 收口

- **MCP 按上游超时**：`okron mcp add` 新增 `--connect-timeout` / `--call-timeout`，Hub 优先使用 server 级配置并回退全局环境变量；`okron mcp serve` 的 `initialize` 非阻塞与后台发现作为正式行为写入规格。
- **Provider 兼容矩阵与安全边界文档**：新增 [docs/providers.md](docs/providers.md) 与 [SECURITY.md](SECURITY.md)，明确已实机验证的 OpenCode / Hermes ACP 与预设矩阵、同 UID 策略边界、Webhook 公网反代建议。
- **v1 清理与发布**：移除已弃用的 `okron mcp export` 子命令与初始 `generated/` 目录创建；新增 GitHub Actions Linux/macOS CI 与 Release 构建工作流、发布说明 [docs/release-v1.0.0.md](docs/release-v1.0.0.md)，发布 `v1.0.0`（仅支持 macOS/Linux，Windows 留待后续）。

### 后续加固（review 修复）

- **异步告警队列**：告警钩子改为有界后台队列（上限 64，单次超时 10s，丢弃最旧积压），CLI 退出前有限时间 flush，不再在门控/任务锁内阻塞主流程；钩子注入 `OKRON_IN_ALERT_HOOK=1` 防递归。
- **独立 Webhook 去重表**：新增 `webhook_dedupe` 表并回填历史事件；终态事件裁剪后旧 `(job, id)` 仍拒绝重放。
- **Webhook 自动退避重试**：任务新增 `webhook_max_retries`（默认 2）与 `webhook_retry_backoff_s`（默认 30），失败事件按指数退避自动重排，耗尽进入 `dead`，仍可 `okron webhook retry` 手动重放；队列新增 `next_retry_at` 调度列。
- **路径过滤扩展与文档**：递归提取 `commits[].added/modified/removed`、`files`、`changes`、`path/filename/new_path/old_path` 等字段；明确不含文件列表的平台事件应使用 gate 兜底。
- **观测只读与 doctor 增强**：`okron metrics` 使用只读任务加载不产生告警写入；`okron doctor` 显示 Provider 版本以及 systemd/launchd 用户级/系统级服务单元状态。

### 稳定打磨（v1.0.x）

- **MCP 重连一致性**：上游断线重连后重建工具/resources/templates/prompts 全局索引，重连后新增或改名的工具可立即出现在 `tools/list` 并正确路由；上游不支持的 `resources/templates/list` 不再产生噪声告警日志。
- **OAuth 并发与 PKCE 验证**：token 缓存刷新在 `oauth-<server>` 文件锁内串行执行；新增本地模拟 OAuth 服务器端到端测试，覆盖 S256 PKCE、state 校验、授权码交换与 0600 缓存。
- **运维指标扩展**：`okron metrics` 新增 Webhook 精确状态事件、死信、告警队列丢弃、OAuth 刷新失败、MCP 上游失败/重连与 Webhook 失败计数器；Webhook `/metrics` 同步新增精确状态与死信指标。
- **Doctor 增强**：新增 OAuth 缓存状态汇总、Webhook `dead` / 积压提示，以及 `okron doctor --probe` 对每个 MCP 上游的 3s 连通性探测（工具/资源/prompt 计数）。
- **发布链路加固**：Release 工作流改为 Linux 独立构建 + 单 macOS Intel runner 交叉构建 x86_64/aarch64，支持 `workflow_dispatch` 演练与对已有 Release 资产的幂等上传更新。

### MCP Hub 生态补全与旧式导出清理

- **Resources / Prompts**：MCP Hub 新增 `resources/list`、`resources/templates/list`、`resources/read`（原始 URI，重复 URI 取首个上游）与 `prompts/list`、`prompts/get`（`<server>__<prompt>` 命名空间），初始化能力声明同步暴露。
- **Sampling**：上游发起 `sampling/createMessage` 时，Hub 调用配置的 `sampling_command`（或 `OKRON_HUB_SAMPLING_COMMAND`）以 JSON stdin/stdout 应答；未配置时返回明确 JSON-RPC 错误。stdio 上游支持，HTTP 上游暂不支持服务端主动请求。
- **上游自动重连**：上游进程退出/连接错误时自动重新 `initialize`、`tools/list` 并刷新 resources/prompts，再重试当前工具/资源/prompt 请求一次。
- **OAuth 2.0**：`okron mcp add` 支持 `--oauth-token-url`、`--oauth-authorization-url`、`--oauth-issuer`、`--oauth-client-id`、`--oauth-scopes`、`--oauth-redirect-uri`；新增 `okron mcp oauth <name> [--client-secret ...] [--refresh-token ...] [--no-browser]`，支持 client_credentials、refresh_token 自动续期、issuer 元数据发现与 PKCE 授权码登录，令牌缓存 `secrets/<name>.oauth.json`（0600）。
- **移除旧式 `mcp_target`**：删除 CLI `--mcp-target`、Agent 定义字段、预设中的 `mcp_target`、`mcp export` 运行时导出函数、`generated/` 写入及 `OKRON_MCP_CONFIG` 注入；CLI Agent 统一通过 MCP Hub 或自身配置接入工具。

### 架构升级（Rust 单二进制重写）

- **全量 Rust 原生单二进制（零外部运行时依赖）**：移除 Python 包与第三方 `mcp` SDK 运行时依赖，将门控引擎、任务调度、内嵌 ACP JSON-RPC 运行时、内置 MCP Hub（`stdio` + Streamable `http` SSE/JSON）、`okron call` 与 SQLite Webhook 服务统一编译为单个 `okron` 原生可执行文件。
- **100% 原地状态与协议兼容**：完整保留 `~/.okron`（及 `~/.okcron`、`~/.okdokit` 回退）下的 JSON/SQLite 文件结构、`OKRON_*` / `OKCRON_*` / `OKDO_*` 环境变量、`GATE/1` 门控协议（并新增 `GATE_CURSOR` / `OKRON_CURSOR` 环境变量透传）与 `okcron` 命令兼容软链。

### 新增（详尽 CLI 帮助、Shell 自动补全与跨平台服务管理）

- **结构化中文帮助手册**：全面重写 `okron -h` / `--help` 及全部子命令说明，清晰展示「零 Token 门控前置」核心用途、各子命令职责、退出码契约与开箱即用示例。
- **Shell 命令补全（`okron completions`）**：支持生成 `zsh`、`bash`、`fish` 补全脚本，并支持 `okron completions --install` 自动识别当前 Shell 并写入标准补全目录（`scripts/install.sh` / `make install` 默认自动部署）。
- **系统服务生命周期管理（`okron service`）**：新增 `okron service enable | disable | start | stop | restart | status`，在 Linux 上原生生成并托管 `systemd`（`okron-tick.service`、`okron-tick.timer`、`okron-webhook.service`，支持 `--user` 与 `--system`），在 macOS 上原生生成并托管 `launchd`（`com.okron.tick.plist`、`com.okron.webhook.plist`），支持 `--target auto|all|tick|webhook`、`--backend`、`--dry-run` 与 `disable --remove`。

### 修复（安全与稳定性）

- **名称路径穿越防护**：`job` / `agent` / `mcp` 的加载与删除、`runs prune --job`、`job logs` 统一校验名称格式，拒绝 `/`、`..` 与绝对路径，防止删除或改写状态目录外的 JSON 文件。
- **调度解析校验**：`every 0m` 等零间隔不再被写入；间隔换算使用溢出检查，超大间隔返回明确错误而非 panic。
- **单任务锁改 `flock`**：替换基于 mtime 的 stale 删除逻辑，避免并发抢占双持有；stale 超时计算同步考虑任务与 Agent 的 `timeout_s`。
- **Webhook 与平台细节**：请求头大小限制不再被单次读缓冲绕过；单轮 accept 设有上限避免本地连接洪峰饿死队列调度；`launchd` `restart` 在服务未加载时先 `bootstrap`；CLI 模式 Agent `command` 支持模板变量展开；Hermes 实机用例仅在宿主日志确认收到 okron MCP 注册后才 SKIP，不再掩盖 okron 侧回归。
- **MCP Hub 非阻塞初始化**：`okron mcp serve` 现在立即响应 `initialize` / `ping`，上游 MCP 发现放到后台线程；`tools/list` / `tools/call` 首次按需等待目录就绪，避免慢启动上游（npx、容器、网络或繁忙机器）把 MCP 握手拖过客户端连接超时（如 Hermes ACP 的 5s `connect_timeout`）。

### 验收与工程化

- **全套 Rust 自动化与双真实 ACP 联调通过**：`cargo clippy --all-targets -- -D warnings` 零警告通过；完成核心单元/集成测试及本机真实 **OpenCode ACP v2.5.1**（Code Mode MCP Hub 只读调用与写拦截、`session/request_permission` 命令白名单与文件名伪装防护、`session/cancel` 替换与 `session/load` 恢复）和 **Hermes Agent ACP v0.23.6**（`tool_search`/`tool_call` MCP Hub 桥接、会话热复用、`session/cancel` 与 `session/load` 恢复）端到端验收。
- 更新 `Makefile`、`scripts/install.sh`、`codeup-flow.yml`（Rust CI 流水线）与 OpenSpec 归档。

## 0.16.0 — 2026-12-14

### 新增（外部 Webhook 原生验签与运维管理）

- **多源 Webhook 原生验签**：`job add --schedule webhook` 新增 `--webhook-source okron|github|gitlab|codeup`（默认 `okron`，严格按任务声明协议验签，禁止跨协议降级）：
  - `github`：校验 `X-GitHub-Delivery` 与 `X-Hub-Signature-256`（对原始请求体 HMAC-SHA256），透传 `X-GitHub-Event`；
  - `gitlab`：校验 `X-Gitlab-Token` 与 `X-Gitlab-Event-UUID`（兼容 `X-Request-Id`），透传 `X-Gitlab-Event`；
  - `codeup`：校验 `X-Codeup-Token`（兼容 `X-Gitlab-Token`）与 `X-Codeup-Delivery`（兼容 `X-Gitlab-Event-UUID` / `X-Request-Id` / `X-EagleEye-TraceId`），透传 `X-Codeup-Event`。
- **按任务隔离签名密钥**：`okron webhook init --job <name>` 生成 `0600` 的 `secrets/webhook-<job>.key`；服务端优先使用任务专属密钥，不存在时回退全局 `secrets/webhook.key`。
- **SQLite 队列终态裁剪**：新增 `okron webhook prune [--keep 500] [--job <name>] [--dry-run]`，并在运行期自动按单任务上限（默认保留最近 1000 条终态记录）裁剪历史，活跃（`queued` / `running`）事件永不删除。
- **运维体检与结构化观测**：`okron doctor` 新增 `webhook :` 行（服务运行态、密钥有效性与队列统计）；`okron status` 新增 `--json` 输出；`docs/install.md` 补充 `webhook serve` 的 `launchd` 与 `systemd` 守护模板。

### 新增与加固（OpenCode ACP 一等支持与权限边界）

- **新增 `opencode-acp` 预设**：默认启动 `opencode acp`、`protocol=acp`、`permission_policy=read`。
- **移除 `okdo` 命令脚本别名**：保留 `okron` 与 `okcron` 可执行入口以及 `OKDO_*` / `~/.okdokit` 兼容读取，避免全局安装时与本机同名原生 `okdo` 二进制冲突。
- **显式工具名优先匹配白名单**：当 Provider 在 `toolCall` 中提供显式工具名（如 OpenCode `name="write", title="<filename>"`）时，`tool:<glob>` 与裸工具名规则仅匹配工具名，防止目标文件名（如 `apply_patch`）与白名单同名而误批其他写工具；仅在工具名缺失时回退匹配 `title`。
- 新增 `tests/test_opencode_acp.py` 本机真实 OpenCode ACP v2.5.1 全链路测试与 `tests/test_webhook_ops.py`，测试总数 **221**；OpenSpec `add-webhook-ops-and-opencode-acp` 校验通过并归档。

### 真实 Provider 验收矩阵

- **OpenCode v2.5.1（`opencode acp`）实测通过**：支持原生 `session/request_permission`（`shell` 命中 `auto:command:git *` 自动放行、`rm -rf` 与伪装文件名的 `write` 自动拒绝）、`--mcp-hub gate` 通过 OpenCode Code Mode `execute` 调用只读工具并拦截写工具、运行中 `session/cancel` 约 110ms 确认取消（`stop_reason=cancelled`）、进程重启后 `session/load` 约 780ms 恢复会话历史并重绑 MCP Hub。
- **Hermes Agent v0.23.6（`hermes acp`）复核通过**：冷启动网关 + MCP Hub `tool_search` / `tool_call` 只读调用、会话复用、`session/cancel` 与 `session/load` 均保持兼容。

## 0.15.0 — 未发布

### 修复（ACP 稳定性与权限边界）

- **命令白名单不再误批非执行类操作**：`command:<glob>` 仅匹配 `toolCall.kind=execute` 的请求，避免编辑类请求因携带命令文本获批。
- **未分类工具标题严格按词边界识别读动词**：仅在无 `kind`、标题首词为读动词且不含写动词时按读类放行，修复 `update budget`（含子串 `get`）与 `read and update` 被误判为只读的问题；裸条目不再把 `all` / `any` 当作通配符。
- **缺失结束原因不再伪造成功**：Provider 返回无 `stopReason` 的对象时记录 `status=error`、`stop_reason=null`。
- **ACP 启动参数与环境模板完整展开**：`command`、`args`、`cwd`、`env` 在启动前按单遍占位符展开，并与 run record 的 `argv` 一致。
- **进程组可靠回收**：`stop_process` 基于初始进程组 PGID 探测存活成员并升级 `SIGTERM` → `SIGKILL`，即使组长提前退出或派生子进程忽略 `SIGTERM` 也不会残留后台进程或阻塞管道。

### 新增（Webhook 事件触发）

- 新增本机回环事件服务：`okron webhook init`（生成 `0600` 签名密钥 `$OKRON_HOME/secrets/webhook.key`）、`okron webhook serve`（仅监听 `127.0.0.1`，单实例文件锁保护）、`okron webhook events`（审计最近投递状态，不暴露请求体）。
- HMAC-SHA256 验签与持久队列：`POST /webhook/<job>` 校验 `X-Okron-Id`、`X-Okron-Timestamp`（±300s 时间窗）、`X-Okron-Signature`（签名原文 `<timestamp>.<job>.<event_id>.<raw_body>`）及 32 KiB 体积上限；SQLite 按 `(job, id)` 持久去重（首次 `202`，重投 `200`）。
- 事件调度与策略：`job add --schedule webhook --after-agent queue|merge|replace`（默认 `queue`；`tick` 自动跳过 Webhook 任务）。支持单任务 FIFO、待处理事件合并（上限 16 条 / 64 KiB）以及运行中 ACP 轮次取消后同会话替换（`replace`）。
- 门控与锁协同：门控通过 `OKRON_EVENT_FILE`（`0600` 临时 JSON 文件）读取当前批次事件，返回 `skip` 时不创建 Agent 会话；与手工 `okron job run` 共用单任务锁，锁占用时跳过且不阻塞其他待执行任务。服务重启后保留 `queued` 事件，将未知结果的 `running` 事件标为 `interrupted`，避免静默重放。

### 新增（ACP × MCP Hub 与会话恢复）

- ACP 按需接入 MCP Hub：`agent add --mcp-hub gate|agent`（默认关闭，与 `--mcp-target` 互斥），在 `session/new` 与 `session/load` 中注入本机 stdio `okron mcp serve --profile <profile>`，不暴露远程凭据。
- 任务级常驻会话与按能力恢复：Webhook 模式下按任务及配置指纹隔离 `AcpRunner` 会话，run record 新增 `session_action`（`new` / `reused` / `loaded` / `fallback`）。仅在 Provider 声明 `agentCapabilities.loadSession=true` 时发起 `session/load`，不支持或加载被拒时回退 `session/new` 并记审计日志；未确认取消时丢弃检查点并重建进程。
- ACP 握手与建会话超时上调至 60s（`STARTUP_TIMEOUT_S`），兼容冷启动需拉起网关与 MCP 子进程的真实 Provider。
- `okron doctor` 扩展检查 `secrets/` 下全部密钥文件（含 `webhook.key`）的权限。
- 新增 48 条回归与端到端测试，测试总数 **213**；OpenSpec `add-webhook-trigger` 校验通过并归档。

### 兼容性

- `tick` 定时任务保持无常驻进程与 ephemeral ACP 行为；`mcp_hub` 默认关闭，存量 agent / job 定义完全兼容。

### 真实 Provider 验收与边界

- 已使用本机 **Hermes Agent v0.23.6**（`hermes acp`）配合隔离 `HERMES_HOME` 完成联调验收：冷启动网关 + `okron mcp serve --profile gate` 握手约 12.9s，只读工具经 Hermes `tool_search` / `tool_call` 桥接调用成功且写工具被隐藏；同会话热复用约 155ms；运行中 `session/cancel` 约 570ms 确认取消（`stop_reason=cancelled`）；跨进程重启后 `session/load` 约 2.7s 恢复同一 `session_id` 与历史上下文并继续调用 MCP Hub。
- 延续已知边界：客户端权限策略仅作用于 Provider 主动发起的 `session/request_permission`；Hermes ACP 执行内置 `terminal` 工具时不发起客户端权限请求，强隔离仍需结合 Provider 侧审批配置或操作系统隔离。

## 0.13.0 — 未发布

### 新增

- ACP 权限策略新增 `auto`：自动放行读类与白名单命中的工具/命令，白名单为空时等同 `read`，不会无条件放行写操作。
- agent 新增 `permission_allow` 白名单，支持 `kind:<glob>`、`tool:<glob>`、`command:<glob>`、裸条目与 `*`；`write` 配置白名单后收窄写操作。
- `agent add` 新增 `--permission-allow`、`--allow-tool`、`--allow-command`；`--permission-policy` 接受 `auto`。
- 权限摘要记录命中规则（如 `[permission] execute allowed via auto:command:git *`），便于审计。
- 新增 7 条 ACP/权限测试；测试总数 165。`docs/acp.md` 增加授权模型、白名单语法与边界说明。

### 兼容性

- `permission_policy` 缺省仍为 `read`；缺少 `permission_allow` 的存量 agent 等价于空列表。
- `read` / `bypass` 与非空白名单组合会在注册/加载时拒绝；CLI agent 不读取权限策略，行为不变。

### 已知边界

- 权限策略只作用于 Provider 主动发起的 `session/request_permission`。实测 Hermes ACP 执行 `terminal` 工具时不发权限请求，`auto` 白名单既不会命中也无法阻断；这类 Provider 需要同时配置 `permission_mode` 或在 Provider 侧设审批。okron 不会把“未收到请求”记为已批准。

## 0.12.0 — 未发布

### 新增

- ACP 一等公民：新增 `protocol=acp` 的 Agent 运行时，内嵌 JSON-RPC over stdio，支持 `initialize` / `session/new` / `session/prompt` / `session/cancel` / `session/update` / `session/request_permission`。
- `AcpProvider` / `AcpSession` / `Turn` 支持同一 session 取消后再次 prompt，为后续 webhook 的 `after_agent=replace` 留出原语。
- ACP 权限策略 `read`（默认）/ `write` / `bypass`；`permission_mode` 透传 `session/set_mode`。
- 新增 `hermes-acp`、`qoder-acp` preset；`agent add` 支持 `--protocol`、`--permission-mode`、`--permission-policy`。
- run record 新增 `protocol`、`session_id`、`stop_reason`。
- 新增 `tests/fixtures/fake_acp.py` 与 10 条 ACP 测试；测试总数 158。
- 新增 `docs/acp.md`；README 增加 ACP/CLI 选择与权限说明。

### 兼容性

- `protocol` 缺省 `cli`，存量 agent/job 定义不改。
- 原有 CLI preset、`prompt_mode`、超时与进程组回收行为保持不变。

## 0.11.0 — 未发布

### 变更

- 产品名修正为 `okron`：发行包、import 包、主命令、默认状态目录、远端仓库与 Codeup 流水线统一为 `okron`。
- 兼容旧名：`okcron`、`okdo` 命令别名，`OKCRON_*`、`OKDO_*` 环境变量，`~/.okcron`、`~/.okdokit` 状态目录继续可用；新安装默认 `~/.okron`。
- 本地工作目录迁到 `~/Workspace/okron`，cron 改为 `okron tick` 写入 `~/.okron/tick.log`。
- Codeup 仓库迁到 `okron` 路径（新仓库 id `7800413`），旧 `okcron` 仓库迁移后已删除；流水线 `okron-ci` 已切到新仓库并跑绿。
- 测试增加到 148 条，新增旧前缀环境变量与状态目录回退的回归测试。

## 0.10.0 — 未发布

### 变更

- 产品更名为 `okcron`：发行包、import 包与命令都是 `okcron`。向后兼容保留 `okdo` 命令别名、`OKDO_*` 环境变量和 `~/.okdokit` 状态目录；新安装默认 `~/.okcron`，迁移只需 `mv ~/.okdokit ~/.okcron`。
- `okcron status` 在末尾列出最近 5 条告警（secrets 权限、坏定义、hub 重复工具等），不用再翻 `log.jsonl`。
- 仓库移除 v0.2 的 `prototype/`（历史保留在 git）与 `.hermes/`（改为本地忽略）。
- 增加 ruff / mypy 配置、GitHub Actions CI 与 `Makefile`；测试 145 条。
- 新增 `codeup-flow.yml`：Codeup 推送/MR 触发，公共北京集群，`uv` 拉 Python 3.12 后跑 ruff / mypy / pytest。
- 修复 `--home` 被 `OKCRON_HOME` 覆盖、`OKCRON_PROTOCOL` 未生效、`status` 重复展示 active circuit 告警。

## 0.9.0 — 未发布

首个可安装版本，行为等价于 v0.2 原型，并补齐测试与 hub。

### 新增

- `okdo mcp serve`：一个 stdio 条目聚合全部上游，工具名 `server__tool`，`--profile gate` 只暴露只读工具，单上游故障隔离。
- `okdo call`：门控侧一次性调用，默认只读，超时与输出上限，每次调用落审计。
- `src/okdokit/` 包结构：`core` / `gate` / `agents` / `mcp` / `hub` / `call` / `jobs` / `cli`。
- 141 条 pytest：GATE/1 协议、失败策略、断路器（含告警去重）、跳过预算、水位线、harness 超时树杀、MCP 导出、hub 路由/故障隔离/并发连接、工具级只读策略、调用契约、调度并发与去重、坏定义隔离、凭据形状、日志轮转与跨轮转统计、并发锁与读侧传输校验、CLI 健壮性、坏定义诊断与保留策略。
- `docs/gate-authoring.md`、`docs/install.md`。
- Apache-2.0 `LICENSE`。
- OpenSpec：`add-mcp-hub-and-gate-call` 已归档，主 specs（agent-harness / gate-protocol / gate-tool-access / job-scheduling / mcp-hub）从 delta 合并发布。

### 新增（定时驱动）

- 安装文档给出两套外部定时器：macOS launchd（`StartInterval=60`，推荐）与 Linux cron；launchd 必须写 `okdo` 绝对路径，cron 在 macOS 上可能被 TCC 拦住（表现为 `tick.log` 不更新）。
- `okdo doctor` 的门控搜索路径按真实路径去重，`OKDO_GATE_DIRS` 与 `$OKDO_HOME/gates` 重合时不再打印两遍。

### 修复（全面审计 P0/P1）

- **一个坏的任务定义不再拖垮整轮调度**：`tick` 逐任务校验持久化定义（名字/cron/interval/prompt/字段类型），坏定义只跳过自己并记一条 `job_invalid` 告警（同一问题只报一次）；此前一份手写坏 cron 会让整轮 `tick` 抛 `ValueError`，所有任务停摆。
- **判定字段类型错误计入门控失败**：`not_before` 必须是 epoch 数字、`max_consecutive_skips` 必须是非负整数；类型不符走失败策略并累加连续失败，断路器照常打开。此前会抛 `ValueError` 越过状态保存，断路器永远不开。
- **`run_id` 加随机后缀**：同一秒内两次执行不再互相覆盖 run record。
- **手工 `okdo job run` 与 tick 共用单飞锁**：锁被占用时返回 1 并打印 `locked`，不再并发跑同一个任务。
- **Codex 导出合法化**：带 `.` 的 server 名加引号（避免变成嵌套表），字符串里的换行/制表符/控制字符正确转义。
- **`generated/mcp.*` 原子写**：临时文件 + `os.replace`，并发读者不会读到半截配置。
- **占位符单遍展开**：提示词正文里的 `{{...}}` 不再被误删（此前 `hello {{world}}` 会变成 `hello`）。

### 修复（全面审计 P2）

- **`okdo status` 容忍坏日志行**：缺 `gate`、`ms` 不是数字的截断行只跳过，不再 `KeyError` 整条命令失败。
- **非法输入干净报错**：坏 schedule 打印 `invalid job`（不再 traceback）；`--timeout <= 0`、`--limit < 1` 直接拒绝；未装 `[hub]` 时提示 `pip install 'okdokit[hub]'` 而不是 ImportError 栈。
- **审计码稳定**：门控失败在日志里带 `code`（`timeout` / `parse_error` / `crashed`）和 `exit`，便于按类型统计。
- **截断有标记**：门控 `context` 超过 8 KiB 截断并加 `…(truncated)`；worker 输出被截断时 run record 记 `truncated=true`。
- **只读声明不静默失效**：`read_only` server 实际暴露写工具时记 `read_only_server_has_write_tools` 告警（gate 面仍按工具级策略拒绝）。
- **`okdo tick --quiet`**：没有到期任务时不打印，适合 cron 日志。
- **文档纠偏**：README 快速开始补上「先创建门控文件」；`docs/install.md` 明确门控继承父进程环境变量这条边界。

### 修复（全面审计 P3）

- **坏定义诊断一致**：`agent` / `mcp` / `job` 的 JSON 语法坏、缺 `name`、缺 `command` 都不再静默消失或崩 list，只跳过该条目并记一次 `<kind>_invalid` 告警（修好后再坏算新事件）；`job show/run` 对坏定义给明确错误。
- **`commit` 不再给幽灵门控建状态**：门控既没有状态文件也不存在时直接报 `no gate`，不写 `state/<ghost>.json`。
- **写标记原子消费**：`take_writes` 先 `os.replace` 再读，读与删之间新增的写调用不会丢。
- **http 上游依赖提示**：缺 `streamable_http` 时明确要求 `mcp>=1.10`（`pyproject` 下限同步提到 1.10），不是连接期 ImportError。
- **`okdo doctor` 真正体检**：目录可写、secrets 权限、hub SDK、`tick.log` 新鲜度、坏定义数量。
- **`okdo runs prune`**：每个任务保留最近 N 份 run record，支持 `--job` / `--dry-run`。
- **schedule 报错列形式**：非法表达式直接提示支持 `*/30 * * * *` 与 `every 30m` 两种写法。
- **`--home` 解析加固**：只认子命令之前的全局 `--home`，不再扫描任意 token（`--prompt "--home"` 不会劫持状态目录）。
- **重复工具名不再静默**：hub 遇到重复的 `server__tool` 记 `hub_duplicate_tool` 告警。
- **死代码清理**：移除未使用的 `core._FIELD_RE` 与 `jobs.update`。

### 修复（review 第 1 轮）

- **写保护落到工具级**：`read_only` 不再只是 server 标签。工具按 `annotations.readOnlyHint` 判定，没标注则按动词启发式；`gate` 工具面隐藏写工具并拒绝直调，`okdo call` 同样拒绝。
- **任务级 `allow_write` 落地**：`job add --allow-write`，`okdo call` 校验「任务声明 + `--allow-write`」双条件；run record 新增 `writes` 计数。
- **门控输出截断改为保留尾部**：日志再长也不会把最后一行判定切掉（此前会静默 fail-open 唤醒 Agent）。
- **codex 导出修好**：多个 env 合并成一行表，产物可被 `tomllib` 解析。
- 门控进程新增 `OKDO_JOB` / `OKDO_RUN_ID`，门控里的 `okdo call` 因此知道自己替哪个任务跑。
- `okdo call` 对不存在的工具名返回 `unknown_tool` 而不是把上游错误原样抛出。

### 修复（review 第 1 轮 🟡 批次）

- **上游并发连接**：`hub.load_upstreams` 用 `asyncio.gather`（上限 `OKDO_HUB_PARALLEL`，默认 8），失败清理加 `OKDO_HUB_CLOSE_TIMEOUT`（默认 2s）。两个卡死上游的握手从 7.0s 降到 3.5s，坏上游不再线性叠加。
- **`call` 截断保留结果**：超限时先丢 `structured`（通常是 content 的副本），再截文本块，最后才退化成错误对象；不再出现 `{"ok":true,"truncated":true,"error":...}` 且没有 `result` 的自相矛盾输出。
- **状态文件原子写**：`write_json` 改用 `tempfile.mkstemp`（唯一临时名 + 0600）再 `os.replace`，两个进程同时写同一份 state 不会互相截断。
- **定义文件权限 0600**：`mcp/*.json` 及 `generated/` 下的导出产物都收紧到 0600（可能含用户声明的 env/header）。

### 变更（review 决策批次）

- **移除 `sse` 传输**：`--transport` 只接受 `stdio|http`；HTTP+SSE 已于 2025-03-26 被规范弃用。
- **`tick` 并发执行**：同一轮到期任务并发跑（`OKDO_TICK_PARALLEL`，默认 4），单任务单飞锁不变。
- **门控断路器**：连续 `OKDO_MAX_ERRORS`（默认 3）次失败后暂停该门控并按 `OKDO_ERROR_BACKOFF`（默认 300s，指数增长）退避，写 `circuit_open` 告警行；`okdo status` 列出打开的断路器，`okdo check` 显示连续失败数。
- **凭据文件统一形状**：`{"env": …, "headers": …}` 两种 transport 通用，扁平写法仍按传输类型解释；嵌套值跳过并记日志；权限非 0600 记 `secrets_permissions` 告警。
- **日志轮转**：`log.jsonl` 满 `OKDO_LOG_MAX_BYTES`（默认 5 MiB）轮转，保留 `OKDO_LOG_BACKUPS`（默认 3）份。

### 修复（review 第 5 轮）

- `okdo commit --admit` 现在会合上断路器（清 `not_before`、连续失败计数、`last_error`），文档承诺的"修好脚本立即恢复"真的成立。
- 门控状态读—跑—写加锁（线程锁 + `flock`）：并发 tick 下多个任务共用同一门控不再丢计数，门控脚本也不会被并发执行。
- 日志写入与轮转放在同一把锁里，避免并发时把行写进已被 rename 的归档文件或写进已删除的 inode。
- `secrets` 的 `env`/`headers` 不是对象时跳过并记 `secrets_bad_shape`，不再 `AttributeError` 崩连接。
- 历史 `sse` 定义在读侧拒绝：`okdo call` / `okdo mcp export` 报错并提示迁移，不再静默按 http 处理。
- `tick` 捕获单个任务的 `SystemExit`：一个坏 job 不会掀翻整轮调度。
- `okdo call` 超时改为按「到点」判定，不再依赖 anyio 异常组的类型；取消清理把 `TimeoutError` 换成别的异常时也不会误报成 `transport`。

### 修复（review 第 6 轮）

- 断路器告警去重：同一轮故障事件只写一条 `circuit_open`（`opened` 只在失败次数刚好达到阈值时为真），修复后重试失败不再刷告警；计数归零后再次打开算新事件。
- `okdo status` 统计跨日志轮转：读当前 `log.jsonl` + `log.jsonl.1..N`（旧→新），skip% 和 err 计数不再因为轮转突然变小。
- 任务在 worker 启动前失败（门控缺失、agent 未注册）也会落 `status=error` 的 run record 并更新 `last_status`，`okdo job logs` 能看到这次失败。

### 修复（相对原型）

- 未提供的占位符保留原文 → 现在展开为空。
- 任务引用未注册 harness 时抛异常中断 tick → 现在记 `status=error` 并继续。
- `--args` 传字符串被逐字符拆分。
- `job update` 对已解析的 schedule 二次解析必崩。

### 变更

- `OKDO_HOME` 由模块级常量改为 `core.home()`，`--home` 不再依赖 import 顺序。
- 新增 `OKDO_GATE_DIRS`（路径分隔符分隔），可挂多个门控目录。
- `mcp export` 标记为弃用，保留一个版本用于迁移；推荐 `mcp serve`。
- 新增 `secrets/` 目录；hub 的凭据与"连接定义"分离（见 design D8）。

## 0.2.0 — 原型

单目录脚本：门控判定、三种宿主协议、harness 注册、MCP 导出、`tick` 调度与去重。保留在 `prototype/`，只读参考，v1.0 后删除。