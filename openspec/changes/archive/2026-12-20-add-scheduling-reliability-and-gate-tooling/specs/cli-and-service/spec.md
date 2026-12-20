# cli-and-service Delta

## ADDED Requirements

### Requirement: 门控试跑环境注入

`okron check <gate>` MUST 支持可重复的 `--env K=V` 参数，将额外环境变量仅注入本次试跑。

#### Scenario: 注入 FEED_URL 试跑

- **WHEN** 用户执行 `okron check feed-watch --env FEED_URL=file:///tmp/feed.xml`
- **THEN** 门控脚本读取到该变量并输出裁决；格式非 K=V 返回退出码 2
