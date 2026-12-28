# cli-and-service Specification

## Purpose
TBD - created by archiving change rewrite-rust-cli-and-service. Update Purpose after archive.
## Requirements
### Requirement: 清晰的命令帮助与安装期命令补全

`okron -h` 与 `--help` MUST 清晰说明工具的核心用途（先运行零 token 门控判定，有活再唤起 Agent）、各子命令职责与典型示例。系统 MUST 提供 `okron completions` 生成并安装 `bash`、`zsh`、`fish` 补全脚本。

#### Scenario: 查看顶层帮助说明

- **WHEN** 用户执行 `okron -h` 或 `okron --help`
- **THEN** 输出包含清晰的用途简介、完整子命令说明及快速使用示例

#### Scenario: 生成并安装 Shell 补全

- **WHEN** 用户执行 `okron completions zsh` 或 `okron completions --install --shell zsh`
- **THEN** 生成合法的补全脚本并写入指定或默认的用户补全目录

### Requirement: 系统服务自启与生命周期管理

系统 MUST 提供 `okron service` 子命令，支持 `enable`、`disable`、`start`、`stop`、`restart`、`status` 操作，按目标（`all`、`tick`、`webhook`）生成并管理 Linux `systemd` 单元（含 `okron-tick.timer` 与 `okron-webhook.service`，正确转义 `%`、`$`、`"`、`\`）及 macOS `launchd` 配置。macOS `com.okron.tick.plist` MUST 使用 `StartCalendarInterval`（`Second=0`）对齐整分触发；`start` 在单元文件已存在时 MUST NOT 覆盖自定义配置（如端口）；`disable`（未传 `--remove`）在 macOS 上 MUST 执行 `launchctl disable` 防止下次登录自启；`--dry-run` MUST NOT 创建目录或写盘；`--target auto` 在停止/状态/禁用/重启时若磁盘已存在 webhook 单元文件则 MUST 仍纳入管理。

#### Scenario: 启用并管理 systemd 服务

- **WHEN** 用户执行 `okron service enable --target all` 及 `okron service start / restart / stop / status`
- **THEN** 系统使用当前 `okron` 绝对路径与 `$OKRON_HOME` 生成规范的单元文件（特殊字符已转义），并调用对应服务管理器完成自启注册与生命周期控制

#### Scenario: macOS launchd 整分对齐且保留自定义端口

- **WHEN** 用户在 macOS 上执行 `okron service enable --backend launchd --target all`
- **THEN** `com.okron.tick.plist` 包含 `StartCalendarInterval` 且 `Second=0`

### Requirement: 配置与运维命令

CLI MUST 提供 `okron config show|set|unset`（维护 `$OKRON_HOME/config.json` 的 `alert_command`、`runs_keep`）与 `okron metrics`（Prometheus 文本输出）；`doctor` MUST 报告告警配置、探测本机 Provider 二进制与服务单元状态。

#### Scenario: 设置并读取配置

- **WHEN** 用户执行 `okron config set runs_keep 100` 与 `okron config show`
- **THEN** 配置写入 0600 的 `$OKRON_HOME/config.json` 并在 show 中显示

### Requirement: 门控模板初始化

CLI MUST 提供 `okron gate init <template> [--name <gate>]`，将内置门控模板写入 `$OKRON_HOME/gates`；缺少模板或名称冲突时 MUST 给出明确错误或拒绝覆盖。

#### Scenario: 初始化模板

- **WHEN** 用户执行 `okron gate init http-json --name site-check`
- **THEN** 在 `$OKRON_HOME/gates/site-check.py` 生成可执行门控模板

### Requirement: Doctor 版本与服务单元信息

`okron doctor` MUST 显示本机已安装 Provider 的版本（无法获取时回退 ok）并报告 systemd/launchd 在用户级与系统级目录中的服务单元安装状态。

#### Scenario: 显示 Provider 版本

- **WHEN** 本机存在 `hermes` / `opencode` 等可执行文件且执行 `okron doctor`
- **THEN** `agents  : providers` 行包含对应版本字符串或 `ok`，不存在的标记 `missing`

### Requirement: MCP OAuth 命令

CLI MUST 提供 `okron mcp oauth <name> [--client-secret ...] [--refresh-token ...] [--no-browser]`；MCP server 定义 MUST 支持 `--oauth-token-url`、`--oauth-authorization-url`、`--oauth-issuer`、`--oauth-client-id`、`--oauth-scopes`、`--oauth-redirect-uri`。

#### Scenario: 获取 OAuth 令牌

- **WHEN** 用户为配置了 oauth 的 HTTP 上游执行 `okron mcp oauth remote --client-secret ...`
- **THEN** CLI 调用 token endpoint 并写入 0600 的 `secrets/<name>.oauth.json`

### Requirement: Doctor OAuth 状态与 MCP 探测

`okron doctor` MUST 输出 `oauth   :` 行汇总令牌缓存（valid / expired refreshable / expired login required / invalid），Webhook 统计包含 dead 与 queued>100 的 backlog 提示；`okron doctor --probe` MUST 以 3s 超时探测每个已启用 MCP 上游并输出 `mcp-probe:` 行。

#### Scenario: 探测上游

- **WHEN** 用户执行 `okron doctor --probe` 且存在可连接的 MCP 上游
- **THEN** 输出该上游的工具/资源/prompt 数量；连接失败则输出明确告警行

### Requirement: 审计日志导出

CLI MUST 提供 `okron audit export [--since <time>] [--until <time>] [--kind K] [--job J] [--gate G] [--code C] [--limit N] [--pretty]`；MUST 读取 `log.jsonl` 与轮转备份并按时间先后输出过滤后的 JSON 记录。

#### Scenario: 按时间与告警码导出

- **WHEN** 用户执行 `okron audit export --since 1h --kind alert`
- **THEN** 输出最近 1 小时内所有 `kind=alert` 日志行，按时间先后顺序且包含轮转备份中的匹配行

### Requirement: 门控试跑环境注入

`okron check <gate>` MUST 支持可重复的 `--env K=V` 参数，将额外环境变量仅注入本次试跑，并默认注入 `GATE_DRY_RUN=1`（允许用户 `--env` 显式覆盖）。内置门控模板（`basic`、`http-json`、`rss-atom`）在 `GATE_DRY_RUN=1` 时 MUST NOT 写状态摘要文件。

#### Scenario: 注入 FEED_URL 试跑且不污染模板状态

- **WHEN** 用户连续两次执行 `okron check feed-watch --env FEED_URL=file:///tmp/feed.xml`
- **THEN** 门控脚本读取到该变量与 `GATE_DRY_RUN=1`，两次试跑均输出 `run` 且不写入摘要文件；格式非 K=V 返回退出码 2

