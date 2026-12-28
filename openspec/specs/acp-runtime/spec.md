# acp-runtime Specification

## Purpose
为 okron 提供内嵌的 Agent Client Protocol 运行时：通过 stdio 上的 JSON-RPC 管理
Provider 会话、事件流、权限请求与取消，使定时任务和后续 webhook 能在同一套
调度语义下驱动支持 ACP 的 Agent。
## Requirements
### Requirement: ACP 客户端 MUST 使用 stdio 上的行分隔 JSON-RPC 2.0

客户端 MUST 通过子进程 stdin/stdout 发送和接收一行一条的 JSON-RPC 2.0 消息；stderr MUST 只作为诊断尾部保留，不得混入协议流。单条消息超过 1 MiB 时 MUST 判为协议错误并断开，不得无界缓冲。

#### Scenario: 正常握手

- **WHEN** 客户端启动一个 ACP Provider 并发送 `initialize`
- **THEN** 客户端收到包含 `protocolVersion` 的对象结果
- **AND** 后续 `session/new` 返回非空 `sessionId`

#### Scenario: 超长消息

- **WHEN** Provider 在 stdout 写入超过 1 MiB 的单行
- **THEN** 客户端停止读取并让在途请求失败
- **AND** 不把该行内容写入 run record

### Requirement: 会话 MUST 支持 prompt、取消与同会话再次 prompt

客户端 MUST 支持 `session/prompt`，并把 `session/update` 通知按 `sessionId` 路由到对应 turn；`session/cancel` MUST 作为 notification 发送。取消完成后，同一 `sessionId` MUST 允许再次 `session/prompt`，用于后续事件替换语义。

#### Scenario: 取消后继续

- **WHEN** 一个 turn 正在等待 Provider，客户端调用取消
- **THEN** 原 turn 以 `cancelled` 结束
- **AND** 同一 session 可以立即发起下一次 prompt

#### Scenario: 迟到事件

- **WHEN** 收到未知或已结束 session 的 `session/update`
- **THEN** 客户端丢弃该通知
- **AND** 不影响当前 turn

### Requirement: ACP 权限请求默认只允许读操作

客户端 MUST 处理 Provider 发来的 `session/request_permission`。默认策略 `read` MUST 只批准 `read`、`search`、`think`、`fetch` 类工具；`write` 策略 MUST 额外批准已知写工具；`auto` 策略 MUST 在 `read` 的基础上只额外批准 `permission_allow` 命中项（语义见下一条 Requirement）；`bypass` MUST 批准任何 allow 选项。无法判断工具类型且策略不是 `bypass` 时 MUST 拒绝。当 `kind` 缺失时，若请求携带命令字段或显式工具名为执行类/非只读工具名，MUST NOT 按 `title` 读动词放行。除 `bypass` 策略外，批准选项 MUST 严格限定为 `allow_once`，不得选中 `allow_always`。

#### Scenario: 默认策略拒绝写文件与伪装读标题

- **WHEN** Provider 请求 `edit` 工具权限，或省略 `kind` 但指定 `name=bash, title="View status"` 且策略为默认 `read`
- **THEN** 客户端返回拒绝结果
- **AND** 不执行该工具

#### Scenario: 非 bypass 策略不选 allow_always

- **WHEN** 策略为 `read`、`write` 或 `auto` 且 Provider 仅提供 `allow_always` 选项
- **THEN** 客户端不批准 `allow_always`

### Requirement: ACP Provider 进程 MUST 可回收

每次 ACP 执行 MUST 在完成、失败或超时后关闭 Provider 子进程；关闭顺序 MUST 是先关闭 stdin，再等待，再对进程组发 SIGTERM，最后 SIGKILL。超时 MUST 映射为 `status=timeout` 且退出码 `124`。

#### Scenario: prompt 超时

- **WHEN** Provider 在超时时间内没有返回 prompt 结果
- **THEN** 客户端发送取消并回收进程组
- **AND** 结果为 `timeout`，不留下孤儿进程

#### Scenario: Provider 启动失败

- **WHEN** 配置的命令不存在或无法执行
- **THEN** 执行返回 `status=error`
- **AND** stderr 包含可诊断的启动错误，但不包含凭据

### Requirement: ACP 执行 MUST 返回结构化结果

执行结果 MUST 至少包含 `status`、`exit`、`stdout`、`stderr`、`protocol`、`session_id`、`stop_reason`；`stdout` 由 Agent message chunk 与工具/权限摘要组成，MUST 只保留尾部并标注截断。

#### Scenario: end_turn

- **WHEN** Provider 以 `end_turn` 结束 prompt
- **THEN** 结果状态为 `ok`，退出码为 `0`
- **AND** `stop_reason` 为 `end_turn`

#### Scenario: 非正常 stopReason

- **WHEN** Provider 返回 `refusal`、`max_tokens` 或 `cancelled`
- **THEN** 结果状态为 `error` 且退出码为 `1`
- **AND** `stop_reason` 保留 Provider 的原值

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

### Requirement: 执行结果与权限忠实反映请求

客户端 MUST 只为执行类请求匹配命令规则，避免将单词中的子串当作读动词。启动参数 MUST 使用展开后的值。结束原因缺失时 MUST 记录空值并报错。超时 MUST 清理同一进程组内的派生进程。

