## MODIFIED Requirements

### Requirement: hub 按调用方身份裁剪工具面

hub MUST 支持至少两种工具面：`gate` 只暴露 `read_only` 工具，`agent` 暴露全部工具。工具面 MUST 在 hub 侧强制执行，不能依赖客户端自觉。工具级只读判定 MUST 优先检查 `annotations.destructiveHint == true`（判写），其次检查 `annotations.readOnlyHint`；未标注时 MUST NOT 剥离原始工具名中的 `__`，MUST 先按 `camelCase`/缩略词边界切词再转小写，命中任意写/执行动词或未知动词一律保守判为写工具，仅命中已知读动词时判为只读。

#### Scenario: 门控看不见写工具与未标注驼峰写工具

- **WHEN** 以 `gate` 身份连接 hub，上游暴露 `write_item`、`createIssue`、`delete__record` 或 `issue_close`
- **THEN** `tools/list` 不包含这些写工具
- **AND** 直接调用这些工具名返回拒绝错误

### Requirement: MCP 协议资源与提示代理

Hub MUST 在 `initialize` 声明 resources/prompts 能力，并 MUST 代理 `resources/list`、`resources/templates/list`、`resources/read`、`prompts/list`、`prompts/get`；prompt 名称 MUST 使用 `<server>__<prompt>` 命名空间，重复资源 URI MUST 取首个上游并记录日志。`resources/read` 收到未命中静态索引的 URI 时，MUST 仅向声明了匹配静态前缀 `resourceTemplates` 的上游转发，不得向无关上游盲广播。

#### Scenario: 读取上游资源与提示

- **WHEN** 上游声明 resources/prompts 能力且客户端调用 `resources/read` 或 `prompts/get`
- **THEN** Hub 将请求转发到对应上游并返回其结果

#### Scenario: 未知 URI 不广播至无关上游

- **WHEN** 客户端请求 `resources/read` 且 URI 未命中任何静态资源或 `resourceTemplates` 前缀
- **THEN** Hub 直接返回 `-32002` 且不向无关上游转发该 URI

### Requirement: 重连后重建目录索引

Hub MUST 在上游断线重连成功后重建工具、resources/templates 与 prompts 的全局索引，重连后发现的新工具/资源/prompt MUST 立即出现在后续列表与调用路由中。`tools/call` 重连重建索引后 MUST 重新校验 `cat.blocked` 与 `cat.index`，若工具在 `gate` 视图下变为写工具 MUST 拒绝重试。

#### Scenario: 重连后工具改名或变为写工具

- **WHEN** 上游首次启动暴露 `before_crash`，崩溃重连后暴露 `after_crash`
- **THEN** `tools/list` 只返回新名称并可正常调用
- **WHEN** `gate` 视图下某工具重连后被判定为写工具
- **THEN** 重试被拦截并返回 refused 错误

### Requirement: OAuth 缓存并发安全与 PKCE 流程

OAuth token 缓存的检查/刷新/写回 MUST 在同一 `oauth-<server>` 文件锁内串行执行；PKCE 授权码登录 MUST 使用 S256 challenge 与 state 校验、校验 `getrandom` 与回环 `redirect_uri`、将已接受的回调 socket 切回阻塞模式并忽略空预连接与非回调请求（如 `/favicon.ico`）直到超时；自动打开浏览器前 MUST 校验 URL 为 `https://` 或回环 `http://`。

#### Scenario: PKCE 登录容忍 favicon 预连接

- **WHEN** 用户执行 `okron mcp oauth <name> --no-browser` 且客户端先请求 `/favicon.ico` 再发送合法回调
- **THEN** 服务端返回 404 后继续等待合法回调并完成 token 交换

### Requirement: HTTP MCP OAuth 自动发现

HTTP MCP 上游的 `oauth` 配置包含 `client_id` 且 server `url` 为 `http://`（仅限回环 `127.0.0.1`、`localhost`、`::1`）或 `https://` 时，系统 MUST 允许省略 `token_url` 与 `issuer`。所有非回环发现与令牌端点 MUST 强制使用 `https://`，且非回环服务器发现的元数据 MUST NOT 指向回环/私网/链路本地地址。当元数据包含 `resource`（RFC 9728）或 `issuer`（RFC 8414）时 MUST 校验其与预期值一致。发现结果 MUST 在进程内缓存至少 1 小时（过期后重新发现），成功后 MUST 写 `kind=oauth, action=discovered, server, issuer, has_authorization_endpoint` 审计日志。OAuth 发现与令牌请求客户端 MUST NOT 跟随 HTTP 重定向。`bearer_token` 在访问令牌缓存有效时 MUST 直接返回令牌且不得触发发现；需要刷新且未显式配置 `token_url` 时 MUST 优先复用缓存的 `token_url`（校验通过后），仅当缺失时才触发发现；发现失败且没有可用 `token_url` 时 MUST 返回明确错误且不得写缓存。显式 `token_url` / `issuer` / `authorization_url` 配置 MUST 保持兼容优先。

#### Scenario: 拒绝非回环明文与 SSRF 元数据

- **WHEN** 非回环服务器使用 `http://` 或通过 `WWW-Authenticate` / 元数据返回回环/私网地址
- **THEN** 发现流程拒绝该端点并报错，不发出越界请求

#### Scenario: 刷新锁定已缓存 token_url

- **WHEN** 访问令牌过期且 `secrets/<server>.oauth.json` 已缓存 `token_url` 与 `refresh_token`
- **THEN** 系统直接使用缓存的 `token_url` 执行刷新而不重新跑自动发现
