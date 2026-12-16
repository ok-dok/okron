# job-scheduling Delta

## ADDED Requirements

### Requirement: 任务失败重试与退避

任务 MUST 支持 `max_retries`（0..10，默认 0）与 `retry_backoff_s`（0..3600，默认 30）；当执行结果为 `error` 或 `timeout` 且未超过重试次数时 MUST 等待退避后重试，最终 run record MUST 记录 `attempts`。

#### Scenario: 首次失败后重试成功

- **WHEN** 任务配置 `max_retries=2`、`retry_backoff_s=0`，执行器第一次返回 error 第二次返回 ok
- **THEN** 最终 run record 状态为 `ok` 且 `attempts=2`

### Requirement: 运行记录自动裁剪

当配置 `runs_keep`（默认 200，0 表示关闭，环境变量 `OKRON_RUNS_KEEP` 可覆盖）大于 0 时，`tick` 与 Webhook 分发完成后 MUST 按任务保留最新 `runs_keep` 条记录并删除更旧记录。

#### Scenario: tick 后自动裁剪

- **WHEN** `runs_keep=2` 且某任务已有 4 条运行记录后执行 `tick`
- **THEN** 该任务 `runs/<job>/` 下仅保留最新 2 条 JSON
