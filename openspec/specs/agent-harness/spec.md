# agent-harness Specification

## Purpose
把"谁来执行这次任务"抽象成可插拔的 Agent 运行时注册表，使同一个任务既能交给 Claude Code，也能交给 Codex、Hermes 或任意本地命令，而不必改调度逻辑。
## Requirements
### Requirement: 通过名字注册可执行的 harness

系统 MUST 支持以 kebab-case 名字注册、查询、移除 Agent harness。名字必须匹配 `^[a-z0-9][a-z0-9_-]{0,63}$`，重复注册 MUST 覆盖同名定义而不是产生副本。

#### Scenario: 注册并列出

- **WHEN** 用户注册名为 `claude` 的 harness
- **THEN** `agent list` 能看到该条目及其命令摘要
- **AND** 任务可以通过 `--agent claude` 引用它

#### Scenario: 非法名字被拒绝

- **WHEN** 用户尝试注册名字 `Claude Code!`
- **THEN** 系统拒绝并给出名字规则

### Requirement: 命令模板支持占位符展开

harness 的命令与参数 MUST 支持占位符 `{{prompt}}`、`{{job}}`、`{{run_id}}`、`{{mcp_config}}`、`{{gate_context}}`，展开结果作为最终 argv；未提供的占位符 MUST 展开为空字符串而不是保留原文。

#### Scenario: 参数中注入提示词

- **WHEN** harness 参数为 `["exec","--full-auto","{{prompt}}"]`
- **THEN** 实际执行的 argv 中，第三项是展开后的完整提示词
- **AND** 提示词中的引号与换行不会被 shell 解释

### Requirement: 提示词可按 argv 或 stdin 投递

harness MUST 声明提示词投递方式：`argv`（默认，作为模板参数）或 `stdin`（写入子进程标准输入）。两种方式下提示词都不得经过 shell 解析。

#### Scenario: 长提示词走 stdin

- **WHEN** harness 声明 `prompt_mode=stdin` 且提示词包含换行
- **THEN** 子进程从 stdin 读到完整提示词
- **AND** 命令行参数中不出现提示词内容

### Requirement: 执行必须受超时与进程树回收约束

每次子进程执行（门控、Agent CLI、钩子、通知与采样命令）MUST 经统一 `ProcessGroupRunner` 约束：独立进程组（`setsid`）、异步 `stdin` 写入并立即关闭管道、有界尾部输出采集（持续排空以防 `SIGPIPE` 与 OOM），超时或中断时 MUST 无条件向整个进程组发送 `SIGTERM -> SIGKILL`（即使外层包装进程已先退出），并以有限超时等待输出管道避免逃逸孙进程阻塞。同时检测进程组消亡状态并暴露 `cleanup_unconfirmed`。`StdioMcpClient::shutdown` 与 `hub::serve` 退出时同样 MUST 无条件回收子进程组。

#### Scenario: 子进程派生孙进程或阻塞读 stdin

- **WHEN** 子进程不读取大体积 stdin 或外层包装进程退出后仍有孙进程存活
- **THEN** 父进程按时触发超时或完成回收，不发生管道死锁或孤儿进程残留
- **AND** run record 的 `status` 为 `timeout`（超时场景）

### Requirement: 缺失或损坏的 harness 必须显式失败

任务引用的 harness 不存在时，执行 MUST 立即失败并把原因写入 run record，不得静默跳过或回退到其他 harness。

#### Scenario: 引用未注册的 harness

- **WHEN** 任务声明 `agent=ghost` 而 `ghost` 未注册
- **THEN** 该次运行 `status=error`，错误说明 harness 不存在
- **AND** 不产生任何子进程

### Requirement: harness MUST 声明执行协议

每个 harness MUST 声明 `protocol`，取值为 `cli` 或 `acp`；缺省 MUST 视为 `cli`，使存量定义无需迁移。`acp` harness MUST 提供 Provider 启动命令 `command` 与可选的 `args`，MUST NOT 要求命令模板包含 `{{prompt}}`。

#### Scenario: 注册 ACP harness

- **WHEN** 用户执行 `okron agent add hermes-acp --preset hermes-acp`
- **THEN** 注册表保存 `protocol=acp`、命令 `hermes acp`
- **AND** `okron agent list` 显示协议为 `acp`

#### Scenario: 存量 CLI harness

- **WHEN** 读取一个没有 `protocol` 字段的旧 agent 定义
- **THEN** 系统按 `cli` 执行
- **AND** 原有 `prompt_mode` 与占位符规则不变

### Requirement: ACP harness 的提示词 MUST 通过 session/prompt 投递

对 `protocol=acp` 的 harness，提示词 MUST 只通过 `session/prompt` 的 text content 发送；MUST NOT 把提示词写入启动 argv 或环境变量模板。`{{prompt}}` 出现在 ACP `args` 中时 MUST 在注册时拒绝。

#### Scenario: ACP 参数拒绝 prompt 占位符

- **WHEN** 用户注册 ACP harness 且 `--args` 含 `{{prompt}}`
- **THEN** 注册被拒绝并提示 ACP 使用 session/prompt

### Requirement: ACP harness MUST 声明权限策略

ACP harness MUST 支持 `permission_policy`，取值为 `read`（缺省）、`write`、
`auto`、`bypass`；可按 Provider 配置 `permission_mode` 并透传
`session/set_mode`。`auto` 和 `write` MUST 支持 `permission_allow` 白名单；
`read` / `bypass` 与非空白名单组合 MUST 在注册或加载时拒绝。权限策略是客户端
策略边界，不是沙箱；文档 MUST 明确这一点。