#### Scenario: 空响应

- **WHEN** Provider 返回没有 stopReason 的对象
- **THEN** 记录失败，stop_reason 为 null

### Requirement: 按能力恢复会话并接入 Hub

Webhook 任务 MUST 按任务隔离 ACP 会话。配置启用 Hub 时，新建和加载会话 MUST 传递本机 stdio Hub 定义。常驻 `AcpRunner` 的会话指纹 MUST 基于未展开每轮变化字段（`run_id`、`gate_context`）的静态配置、工作目录及已启用 MCP 注册表摘要计算，避免单轮占位符导致误重启并确保 MCP 增删后重建会话。重启后仅在 Provider 声明支持时尝试恢复，失败时 MUST 明确记录回退，不得重放结果未知的请求；调用发生错误或连接中断时 MUST 清理陈旧检查点文件，取消/结束时 MUST 安全注销对应 `Turn` 防止迟到更新串流。

#### Scenario: 支持重新加载与 MCP 变更刷新指纹

- **WHEN** 已保存会话且 Provider 声明 loadSession 能力，或仅改变 `run_id` / `gate_context`
- **THEN** 后续事件继续复用/恢复该会话
- **WHEN** 启用 Hub 的 Agent 在 `okron mcp add/remove` 后再次执行
- **THEN** 指纹变化并重启会话以加载最新 MCP 定义

### Requirement: 显式工具名优先于标题匹配权限白名单

当 Provider 在 `session/request_permission` 的 `toolCall` 中显式提供工具名（如 `name` 字段）时，`tool:<glob>` 与裸工具名白名单条目 MUST 仅匹配该工具名，不得因 `title`（如目标文件名）同名而放行其他工具；仅当工具名缺失时才回退匹配 `title`。

#### Scenario: 文件名与白名单工具同名时拒绝其他写工具

- **WHEN** agent 配置 `permission_policy=auto`、`permission_allow=["tool:apply_patch"]`
- **AND** Provider 请求 `kind=edit`、`name=write`、`title=apply_patch`
- **THEN** 客户端拒绝该请求，不因标题与白名单同名而误批 `write` 工具

### Requirement: ACP 会话直接挂载当前单二进制 Hub

当 ACP agent 配置 `mcp_hub`（`gate` 或 `agent`）时，`session/new` 与 `session/load` 注入的 `mcpServers` MUST 直接调用当前 `okron` 可执行文件启动本机 stdio Hub，不依赖外部解释器。

#### Scenario: ACP 注入单二进制 Hub

- **WHEN** 配置 `--mcp-hub gate` 的 ACP 任务创建或恢复会话
- **THEN** `mcpServers` 中的 `command` 为当前 `okron` 可执行文件路径，参数包含 `--home <OKRON_HOME> mcp serve --profile gate`

### Requirement: 兼容矩阵与安全边界文档化

项目 MUST 明确列出已验证的 ACP/CLI Provider 兼容矩阵，并 MUST 在文档中声明当前权限白名单与审计为同 UID 策略边界而非系统级沙箱；不合作 Provider 或门控脚本可绕过该边界，需要额外沙箱/凭据 Broker 时应作为独立能力建设。

#### Scenario: 文档边界声明

- **WHEN** 用户阅读 `docs/acp.md` 或 README
- **THEN** 可看到 Provider 验证矩阵与同 UID 安全边界说明

### Requirement: ACP 流式进度与附件元数据

ACP 运行时 MUST 支持在 turn 执行期间通过增量回调接收每个 `session/update`，并保持 `AcpRunner::call` 默认行为不变。CLI `okron agent test <name> --exec --stream` MUST 将 `agent_message_chunk`、`agent_thought_chunk`、`tool_call`、`tool_call_update` 格式化为 `[message]` / `[thought]` / `[tool]` 进度行实时输出到 stderr，stdout MUST 仍只包含 preview 与最终 JSON 摘要。

运行时 MUST 识别 `image`、`audio`、`resource_link`、`resource` ContentBlock：文本输出中使用 `[image <mime>]`、`[audio <mime>]`、`[resource_link <name> <uri>]`、`[resource <uri>]` 占位符（`resource` 附带的文本内容 MUST 保留），并收集工具更新 `content` 中的附件。ACP 结果 MUST 包含 `attachments` 数组，去重上限 50，每项仅包含类型及安全元数据（`mime_type`、`uri`、`name`、`title`、`description`、`size_bytes`、`text_chars`、`blob_bytes`、短 `sha256`）；MUST NOT 包含或输出 image/audio 的 base64 `data` 与 `blob` 原始内容。非空 `attachments` MUST 复制到 job run record。

#### Scenario: 流式输出不含原始数据

- **WHEN** Provider 发送 image/audio/resource_link/resource 更新并执行 `agent test --exec --stream`
- **THEN** stderr 按事件顺序出现占位符进度行，stdout 摘要的 `attachments` 包含类型、mime、uri 等元数据
- **AND** stderr 与 stdout 均不出现原始 base64 数据
- **AND** 不带 `--stream` 时 stderr 不输出进度行

#### Scenario: run record 持久化附件元数据

- **WHEN** ACP 任务返回附件并以 `job run --force` 执行
- **THEN** run record 写入 `attachments` 数组且不包含原始数据

