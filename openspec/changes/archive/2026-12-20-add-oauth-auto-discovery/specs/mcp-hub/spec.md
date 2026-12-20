## ADDED Requirements

### Requirement: HTTP MCP OAuth 自动发现

HTTP MCP 上游的 `oauth` 配置包含 `client_id` 且 server `url` 为 `http://` 或 `https://` 时，系统 MUST 允许省略 `token_url` 与 `issuer`。当需要解析令牌端点/授权端点且缺少显式配置时，系统 MUST 按以下顺序自动发现：向 MCP URL 发 GET 并解析 `WWW-Authenticate` 的 `resource_metadata` 参数；尝试源站的 `/.well-known/oauth-protected-resource<path>` 与 `/.well-known/oauth-protected-resource`；从 protected resource metadata 读取 `authorization_servers[0]`（或 `authorization_server`）作为 issuer，并读取 `/.well-known/oauth-authorization-server` / `/.well-known/openid-configuration` 获取 `token_endpoint` 与可选 `authorization_endpoint`；若以上失败则回退到 MCP URL origin 的授权服务器元数据。发现结果 MUST 在进程内缓存至少 1 小时（过期后重新发现），成功后 MUST 写 `kind=oauth, action=discovered, server, issuer, has_authorization_endpoint` 审计日志。OAuth 发现与令牌请求客户端 MUST NOT 跟随 HTTP 重定向。`bearer_token` 在访问令牌缓存有效时 MUST 直接返回令牌且不得触发发现；发现失败且没有可用 `token_url` 时 MUST 返回明确错误且不得写缓存。显式 `token_url` / `issuer` / `authorization_url` 配置 MUST 保持兼容优先。

#### Scenario: WWW-Authenticate 指向 protected resource metadata

- **WHEN** 用户仅用 `mcp add remote --url http://host/mcp --oauth-client-id cid` 注册，MCP 端点 GET 返回 `401 WWW-Authenticate: Bearer resource_metadata="..."`，元数据指向 issuer 与 token_endpoint
- **THEN** `okron mcp oauth remote --client-secret sec` 使用 client_credentials 获取令牌并保存 `secrets/remote.oauth.json`（0600）
- **AND** 日志包含 `oauth.discovered`
- **AND** 后续 `okron call remote <tool>` 携带发现的 Bearer 令牌调用上游

#### Scenario: 无 WWW-Authenticate 时使用 path-aware well-known

- **WHEN** MCP 端点未返回 `WWW-Authenticate`，但 `/.well-known/oauth-protected-resource<path>` 返回 `authorization_servers`
- **THEN** 系统继续读取源站授权服务器元数据并完成令牌获取

#### Scenario: 自动发现失败不写缓存

- **WHEN** MCP 端点不可达且无 well-known 元数据
- **THEN** `okron mcp oauth` 失败并报告 discovery failed
- **AND** 不创建 `secrets/<server>.oauth.json`
