# webhook-trigger Delta

## ADDED Requirements

### Requirement: Webhook 排除过滤

Webhook 过滤 MUST 支持 `exclude_events`、`exclude_actions`、`exclude_branches`、`exclude_paths`、`exclude_labels`、`exclude_comment_contains` 六类排除规则，并 MUST 提供对应 CLI `--exclude-*` 参数；任一排除规则命中 MUST 在入队前过滤事件。

#### Scenario: 排除标签与评论关键字

- **WHEN** 过滤规则包含 `exclude_labels=["needs-review"]` 或 `exclude_comment_contains=["please review"]` 且事件命中排除条件
- **THEN** 事件被过滤返回 `202 filtered`，不入队也不唤醒 Agent
