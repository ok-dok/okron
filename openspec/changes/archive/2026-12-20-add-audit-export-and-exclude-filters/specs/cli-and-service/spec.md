# cli-and-service Delta

## ADDED Requirements

### Requirement: 审计日志导出

CLI MUST 提供 `okron audit export [--since <time>] [--until <time>] [--kind K] [--job J] [--gate G] [--code C] [--limit N] [--pretty]`；MUST 读取 `log.jsonl` 与轮转备份并按时间先后输出过滤后的 JSON 记录。

#### Scenario: 按时间与告警码导出

- **WHEN** 用户执行 `okron audit export --since 1h --kind alert`
- **THEN** 输出最近 1 小时内所有 `kind=alert` 日志行，按时间先后顺序且包含轮转备份中的匹配行
