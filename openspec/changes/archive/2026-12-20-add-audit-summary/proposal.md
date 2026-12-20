## Why

已有 `audit export` 支持原始日志导出，但值班复盘与控制面接入需要按时间范围快速聚合告警、门控、任务、调用与 Hub 动作统计。

## What Changes

- 新增 `okron audit summary [--since] [--until]`，复用日志轮转读取与时间边界解析，输出结构化 JSON 聚合结果。

## Capabilities

### Modified Capabilities

- `cli-and-service`：新增审计汇总命令。

## Impact

只读日志聚合，不影响现有导出与写入格式。
