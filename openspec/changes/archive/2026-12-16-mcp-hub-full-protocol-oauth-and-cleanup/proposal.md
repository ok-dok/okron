## Why

v1.0 剩余边界中 MCP Hub 仅支持 tools，缺少 resources/prompts/sampling、HTTP OAuth 与上游断线自动重连；同时旧式 CLI Agent 的 `mcp_target` 静态导出仍会写 `generated/`，需要按 v1 清理计划移除。

## What Changes

- MCP Hub 代理 `resources/list`、`resources/templates/list`、`resources/read` 与 `prompts/list`、`prompts/get`，并声明对应能力与命名空间。
- stdio 上游支持服务端 `sampling/createMessage` 请求：Hub 调用本地 `sampling_command`（`OKRON_HUB_SAMPLING_COMMAND`）以 JSON stdin/stdout 应答，未配置返回明确错误。
- 上游连接错误/进程退出时自动重连、重新发现能力并重试一次当前调用。
- HTTP MCP 上游支持 OAuth 2.0：`mcp add` 增加 `--oauth-*` 配置；`okron mcp oauth` 支持 client_credentials、refresh_token 续期、issuer 元数据发现与 PKCE 授权码登录；令牌缓存 0600。
- 移除旧式 `mcp_target`：删除 CLI 参数、预设/Agent 字段、`mcp export` 导出函数、`generated/` 写入与 `OKRON_MCP_CONFIG` 注入。

## Capabilities

### Modified Capabilities

- `mcp-hub`：resources/prompts/sampling/OAuth/自动重连。
- `agent-harness` / `cli-and-service`：移除旧式 mcp_target 导出，新增 `okron mcp oauth`。

## Impact

仅影响 MCP 相关实现、配置与文档；不删除已有 `$OKRON_HOME/mcp/*.json` 定义，旧 Agent 定义中的 `mcp_target` 字段将被忽略并可在重新注册时移除。
