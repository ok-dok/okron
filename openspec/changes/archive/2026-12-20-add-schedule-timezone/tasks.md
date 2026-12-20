## 1. 调度时区与 DST

- [x] 1.1 引入 `chrono-tz`，新增 `parse_timezone`、`cron_matches_tz`、`schedule_slot` 与按时区转换的 `job_is_due`。
- [x] 1.2 任务定义/CLI 支持 `timezone` / `--timezone`（仅 cron），持久化并校验；`save_run_state` 使用任务时区槽位。
- [x] 1.3 修复 DST 回拨去重：同分钟重复 tick 跳过，相隔一小时同一墙上时间允许再次触发；保留历史槽位兼容。
- [x] 1.4 新增 `tests/schedule_timezone.rs` 覆盖校验、Asia/Shanghai 跨日 tick、纽约春季前跳/秋季回拨端到端 tick 与核心匹配/去重。
- [x] 1.5 更新 README、CHANGELOG 并归档 OpenSpec。
