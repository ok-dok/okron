# agent-harness Delta

## ADDED Requirements

### Requirement: RSS/Atom 门控模板

`okron gate init rss-atom [--name <gate>]` MUST 生成读取 `FEED_URL`（HTTP/HTTPS/本地文件）的门控脚本，在 RSS/Atom 条目集合变化时输出 run，否则 skip。

#### Scenario: 本地 RSS 变化检测

- **WHEN** 使用 `FEED_URL=file://...` 连续执行两次 `okron check feed-watch`
- **THEN** 首次输出 run，二次内容未变输出 skip
