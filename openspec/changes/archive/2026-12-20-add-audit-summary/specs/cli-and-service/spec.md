# cli-and-service Delta

## ADDED Requirements

### Requirement: 审计日志聚合摘要

CLI MUST 提供 `okron audit summary [--since <time>] [--until <time>]`，读取轮转日志并按时间范围输出 JSON 聚合：`total`、`by_kind`、`alerts_by_code`、`gates`、`jobs`、`calls`、`hub_actions`。

#### Scenario: 按范围汇总

- **WHEN** 用户在存在轮转日志的目录执行 `okron audit summary --since 1h`
- **THEN** 输出仅包含最近 1 小时记录的聚合计数且按时间顺序给出 `since/until` 首尾时间戳
