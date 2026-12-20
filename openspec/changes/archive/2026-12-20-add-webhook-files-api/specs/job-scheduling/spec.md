## ADDED Requirements

### Requirement: Webhook 变更文件回退任务配置

任务定义 MUST 支持 `webhook_fetch_files`（布尔）、`webhook_api_token_env`（合法环境变量名，1..128 字符，`[A-Za-z_][A-Za-z0-9_]*`）、`webhook_api_base`（`http://` 或 `https://` URL，不含空白，最长 512 字节），三者仅允许用于 `schedule=webhook` 任务。`webhook_fetch_files=true` 时 `webhook_source` MUST 为 `github` 或 `gitlab`，否则 `job add` 与定义校验 MUST 拒绝。CLI MUST 提供 `--webhook-fetch-files`、`--webhook-api-token-env <ENV>`、`--webhook-api-base <URL>`。

#### Scenario: 拒绝不支持的源和非法参数

- **WHEN** 用户为 `webhook_source=okron` 或 `codeup` 任务传入 `--webhook-fetch-files`
- **THEN** `job add` 失败并提示仅支持 github/gitlab
- **WHEN** `--webhook-api-token-env` 为非法环境变量名或 `--webhook-api-base` 非 http(s) URL
- **THEN** `job add` 失败

#### Scenario: 合法配置持久化

- **WHEN** 用户为 github/gitlab Webhook 任务传入合法参数
- **THEN** 任务定义保存 `webhook_fetch_files` 与可选 `webhook_api_token_env` / `webhook_api_base`
