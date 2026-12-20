## 1. MCP OAuth 自动发现

- [x] 1.1 新增 protected resource metadata / `WWW-Authenticate` 探测与授权服务器发现，支持相对/绝对 `resource_metadata` URL 与 path-aware well-known 回退。
- [x] 1.2 发现结果进程内缓存 1 小时并写 `oauth.discovered` 审计；OAuth HTTP 客户端禁用重定向；`bearer_token` 有效缓存命中时不触发发现。
- [x] 1.3 `mcp add` 校验允许仅凭 HTTP URL + `client_id` 配置 OAuth，保留显式 token_url/issuer 兼容。
- [x] 1.4 新增 `tests/oauth_auto_discovery.rs` 覆盖 WWW-Authenticate、path-aware fallback、client_credentials 登录、缓存 0600/审计、`okron call` 使用令牌与发现失败无缓存。
- [x] 1.5 更新 README、CHANGELOG 并归档 OpenSpec。