### Requirement: 审计日志聚合摘要

CLI MUST 提供 `okron audit summary [--since <time>] [--until <time>]`，读取轮转日志并按时间范围输出 JSON 聚合：`total`、`by_kind`、`alerts_by_code`、`gates`、`jobs`、`calls`、`hub_actions`。

#### Scenario: 按范围汇总

- **WHEN** 用户在存在轮转日志的目录执行 `okron audit summary --since 1h`
- **THEN** 输出仅包含最近 1 小时记录的聚合计数且按时间顺序给出 `since/until` 首尾时间戳

### Requirement: 本地凭据 Broker 命令与配置

CLI MUST 提供 `okron broker serve [--socket <path>]` 启动本地凭据 Broker，提供 `okron broker status [--socket <path>]` 探测连通性与版本。配置 MUST 支持 `okron config set|unset broker_socket`（值非空且不超过 4096 字节）及环境变量 `OKRON_BROKER_SOCKET`，默认 socket 路径为 `$OKRON_HOME/run/broker.sock`。同一 `$OKRON_HOME` MUST 只允许一个 Broker 实例；socket 权限 MUST 为 `0600`；路径已存在但不是 socket 时 MUST 拒绝启动且不得删除该文件。

Broker MUST 支持 `http_mcp` 与 `stdio_mcp` 两类上游代理操作：启用 `broker_socket` 时，客户端 `McpSession` MUST 将 `stdio` 与 `http` 上游均路由至 Broker；Broker 的 `stdio_mcp` 池 MUST 按 `(spec, merged_secrets.env)` 指纹复用与热轮转常驻子进程、施加整请求超时 deadline（覆盖槽位锁等待与 RPC 调用）、在断线重连后重新刷新并校验工具只读性、在收到 `SIGTERM`/`SIGINT` 退出时排空并回收全部常驻子进程组，且 MUST 直接启动上游而不得递归回调自身。

#### Scenario: 启动并探测 Broker

- **WHEN** 用户执行 `okron broker serve` 后执行 `okron broker status`
- **THEN** `status` 输出 `ok: true` 与 Broker 版本
- **AND** socket 文件权限为 `0600`

#### Scenario: 拒绝重复实例与非 socket 路径

- **WHEN** 同一 home 已运行 Broker 时再次启动，或 `--socket` 指向普通文件
- **THEN** 启动失败并返回明确错误
- **AND** 已运行实例不受影响，普通文件保持原样

#### Scenario: Broker 纳管 stdio MCP 热轮转与停机回收

- **WHEN** 启用 `broker_socket` 后通过 `okron call` 调用携带 secrets 的 `stdio` 上游，随后修改 secrets 文件并最终向 Broker 发送 `SIGTERM`
- **THEN** 首次调用成功且客户端未读取原始 secrets；更新 secrets 后自动轮转子进程使用新值
- **AND** Broker 退出后其纳管的全部上游子进程组已被回收

### Requirement: 门控沙箱配置与状态命令

CLI MUST 支持 `okron config set gate_sandbox off|auto|sandbox-exec|bwrap`（别名 `disabled`/`none`、`bubblewrap` 可规范化为 `off`/`bwrap`，其它值 MUST 拒绝），`config unset gate_sandbox` 可移除配置。CLI MUST 提供 `okron sandbox status` 输出 JSON，包含 `ok`、`setting`、解析出的 `backend`、`available` 与 `active` 以及 `hook` 子对象；顶层 `ok` MUST 为 gate 与 hook 两作用域的逻辑与，任一作用域配置非法时顶层 `ok` 为 `false` 且退出非零。环境变量 `OKRON_GATE_SANDBOX` 非空时 MUST 覆盖配置文件值。

