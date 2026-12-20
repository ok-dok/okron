## ADDED Requirements

### Requirement: Cron 任务时区与 DST 调度

Cron 任务 MUST 支持可选 `timezone` 字段（CLI `--timezone <IANA>`），值为合法 IANA 时区名称（最长 128 字符），任务定义与 `job add` MUST 拒绝非法名称以及用于非 cron（interval/webhook）任务的时区配置；未配置时 MUST 保持系统本地时区行为。到期判断 MUST 将当前时间转换为任务时区后再匹配 Cron 的分钟/小时/日/月/星期字段：春季前跳不存在的时间 MUST NOT 匹配；秋季回拨同一墙上时间出现两次时两次 MUST 均匹配。`last_slot` MUST 按任务时区墙上分钟计算并兼容历史格式；当 `last_slot` 相同且距 `last_run_at` 小于 120 秒时 MUST 跳过重复 tick，但秋季回拨相隔约一小时的第二次同一墙上分钟 MUST 允许再次触发。`save_run_state` MUST 使用与到期判断一致的任务时区槽位。

#### Scenario: 指定时区按当地 Cron 时间触发

- **WHEN** 任务配置 `schedule="0 9 * * *"` 与 `--timezone Asia/Shanghai`
- **THEN** UTC 00:59（当地 08:59）不触发，UTC 01:00（当地 09:00）触发，同一当地分钟再次 tick 不重复触发

#### Scenario: 春季前跳跳过不存在时间

- **WHEN** 任务为 `30 2 * * *`、`timezone=America/New_York`，在 2026-03-08 DST 前跳日
- **THEN** 当地 02:30 不存在，该日不触发；次日当地 02:30 正常触发

#### Scenario: 秋季回拨同一墙上时间触发两次

- **WHEN** 任务为 `30 1 * * *`、`timezone=America/New_York`，在 2026-11-01 回拨日
- **THEN** 05:30 UTC（EDT 01:30）与 06:30 UTC（EST 01:30）均触发，同分钟 30 秒后的重复 tick 被去重

#### Scenario: 拒绝非法时区

- **WHEN** 用户传入未知 IANA 名称，或为 interval/webhook 任务指定 `--timezone`
- **THEN** `job add` 失败；加载包含非法时区的 cron 定义时 MUST 标记问题并跳过执行
