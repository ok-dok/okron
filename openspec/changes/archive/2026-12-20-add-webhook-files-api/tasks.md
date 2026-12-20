## 1. Webhook 变更文件 API 回退

- [x] 1.1 新增 `src/webhook_files.rs`：GitHub/GitLab changed-files API 拉取、token/base 解析、响应校验、分页上限 fail-closed。
- [x] 1.2 Webhook HTTP 处理器在路径过滤前按需补拉路径，合并匹配；失败返回 503 并写审计/告警，不泄露 token 或响应体。
- [x] 1.3 任务定义/CLI 新增 `webhook_fetch_files` / `webhook_api_token_env` / `webhook_api_base` 校验与存储。
- [x] 1.4 新增 `tests/webhook_files_api.rs` 覆盖参数校验、GitHub/GitLab 端到端、路径过滤、API 失败 fail-closed 与解析器。
- [x] 1.5 更新 README、CHANGELOG 并归档 OpenSpec 变更。
