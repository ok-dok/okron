# job-scheduling Delta

## ADDED Requirements

### Requirement: run record MUST 记录执行协议与 ACP 会话元数据

每次执行 MUST 在 run record 中记录 `protocol`（`cli` 或 `acp`）。ACP 执行还 MUST 记录 `session_id` 与 `stop_reason`（Provider 返回时）；字段缺失时 MUST 写 `null`，不得伪造。

#### Scenario: ACP 任务成功

- **WHEN** 一个绑定 ACP agent 的任务通过门控并执行成功
- **THEN** run record 的 `protocol` 为 `acp`
- **AND** 包含本次 `session_id` 与 `stop_reason=end_turn`

#### Scenario: CLI 任务保持兼容

- **WHEN** 旧任务绑定 CLI agent 执行
- **THEN** run record 的 `protocol` 为 `cli`
- **AND** `session_id` 与 `stop_reason` 为 `null`

### Requirement: 定时任务的 ACP 执行 MUST 是 ephemeral 的

`tick` 触发的 ACP 执行 MUST 在每次 run 中启动并关闭 Provider，不得依赖常驻调度器；后续 webhook `serve` 的 resident 会话不属于本条约束。

#### Scenario: tick 退出后无 Provider

- **WHEN** 一次 ACP run 完成或超时
- **THEN** `tick` 退出时该 Provider 子进程已被回收
- **AND** 下一次 run 重新完成 `initialize` 与 `session/new`