## Why

v1.0 稳定后进入后续规划迭代，需要补齐团队审计导出能力与 Webhook 精确排除规则，减少依赖外部脚本处理日志和过滤事件。

## What Changes

- 新增 `okron audit export`：按时间（相对时长或本地/RFC3339）、kind/job/gate/code 过滤 `log.jsonl` 及其轮转备份，默认按时间顺序输出 JSON Lines，支持 `--limit` 与 `--pretty`。
- Webhook 过滤新增 6 类排除字段（`exclude_events` / `exclude_actions` / `exclude_branches` / `exclude_paths` / `exclude_labels` / `exclude_comment_contains`）及对应 CLI `--exclude-*` 参数；正向与排除规则同时生效时任一排除命中即过滤。

## Capabilities

### Modified Capabilities

- `cli-and-service`：审计日志导出命令。
- `webhook-trigger`：正向/排除过滤叠加与 CLI 参数。

## Impact

只读审计日志与 Webhook 过滤逻辑；不改动已有日志格式和任务定义兼容性。
