## Why

后续规划中的调度与任务可靠性需要补齐：Cron 宏、按年龄清理运行记录、通知失败重试与告警；门控生态需要支持试跑注入环境变量和 RSS/Atom 模板。

## What Changes

- Cron 解析支持 `@hourly/@daily/@midnight/@weekly/@monthly/@yearly/@annually` 宏。
- 新增配置 `runs_max_age_days` 与 `runs prune --max-age-days`，按 mtime 删除过期 run record，自动裁剪同时应用 `runs_keep` 与年龄。
- `notify_command` 最多尝试 3 次，重试记录 `kind=notify action=retry`，耗尽触发 `notify_failed` 告警。
- `okron check <gate> --env K=V` 注入试跑环境变量；新增第 4 个门控模板 `rss-atom`（HTTP/HTTPS/本地文件）。

## Capabilities

### Modified Capabilities

- `job-scheduling`：Cron 宏、runs 年龄裁剪、通知重试。
- `cli-and-service` / `agent-harness`：check --env、rss-atom 模板、runs prune 参数。

## Impact

仅扩展调度解析、运行记录清理、通知与门控工具链；保持既有配置和脚本兼容。
