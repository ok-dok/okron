# job-scheduling Delta

## ADDED Requirements

### Requirement: Cron 宏

调度表达式 MUST 支持 `@hourly`、`@daily`、`@midnight`、`@weekly`、`@monthly`、`@yearly`、`@annually` 宏并等价展开为 5 段 Cron。

#### Scenario: 注册 @daily 任务

- **WHEN** 用户执行 `okron job add daily --schedule @daily --prompt hi`
- **THEN** 任务注册成功且在每天 00:00 到期

### Requirement: 按年龄裁剪运行记录

新增配置 `runs_max_age_days`（0..3650，默认 0 关闭，`OKRON_RUNS_MAX_AGE_DAYS` 可覆盖）与 `runs prune --max-age-days N`；裁剪 MUST 删除 mtime 早于阈值的 run record，即使其仍在 `runs_keep` 保留数量内。

#### Scenario: 删除过期记录

- **WHEN** 任务有一条 2020 年 mtime 的记录和一条新记录，配置 `runs_max_age_days=1` 后执行裁剪
- **THEN** 旧记录被删除，新记录保留

### Requirement: 通知重试

`notify_command` 失败 MUST 最多重试 3 次并记录 `kind=notify action=retry` 审计行；全部失败 MUST 触发 `notify_failed` 告警。

#### Scenario: 首次失败重试成功

- **WHEN** 通知命令首次退出非零、第二次成功
- **THEN** 任务执行记录正常写入通知文件，日志包含一次 notify retry
