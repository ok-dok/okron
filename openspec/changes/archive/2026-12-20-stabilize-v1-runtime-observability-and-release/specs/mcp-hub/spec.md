# mcp-hub Delta

## ADDED Requirements

### Requirement: 重连后重建目录索引

Hub MUST 在上游断线重连成功后重建工具、resources/templates 与 prompts 的全局索引，重连后发现的新工具/资源/prompt MUST 立即出现在后续列表与调用路由中。

#### Scenario: 重连后工具改名

- **WHEN** 上游首次启动暴露 `before_crash`，崩溃重连后暴露 `after_crash`
- **THEN** `tools/list` 只返回新名称并可正常调用

### Requirement: OAuth 缓存并发安全与 PKCE 流程

OAuth token 缓存的检查/刷新/写回 MUST 在同一 `oauth-<server>` 文件锁内串行执行；PKCE 授权码登录 MUST 使用 S256 challenge 与 state 校验并完成 token 交换。

#### Scenario: PKCE 登录

- **WHEN** 用户执行 `okron mcp oauth <name> --no-browser` 并完成本地回调
- **THEN** token endpoint 收到 `grant_type=authorization_code` 与 `code_verifier`，0600 缓存写入 access/refresh token
