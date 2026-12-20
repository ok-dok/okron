## Why

MCP HTTP OAuth 配置目前要求用户显式提供 `token_url` 或 `issuer`；许多 MCP 服务器只在 401 `WWW-Authenticate` 与 RFC 9728 protected resource metadata 中公布授权服务器，用户额外手写端点容易出错。需要让 `mcp add --oauth-client-id` 仅凭 HTTP URL 自动发现授权元数据。

## What Changes

- `mcp add` 校验放宽：oauth 配置有 `client_id` 且 HTTP server URL 为 http(s) 时，可省略 `token_url` 与 `issuer`。
- OAuth 解析新增自动发现：GET MCP 端点读取 `WWW-Authenticate: Bearer resource_metadata="..."`；否则/失败后依次尝试 `/.well-known/oauth-protected-resource<path>` 与 `/.well-known/oauth-protected-resource`；从 `authorization_servers`（或 `authorization_server`）取 issuer 并读取授权服务器元数据（`/.well-known/oauth-authorization-server` / `openid-configuration`）；再回退到 server origin 的授权服务器元数据。
- 发现结果进程内缓存 1 小时，发现成功写 `kind=oauth action=discovered` 审计（含 issuer 与是否有 authorization_endpoint）；禁用发现与 OAuth HTTP 客户端重定向；`bearer_token` 先检查有效缓存，命中则不触发发现。
- 显式 `token_url` / `issuer` 配置保持原有行为。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `mcp-hub`：HTTP MCP OAuth 自动发现与缓存。

## Impact

- 仅当 oauth 缺少 `token_url`（或缺少 `authorization_url` 且配置了 issuer / MCP URL）时触发网络发现；有效令牌缓存路径无额外请求。
- 发现依赖平台公开的 well-known 元数据或 `WWW-Authenticate`；失败时返回明确 `OAuth ... discovery failed` 错误且不写令牌缓存。
