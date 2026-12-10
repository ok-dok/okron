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

客户端 MUST 处理 Provider 发来的 `session/request_permission`。默认策略 `read` MUST 只批准 `read`、`search`、`think`、`fetch` 类工具；`write` 策略 MUST 额外批准已知写工具；`bypass` MUST 批准任何 allow 选项。无法判断工具类型且策略不是 `bypass` 时 MUST 拒绝。

#### Scenario: 默认策略拒绝写文件

- **WHEN** Provider 请求 `edit` 工具权限且客户端策略为默认 `read`
- **THEN** 客户端返回拒绝结果
- **AND** 不执行 `edit`

#### Scenario: 显式写策略

- **WHEN** agent 配置 `permission_policy=write` 且 Provider 请求 `edit`
- **THEN** 客户端选择 `allow_once`（没有时选择第一个 allow 选项）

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

