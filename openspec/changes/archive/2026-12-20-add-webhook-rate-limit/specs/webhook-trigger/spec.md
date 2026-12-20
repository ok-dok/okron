## ADDED Requirements

### Requirement: Webhook 任务级速率限制

Webhook 服务 MUST 为配置了正整数 `webhook_rate_per_min` 的任务维护独立的内存令牌桶：容量等于 `webhook_rate_per_min`，补充速率为每分钟 `webhook_rate_per_min` 个令牌。仅当请求通过任务路径校验、签名/token 验签且任务处于启用状态后，服务 MUST 尝试扣减 1 个令牌；验签失败、任务未启用或路径/方法非法的请求 MUST NOT 消耗配额。令牌不足时服务 MUST 返回 `429`、`Content-Type: application/json`、`Retry-After: 1` 与 `{"status":"rate_limited"}`，MUST NOT 入队或调用 changed-files API，并 MUST 写入 `kind=webhook, action=rate_limited, job` 审计日志。`webhook_rate_per_min` 缺省或为 0 时 MUST 不限流。

#### Scenario: 超出限额返回 429 且不入队

- **WHEN** 任务配置 `webhook_rate_per_min=2`，在配额未补充的窗口内发送 3 个验签通过的合法请求
- **THEN** 前两个请求返回 `202 queued` 入队
- **AND** 第三个请求返回 `429 rate_limited` 且不产生事件记录
- **AND** 审计日志记录 `rate_limited`

#### Scenario: 未通过验签不消耗配额

- **WHEN** 向配置限额的任务发送多个错误签名请求后再发送合法请求
- **THEN** 错误签名请求返回 `401`
- **AND** 随后的合法请求仍可使用完整配额

#### Scenario: 超时补充令牌

- **WHEN** 令牌耗尽后经过足够时间使令牌桶按速率补充至少 1 个令牌
- **THEN** 下一次合法请求可再次通过限流
