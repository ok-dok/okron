## MODIFIED Requirements

### Requirement: 任务失败重试与退避

任务 MUST 支持统一的 `max_retries`（0..10，定时/手工任务默认 0，Webhook 任务默认 2）、`retry_backoff_s`（0..3600，默认 30）与 `retry_jitter_s`（0..3600，默认 0），CLI 参数为 `--max-retries`、`--retry-backoff`、`--retry-jitter`，并 MUST 移除独立 `--webhook-max-retries`、`--webhook-retry-backoff`、`--webhook-retry-jitter` 参数（仅在读取既有磁盘 JSON 时兼容旧字段）。定时或手工执行遇 `error`/`timeout` 时 MUST 在进程内按退避与抖动重试并记录 `attempts`；Webhook 事件分发 MUST 交由队列统一退避重试，不得在进程内再次 sleep 重试。

#### Scenario: 首次失败后重试成功

- **WHEN** 定时任务配置 `max_retries=2`、`retry_backoff_s=0`，执行器第一次返回 error 第二次返回 ok
- **THEN** 最终 run record 状态为 `ok` 且 `attempts=2`

#### Scenario: 拒绝旧的 Webhook 专属重试参数

- **WHEN** 用户执行 `okron job add` 并传入 `--webhook-max-retries`、`--webhook-retry-backoff` 或 `--webhook-retry-jitter`
- **THEN** 命令因未知参数失败

## REMOVED Requirements

### Requirement: Webhook 变更文件回退任务配置

**Reason**: 按架构减法决策 1B 移除 `webhook_fetch_files`、`webhook_api_token_env`、`webhook_api_base` 配置项与对应 CLI 参数；定义校验与 `job add` MUST 拒绝包含这些字段的新旧配置并提示迁移命令。
**Migration**: 执行 `okron gate init github-pr-files` 创建门控脚本并通过 `--gate` 绑定到 Webhook 任务。
