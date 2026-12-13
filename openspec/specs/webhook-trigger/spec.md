# webhook-trigger Specification

## Purpose
TBD - created by archiving change add-webhook-trigger. Update Purpose after archive.
## Requirements
### Requirement: 验签并持久接收事件

系统 MUST 仅对已启用的 Webhook 任务接收签名和时间窗有效、大小受限的 JSON 对象。系统 MUST 在确认前持久入队，并按任务和事件 ID 去重。

#### Scenario: 同一事件重试

- **WHEN** 发送方两次提交同一任务和事件 ID 的有效请求
- **THEN** 首次返回 202，重复返回 200，队列内只有一条记录

#### Scenario: 无效请求

- **WHEN** 签名错误、时间超窗或请求过大
- **THEN** 拒绝请求且不入队

### Requirement: 可控的事件调度

Webhook MUST 复用门控、单任务锁和运行记录，支持 FIFO、合并待处理事件和取消当前 ACP 轮次后替换。定时 tick MUST 跳过 Webhook 任务。服务恢复时 MUST 保留待执行事件，标记中断中的事件并避免静默重发。

#### Scenario: 运行中收到新事件

- **WHEN** replace 任务正在执行，下一条事件到达
- **THEN** 取消旧轮次并等待结束后再发起新轮次，可用时复用同一会话

#### Scenario: 门控拒绝

- **WHEN** 门控对已领取批次返回 skip
- **THEN** 记录事件 ID 和跳过状态，未创建 Agent 会话

