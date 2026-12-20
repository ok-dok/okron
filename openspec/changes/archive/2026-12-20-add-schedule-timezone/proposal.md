## Why

Cron 任务当前只能按系统本地时区求值，服务器跨时区部署或多地区任务需要显式时区；同时 DST 回拨会让同一墙上分钟出现两次，仅按本地时间字符串去重会漏掉第二次调度。

## What Changes

- Cron 任务新增可选 `timezone`（CLI `--timezone <IANA>`，IANA 名称，最长 128 字符，仅适用于 cron 任务）；未设置时保持系统本地时区行为。
- `job add` 与任务定义校验拒绝非法时区、非 cron 任务时区；持久化规范化的 IANA 名称。
- 调度到期判断按任务时区转换 UTC 当前时间后匹配 5 段 Cron/宏字段（春季前跳不存在时间自然不匹配；秋季回拨两次均匹配）。
- `last_slot` 按任务时区墙上分钟计算，兼容历史格式；同分钟重复 tick 通过 `last_slot` 且 `now - last_run_at < 120s` 去重，秋季回拨相隔一小时的第二次出现允许再次触发；`save_run_state` 使用同一时区槽位。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `job-scheduling`：Cron 任务级时区、校验与 DST 语义。

## Impact

- 引入编译期依赖 `chrono-tz`（不增加运行时外部依赖）。Webhook/interval 任务行为不变；未设置时区的 cron 任务保持本地时区兼容。
