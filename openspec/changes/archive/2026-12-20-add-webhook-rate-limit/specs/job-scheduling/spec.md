## ADDED Requirements

### Requirement: Webhook 限流任务配置

任务定义 MUST 支持 `webhook_rate_per_min` 整数字段（0..=60000，默认 0），且仅允许用于 `schedule=webhook` 任务；非法（非整数、越界）或用于非 webhook 任务 MUST 在 `job add` 与定义校验时拒绝。CLI MUST 提供 `--webhook-rate-per-min <N>` 并持久化到任务定义。

#### Scenario: 拒绝非法限流配置

- **WHEN** 用户传入 `--webhook-rate-per-min 60001`、负数或用于 `every 5m` 任务
- **THEN** `job add` 失败并返回非零退出码

#### Scenario: 持久化合法限流配置

- **WHEN** 用户为 webhook 任务传入 `--webhook-rate-per-min 120`
- **THEN** 任务定义保存 `webhook_rate_per_min: 120` 且任务不被定义校验标记为损坏