#### Scenario: 查看默认与启用后的状态

- **WHEN** 初始执行 `okron sandbox status`
- **THEN** 输出 `setting: off` 与 `active: false`
- **WHEN** 执行 `okron config set gate_sandbox auto` 且后端可用
- **THEN** `sandbox status` 输出对应后端且 `available: true`、`active: true`

#### Scenario: 拒绝非法配置值

- **WHEN** 用户执行 `okron config set gate_sandbox bogus` 或以 `OKRON_HOOK_SANDBOX=bogus` 执行 `okron sandbox status`
- **THEN** 命令失败并退出非零

### Requirement: ACP 流式测试参数

`okron agent test <name>` MUST 支持 `--stream` 布尔参数：与 `--exec` 且 Agent `protocol=acp` 同时使用时，把 ACP `session/update` 精简进度行实时写入 stderr；未传 `--stream` 或非 ACP Agent 时 MUST 保持原有输出。`--exec` 的 JSON 摘要 MUST 包含 `attachments` 字段（非 ACP/无附件时为 null）。

#### Scenario: 开启流式参数

- **WHEN** 用户对 ACP Agent 执行 `okron agent test <name> --exec --stream --prompt attachments`
- **THEN** stderr 按顺序包含 message/tool 进度行
- **AND** stdout 仍可解析为 preview 与最终 summary JSON，summary 包含 `attachments` 数组

### Requirement: 钩子命令可选系统沙箱

配置 MUST 支持 `hook_sandbox`（`off` 默认 / `auto` / `sandbox-exec` / `bwrap`，别名与 `gate_sandbox` 一致，非法值拒绝；环境变量 `OKRON_HOOK_SANDBOX` 非空时覆盖），`okron config unset hook_sandbox` 可移除。`hook_sandbox` 非 `off` 时，`alert_command`、`notify_command` 与 `sampling_command` MUST 在对应系统沙箱（macOS `sandbox-exec` / Linux `bwrap`）内执行，文件边界 MUST 与门控沙箱一致：禁止读写 `$OKRON_HOME/secrets` 与 `$OKRON_HOME/internal`，禁止改写 `jobs/`、`gates/`、`mcp/`、`config.json`、`locks/`、`run/` 等目录，仅允许写 `$OKRON_HOME/state`、`log.jsonl`（及轮转副本）、临时目录与已存在的单个 `broker.sock`；网络与子进程 MUST 保持可用。配置值非法或所需后端不可用时，钩子命令 MUST NOT 执行（fail-closed），MUST 写入 `kind=sandbox, action=hook_failed` 审计（含 hook 类型与截断错误）；notify 仍按既有 3 次重试后触发 `notify_failed`。`okron sandbox status` MUST 保留现有顶层 gate 字段并在 `hook` 对象中输出 hook 作用域的 `ok`/`setting`/`backend`/`available`/`active`（含可选 `error`）。

#### Scenario: 三类钩子均受沙箱约束

- **WHEN** 启用 `hook_sandbox=auto` 且后端可用时分别执行 `notify_command`、`alert_command`、`sampling_command`
- **THEN** 三者读取 `secrets/remote.json` 与 `internal/` 均失败、写入 `jobs/evil.json` 均失败
- **AND** 写入 `$OKRON_HOME/state/` 成功，sampling 仍能返回采样结果

#### Scenario: 后端不可用时 fail-closed

- **WHEN** `hook_sandbox` 指定不可用后端（如空 PATH 下的 `bwrap`）执行带 `notify_command` 的任务
- **THEN** notify 命令不执行且不生成其副作用文件
- **AND** 日志包含 `kind=sandbox, action=hook_failed, hook=notify`，任务最终触发 `notify_failed`

#### Scenario: 独立配置 gate 与 hook

- **WHEN** 仅配置 `hook_sandbox=auto` 而 `gate_sandbox=off`
- **THEN** `sandbox status` 顶层 `setting` 为 `off`，`hook.setting` 为 `auto` 且解析到可用后端

### Requirement: 单一命名空间契约

系统 MUST 仅使用 `OKRON_*` 环境变量、`~/.okron` 默认状态目录与 `okron` 命令入口。系统 MUST NOT 再读取 `OKCRON_*` / `OKDO_*` 环境变量、回退 `~/.okcron` / `~/.okdokit` 目录、向子进程多倍注入历史别名，或在 `scripts/install.sh` 中创建 `okcron` 软链（安装脚本可移除指向 `okron` 的陈旧软链，且严禁触碰 `okdo`）。

#### Scenario: 忽略历史环境变量与目录

- **WHEN** 用户仅设置 `OKCRON_HOME` / `OKDO_HOME` 或仅存在 `~/.okcron` / `~/.okdokit` 而未设置 `OKRON_HOME`
- **THEN** `okron doctor` 忽略历史别名并指向 `$HOME/.okron`
- **AND** 门控与 Agent 子进程仅接收 `OKRON_JOB` 与 `OKRON_RUN_ID`