#### Scenario: 缺省安全策略

- **WHEN** 用户注册 ACP harness 未指定 `permission_policy`
- **THEN** 保存为 `read`
- **AND** 写工具权限请求默认被拒绝

#### Scenario: auto 加白名单

- **WHEN** 用户注册 ACP harness 时指定 `permission_policy=auto`、`--allow-tool apply_patch` 和 `--allow-command 'git *'`
- **THEN** 定义保存 `permission_allow=["tool:apply_patch", "command:git *"]`
- **AND** 执行时只自动批准读类与这两条白名单命中的操作

#### Scenario: 白名单不适用于 read

- **WHEN** 用户注册 `permission_policy=read` 的 ACP harness，并同时传入
  `--allow-tool apply_patch`
- **THEN** 注册被拒绝，提示白名单需要 `auto` 或 `write`

### Requirement: 内置 OpenCode ACP 预设

系统 MUST 提供 `opencode-acp` 内置预设，默认协议为 `acp`、启动命令为 `opencode acp`、缺省权限策略为 `read`，并支持与 `--mcp-hub`、`--permission-policy` 及白名单参数组合注册。

#### Scenario: 注册 OpenCode ACP harness

- **WHEN** 用户执行 `okron agent add opencode-acp --preset opencode-acp`
- **THEN** 注册表保存 `protocol=acp`、命令 `opencode`、参数 `["acp"]` 与 `permission_policy=read`

### Requirement: 门控模板库

项目 MUST 提供 5 个内置门控模板（`basic`、`git-changes`、`github-pr-files`、`http-json`、`rss-atom`），所有模板 MUST 遵循严格 `GATE/1` 协议并在无变化时输出 `skip`。

#### Scenario: 模板符合门控协议

- **WHEN** 使用 `okron gate init git-changes` 或 `okron gate init github-pr-files` 生成模板并执行 `okron check <name>`
- **THEN** 模板可运行并输出合法 `run` 或 `skip` 裁决

### Requirement: 移除旧式 mcp_target 静态导出

系统 MUST NOT 再提供 `--mcp-target` 选项、Agent 定义 `mcp_target` 字段、`generated/` 静态 MCP 导出或 `OKRON_MCP_CONFIG` 注入；CLI Agent 接入 MCP MUST 通过 MCP Hub 或 Agent 自身配置完成。

#### Scenario: 旧参数被拒绝

- **WHEN** 用户执行 `okron agent add x --command true --mcp-target claude`
- **THEN** 命令因未知参数失败，不写入任何 `generated/` 文件

### Requirement: RSS/Atom 门控模板

`okron gate init rss-atom [--name <gate>]` MUST 生成读取 `FEED_URL`（HTTP/HTTPS/本地文件）的门控脚本，在 RSS/Atom 条目集合变化时输出 run，否则 skip。

#### Scenario: 本地 RSS 变化检测

- **WHEN** 使用 `FEED_URL=file://...` 连续执行两次 `okron check feed-watch`
- **THEN** 首次输出 run，二次内容未变输出 skip

### Requirement: 可门控的实机 CLI Provider 端到端验证

测试套件 MUST 提供 `tests/real_cli_providers.rs` 覆盖 `claude` 与 `codex` 两个内置 CLI 预设的实机端到端链路。测试 MUST 仅在环境变量 `OKRON_REAL_CLI_TESTS=1` 时执行，缺省跳过；本机缺少对应可执行文件时 MUST 跳过并说明原因。测试 MUST 通过 `okron agent add --preset claude|codex` 注册（可使用真实二进制绝对路径）并通过 `okron agent test --exec --prompt <唯一提示词>` 执行真实 CLI 进程；不得读取或修改宿主用户登录态，不得访问外部模型 API 或产生付费调用，模型请求 MUST 指向本地 mock HTTP 服务。Claude 测试 MUST 使用 `--bare`、隔离 `HOME`/`CLAUDE_CONFIG_DIR` 与 `ANTHROPIC_BASE_URL` 指向本地 mock Anthropic Messages SSE 服务；Codex 测试 MUST 使用隔离 `CODEX_HOME` 配置 mock provider（`wire_api="responses"`、本地 `base_url`、dummy `env_key`）并指向本地 mock Responses SSE 服务。测试 MUST 断言：`okron agent test --exec` 的最终 summary `status=ok`、`exit=0`、采集到的 stdout 包含 mock 回复文本，且 mock 服务收到的请求路径正确并包含唯一提示词。`docs/providers.md` 的矩阵 MUST 如实记录 Claude/Codex 的验证方式与版本，以及缺少 `qodercli` 的环境阻塞。

#### Scenario: 默认测试套件不触发实机 CLI

- **WHEN** 未设置 `OKRON_REAL_CLI_TESTS=1` 运行测试
- **THEN** 实机 CLI 测试跳过，不启动 Claude/Codex 进程

#### Scenario: 显式开启后 Claude 与 Codex 端到端通过

- **WHEN** 设置 `OKRON_REAL_CLI_TESTS=1` 且本机存在 `claude` / `codex` 时运行 `real_cli_providers`
- **THEN** 测试以隔离配置和本地 mock API 真实执行两个 CLI
- **AND** summary 为 `status=ok`、`exit=0`、stdout 含 mock 回复，本地 mock 收到含提示词的请求
- **AND** 不读取宿主凭据且不产生外部网络或付费调用

