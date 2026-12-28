## MODIFIED Requirements

### Requirement: 调度表达式支持 cron 与固定间隔

系统 MUST 支持五段 cron（分 时 日 月 周）与固定间隔两种表达式，按本机时区解释；解析失败 MUST 在注册时拒绝，而不是在运行时空转。固定间隔（`seconds >= 60`）判定到期时 MUST 允许 5 秒定时器抖动容差并妥善处理系统时钟回拨。`jobs/` 目录下的任务文件名（stem）MUST 与定义内 `name` 一致，不一致时 MUST 隔离并记录 `job_invalid`。手工 `okron job run` MUST NOT 覆盖定时 Cron 任务的 `last_slot`；带 `--force` 强行越过门控 `skip` 时 MUST NOT 增加门控连续跳过计数。

#### Scenario: cron 到期

- **WHEN** 任务调度为 `*/5 * * * *` 且当前时间为 15:05
- **THEN** 该任务在 15:05 这一分钟到期一次

#### Scenario: 固定间隔抖动容差

- **WHEN** 任务调度为 `every 1m` 且距上次运行已过 58 秒
- **THEN** `job_is_due` 判定为到期

#### Scenario: 手工触发不抑制定时槽位

- **WHEN** 定时 Cron 任务在 15:00 被用户手工执行 `okron job run`
- **THEN** 15:00 的 `last_slot` 不被覆盖，后续定时 `tick` 仍可按槽位判断

#### Scenario: 非法表达式

- **WHEN** 用户输入 `every 5 minutes`（不支持的语法）
- **THEN** 注册被拒绝，错误说明支持的两种形式
