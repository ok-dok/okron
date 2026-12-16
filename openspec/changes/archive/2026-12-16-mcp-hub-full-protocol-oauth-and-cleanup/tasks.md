## 1. MCP Hub 协议补全

- [x] 1.1 代理 resources/list、resources/templates/list、resources/read（保留 URI，重复取首个）与 prompts/list、prompts/get（`<server>__<prompt>`）。
- [x] 1.2 stdio 上游 `sampling/createMessage` 经 `sampling_command` / `OKRON_HUB_SAMPLING_COMMAND` 本地命令应答。
- [x] 1.3 上游连接错误自动重连并重试一次当前调用。

## 2. HTTP OAuth 2.0

- [x] 2.1 `mcp add` 支持 oauth 配置字段与 `--oauth-*` 参数并校验。
- [x] 2.2 新增 `okron mcp oauth`：client_credentials、refresh_token 自动续期、issuer 发现、PKCE 授权码登录与 0600 令牌缓存。
- [x] 2.3 Hub 连接 HTTP 上游时自动注入 Bearer token 并在过期前刷新。

## 3. 移除旧式 mcp_target

- [x] 3.1 删除 CLI `--mcp-target`、预设/Agent 字段、`mcp_config` 注入与 `mcp export`/`write_generated` 函数。
- [x] 3.2 更新 README/ACP/Provider/安装文档与 CHANGELOG。

## 4. 验证与归档

- [x] 4.1 新增 `tests/mcp_advanced.rs` 覆盖 resources/prompts/sampling/reconnect/oauth refresh，全量测试与 clippy 通过。
- [x] 4.2 OpenSpec 校验通过并归档。
