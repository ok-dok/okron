# cli-and-service Delta

## ADDED Requirements

### Requirement: MCP OAuth 命令

CLI MUST 提供 `okron mcp oauth <name> [--client-secret ...] [--refresh-token ...] [--no-browser]`；MCP server 定义 MUST 支持 `--oauth-token-url`、`--oauth-authorization-url`、`--oauth-issuer`、`--oauth-client-id`、`--oauth-scopes`、`--oauth-redirect-uri`。

#### Scenario: 获取 OAuth 令牌

- **WHEN** 用户为配置了 oauth 的 HTTP 上游执行 `okron mcp oauth remote --client-secret ...`
- **THEN** CLI 调用 token endpoint 并写入 0600 的 `secrets/<name>.oauth.json`
