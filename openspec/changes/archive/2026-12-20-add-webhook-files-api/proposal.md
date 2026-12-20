## Why

GitHub / GitLab 的 PR/MR Webhook payload 通常不包含完整变更文件列表，导致仅靠 `paths` / `exclude_paths` 过滤的任务在真实平台事件上无法命中或误放行。需要由 Webhook 服务在路径过滤前按平台 API 补拉 changed files，并在拉取失败时 fail-closed。

## What Changes

- 任务新增 `webhook_fetch_files`（`--webhook-fetch-files`）、`webhook_api_token_env`（`--webhook-api-token-env`，默认 `OKRON_WEBHOOK_API_TOKEN`）、`webhook_api_base`（`--webhook-api-base`，也支持环境变量 `OKRON_WEBHOOK_API_BASE`）。
- 当 `github` / `gitlab` 源 payload 未提取到任何路径且过滤规则包含 `paths` / `exclude_paths`、任务开启 `webhook_fetch_files` 时，Webhook 服务调用平台 API：
  - GitHub `GET /repos/{owner}/{repo}/pulls/{number}/files?per_page=100&page=N`，最多 10 页（1000 条），超限报错；
  - GitLab `GET /projects/{project}/merge_requests/{iid}/changes`。
- token 仅从指定环境变量读取并放入请求头，不写入日志；API 失败、token 缺失、响应畸形/过大、超限时返回 `503 file_fetch_failed` 且不入队，记录审计 `files_fetch_failed` 与告警 `webhook_file_fetch_failed`。成功拉取后写入 `files_fetched` 审计并合并路径执行过滤。
- 仅允许 `github` / `gitlab` 源启用 `webhook_fetch_files`；任务定义校验 env 名与 base URL。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `webhook-trigger`：PR/MR 变更文件 API 回退与 fail-closed 语义。
- `job-scheduling`：Webhook 任务新增 fetch-files 配置与校验。

## Impact

- 未启用 `webhook_fetch_files` 时行为不变；启用后仅在 payload 缺少路径且存在路径过滤时产生额外平台 API 请求。
- `codeup` / `okron` 源不支持该回退，仍可在门控脚本中补充过滤。
