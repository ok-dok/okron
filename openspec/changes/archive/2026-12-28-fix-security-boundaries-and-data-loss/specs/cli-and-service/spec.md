## MODIFIED Requirements

### Requirement: 系统服务自启与生命周期管理

系统 MUST 提供 `okron service` 子命令，支持 `enable`、`disable`、`start`、`stop`、`restart`、`status` 操作，按目标（`all`、`tick`、`webhook`）生成并管理 Linux `systemd` 单元（含 `okron-tick.timer` 与 `okron-webhook.service`，正确转义 `%`、`$`、`"`、`\`）及 macOS `launchd` 配置。macOS `com.okron.tick.plist` MUST 使用 `StartCalendarInterval`（`Second=0`）对齐整分触发；`start` 在单元文件已存在时 MUST NOT 覆盖自定义配置（如端口）；`disable`（未传 `--remove`）在 macOS 上 MUST 执行 `launchctl disable` 防止下次登录自启；`--dry-run` MUST NOT 创建目录或写盘；`--target auto` 在停止/状态/禁用/重启时若磁盘已存在 webhook 单元文件则 MUST 仍纳入管理。

#### Scenario: 启用并管理 systemd 服务

- **WHEN** 用户执行 `okron service enable --target all` 及 `okron service start / restart / stop / status`
- **THEN** 系统使用当前 `okron` 绝对路径与 `$OKRON_HOME` 生成规范的单元文件（特殊字符已转义），并调用对应服务管理器完成自启注册与生命周期控制

#### Scenario: macOS launchd 整分对齐且保留自定义端口

- **WHEN** 用户在 macOS 上执行 `okron service enable --backend launchd --target all`
- **THEN** `com.okron.tick.plist` 包含 `StartCalendarInterval` 且 `Second=0`

### Requirement: 门控试跑环境注入

`okron check <gate>` MUST 支持可重复的 `--env K=V` 参数，将额外环境变量仅注入本次试跑，并默认注入 `GATE_DRY_RUN=1`（允许用户 `--env` 显式覆盖）。内置门控模板（`basic`、`http-json`、`rss-atom`）在 `GATE_DRY_RUN=1` 时 MUST NOT 写状态摘要文件。

#### Scenario: 注入 FEED_URL 试跑且不污染模板状态

- **WHEN** 用户连续两次执行 `okron check feed-watch --env FEED_URL=file:///tmp/feed.xml`
- **THEN** 门控脚本读取到该变量与 `GATE_DRY_RUN=1`，两次试跑均输出 `run` 且不写入摘要文件；格式非 K=V 返回退出码 2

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
