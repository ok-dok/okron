# webhook-trigger Delta

## ADDED Requirements

### Requirement: 独立去重表

Webhook 队列 MUST 使用独立 `webhook_dedupe` 表保存 `(job, id)` 去重记录；终态事件裁剪 MUST NOT 删除去重记录，旧 `(job, id)` 在裁剪后重投 MUST 返回 duplicate 而非重新入队。

#### Scenario: 裁剪后重放仍被拒绝

- **WHEN** 某事件已执行并因 `webhook prune --keep 0` 被删除，随后同一 `(job, id)` 再次入队
- **THEN** 入队返回 false（duplicate），队列不新增事件

### Requirement: 失败事件自动退避重试

Webhook 任务 MUST 支持 `webhook_max_retries`（0..10，默认 2）与 `webhook_retry_backoff_s`（0..3600，默认 30）；事件执行 `error`/`timeout` 且尝试次数未超过上限时 MUST 按指数退避设置 `next_retry_at` 并重新入队，耗尽后 MUST 进入 `dead` 且保留 payload/attempts/last_error。

#### Scenario: 自动重试后成功

- **WHEN** 任务配置 `webhook_max_retries=2`、`webhook_retry_backoff_s=0`，首次执行失败第二次成功
- **THEN** 事件最终 status 为 `ok` 且 attempts=2，无需人工 retry

### Requirement: 路径过滤字段提取

`--filter-path` MUST 从 payload 常见的 `commits[].added/modified/removed`、`files`、`changes` 及 `path/filename/new_path/old_path` 字段递归提取路径并做 glob 匹配。

#### Scenario: 嵌套变更路径命中

- **WHEN** payload 在 `commits[].modified` 中包含 `src/lib.rs` 且过滤规则为 `src/*.rs`
- **THEN** 事件匹配过滤规则
