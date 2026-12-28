## MODIFIED Requirements

### Requirement: 可控的事件调度

Webhook MUST 复用门控、单任务锁和运行记录，支持 FIFO、合并待处理事件和取消当前 ACP 轮次后替换。定时 tick MUST 跳过 Webhook 任务。SQLite 队列 MUST 启用 WAL 模式。正常停机中断在途轮次（`interrupted`）时 MUST 通过 `release()` 将事件退回 `queued` 并保留 `payload`（同时回退 `attempts`）；崩溃恢复 `recover()` MUST 将残留 `running` 标记为 `interrupted` 且保留 `payload` 供人工重放。`Dispatcher` MUST 仅对 ACP Agent 分配常驻 `AcpRunner`；`replace` 策略在积压超过单批上限时 MUST 标记旧积压为 `replaced` 并以当批最大 `seq` 作为水位线。HTTP 接收器 MUST 剥离 query string 后匹配路由并支持最多 128 个请求头。

#### Scenario: 停机中断保留在途事件

- **WHEN** `webhook serve` 收到 `SIGTERM` 打断正在执行的 ACP 事件
- **THEN** 该事件退回 `queued` 且 `payload` 完整保留，重启后自动完成执行

#### Scenario: 运行中收到新事件

- **WHEN** replace 任务正在执行，下一条事件到达
- **THEN** 取消旧轮次并等待结束后再发起新轮次，可用时复用同一会话

#### Scenario: 门控拒绝

- **WHEN** 门控对已领取批次返回 skip
- **THEN** 记录事件 ID 和跳过状态，未创建 Agent 会话

### Requirement: 终态事件裁剪与运维体检

系统 MUST 支持按任务裁剪已处于终态的 Webhook 事件记录，保留活跃（`queued`、`running`）、`dead` 死信以及仍保留 `payload` 的 `interrupted` 事件不受影响，并在运行过程中限制单任务普通终态历史无界增长。`okron doctor` MUST 报告 Webhook 密钥、服务运行态与队列积压概况。

#### Scenario: 裁剪终态记录并保留待处理事件与死信

- **WHEN** 队列中同时存在多条已完成记录、`queued` 记录与 `dead` 死信记录，管理员执行 `okron webhook prune --keep 0`
- **THEN** 仅删除普通终态记录
- **AND** `queued` 与 `dead` 记录完整保留

### Requirement: 失败死信与人工重放

Webhook 事件耗尽重试进入终态 `dead`（或任务定义瞬时缺失/损坏记为 `invalid` 死信）时 MUST 保留原始 payload、累计 `attempts` 与 `last_error`，并 MUST 触发 `webhook_failed` 告警；`okron webhook retry <id> [--job <name>]` MUST 支持重放带 `payload` 的 `dead` 与 `interrupted` 事件。

#### Scenario: 失败事件重放与告警

- **WHEN** 某事件执行失败耗尽重试进入 `dead` 状态
- **THEN** 系统发射 `webhook_failed` 告警并递增 `okron_webhook_failures_total`
- **AND** 用户执行 `okron webhook retry` 后该事件重新变为 `queued`，payload 保持可用
