## ADDED Requirements

### Requirement: PR/MR 变更文件 API 回退与路径过滤

当 Webhook 任务 `webhook_source` 为 `github` 或 `gitlab`、任务配置 `webhook_fetch_files=true`、过滤规则包含非空 `paths` 或 `exclude_paths`，且事件 payload 未提取到任何路径时，系统 MUST 在路径过滤前通过平台 API 拉取 changed files，并将返回路径（含重命名旧路径）与 payload 路径合并后执行 glob 过滤。GitHub MUST 调用 `GET {base}/repos/{owner}/{repo}/pulls/{number}/files?per_page=100&page=N` 并最多分页 10 页（1000 条），达到上限仍有更多文件时 MUST 报错；GitLab MUST 调用 `GET {base}/projects/{project}/merge_requests/{iid}/changes`。API base 优先级为任务 `webhook_api_base` > 环境变量 `OKRON_WEBHOOK_API_BASE` > 平台默认值；token MUST 仅从 `webhook_api_token_env` 指定（缺省 `OKRON_WEBHOOK_API_TOKEN`）的环境变量读取并放入请求头，且 MUST NOT 写入日志或审计。API 失败、token 缺失、响应畸形或过大时，系统 MUST 返回 `503 file_fetch_failed`、不得入队，并记录 `files_fetch_failed` 审计与 `webhook_file_fetch_failed` 告警；成功时记录 `files_fetched` 元数据审计。

#### Scenario: GitHub PR 缺少文件列表时按 API 过滤

- **WHEN** GitHub `pull_request` payload 不含文件且任务过滤 `paths=["src/*.rs"]` 并启用 `webhook_fetch_files`
- **THEN** 服务端携带 `Authorization: Bearer <token>` 请求 GitHub files API
- **AND** API 返回包含 `src/lib.rs` 时事件返回 `202 queued`；只返回 `docs/only.md` 时返回 `202 filtered` 且不入队

#### Scenario: GitLab MR 经 changes API 过滤

- **WHEN** GitLab merge request payload 不含文件且过滤 `paths=["api/*.rs"]` 并启用 `webhook_fetch_files`
- **THEN** 服务端携带 `PRIVATE-TOKEN` 请求项目 changes API
- **AND** 返回的 `new_path` / `old_path` 命中时事件入队

#### Scenario: API 失败时 fail-closed

- **WHEN** changed-files API 返回非 2xx、token 缺失或响应畸形
- **THEN** 请求返回 `503 file_fetch_failed`
- **AND** 事件不得入队，并记录失败审计与告警
