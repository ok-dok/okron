## MODIFIED Requirements

### Requirement: ACP 权限请求默认只允许读操作

客户端 MUST 处理 Provider 发来的 `session/request_permission`。默认策略 `read` MUST 只批准 `read`、`search`、`think`、`fetch` 类工具；`write` 策略 MUST 额外批准已知写工具；`auto` 策略 MUST 在 `read` 的基础上只额外批准 `permission_allow` 命中项（语义见下一条 Requirement）；`bypass` MUST 批准任何 allow 选项。无法判断工具类型且策略不是 `bypass` 时 MUST 拒绝。当 `kind` 缺失时，若请求携带命令字段或显式工具名为执行类/非只读工具名，MUST NOT 按 `title` 读动词放行。除 `bypass` 策略外，批准选项 MUST 严格限定为 `allow_once`，不得选中 `allow_always`。

#### Scenario: 默认策略拒绝写文件与伪装读标题

- **WHEN** Provider 请求 `edit` 工具权限，或省略 `kind` 但指定 `name=bash, title="View status"` 且策略为默认 `read`
- **THEN** 客户端返回拒绝结果
- **AND** 不执行该工具

#### Scenario: 非 bypass 策略不选 allow_always

- **WHEN** 策略为 `read`、`write` 或 `auto` 且 Provider 仅提供 `allow_always` 选项
- **THEN** 客户端不批准 `allow_always`

### Requirement: ACP 权限策略 MUST 支持自动审批与工具/命令白名单

客户端 MUST 支持 `permission_policy=auto`。`auto` MUST 自动批准读类（`read` / `search` / `think` / `fetch`），并且只批准 `permission_allow` 白名单命中的其他工具/命令；白名单为空时 MUST 等同 `read`。`permission_allow` MUST 支持 `kind:<glob>`、`tool:<glob>`、`command:<glob>` 与裸条目，命令 MUST 仅从 `toolCall.rawInput` 或顶层命令字段提取（合并 `command` 与 `args`/`arguments`，非空未知 `rawInput` 不得回退解析 `title`），且 `command:<glob>` MUST 拒绝回退 `title` 并拦截未引号包裹的 shell 链接/重定向/扩展元字符、双引号内命令替换、换行/NUL 与未闭合引号。`write` 配置白名单时 MUST 只批准命中的写类；`read` / `bypass` 与非空白名单组合 MUST 在注册或加载时被拒绝。策略 MUST 只作用于 Provider 主动发起的 `session/request_permission`；Provider 自行批准而不发请求时客户端无法拦截，此时 MUST NOT 把“未收到请求”记为已批准。权限摘要 MUST 能审计命中的规则。

#### Scenario: auto 自动批准白名单安全命令

- **WHEN** agent 配置 `permission_policy=auto` 和 `permission_allow=["command:git *"]`
- **AND** Provider 请求 `kind=execute`、命令为 `git status` 的权限
- **THEN** 客户端返回 allow_once，并在摘要中记录 `auto:command:git *`

#### Scenario: command 白名单拦截 shell 串联与未知 rawInput

- **WHEN** agent 配置 `permission_allow=["command:git *"]`
- **AND** Provider 请求 `git status && id`、`git status $(id)` 或 `rawInput={"code":"rm -rf /"}, title="run: git status"`
- **THEN** 客户端拒绝该请求

#### Scenario: auto 拒绝未列入白名单的工具

- **WHEN** `permission_policy=auto`，白名单只有 `tool:apply_patch`
- **AND** Provider 请求 `kind=edit`、标题为 `edit notes`
- **THEN** 客户端返回拒绝，不自动放行写操作

#### Scenario: write 用白名单收窄

- **WHEN** `permission_policy=write` 且白名单为 `command:git *`
- **AND** Provider 请求 `kind=edit`、命令为 `git status`
- **THEN** 客户端拒绝该写请求

#### Scenario: read/bypass 不接受白名单

- **WHEN** agent 配置 `permission_policy=read` 或 `bypass`，并同时提供非空 `permission_allow`
- **THEN** 注册或加载失败，并说明白名单仅适用于 `auto` / `write`

### Requirement: 按能力恢复会话并接入 Hub

Webhook 任务 MUST 按任务隔离 ACP 会话。配置启用 Hub 时，新建和加载会话 MUST 传递本机 stdio Hub 定义。常驻 `AcpRunner` 的会话指纹 MUST 基于未展开每轮变化字段（`run_id`、`gate_context`）的静态配置、工作目录及已启用 MCP 注册表摘要计算，避免单轮占位符导致误重启并确保 MCP 增删后重建会话。重启后仅在 Provider 声明支持时尝试恢复，失败时 MUST 明确记录回退，不得重放结果未知的请求；调用发生错误或连接中断时 MUST 清理陈旧检查点文件，取消/结束时 MUST 安全注销对应 `Turn` 防止迟到更新串流。

#### Scenario: 支持重新加载与 MCP 变更刷新指纹

- **WHEN** 已保存会话且 Provider 声明 loadSession 能力，或仅改变 `run_id` / `gate_context`
- **THEN** 后续事件继续复用/恢复该会话
- **WHEN** 启用 Hub 的 Agent 在 `okron mcp add/remove` 后再次执行
- **THEN** 指纹变化并重启会话以加载最新 MCP 定义
