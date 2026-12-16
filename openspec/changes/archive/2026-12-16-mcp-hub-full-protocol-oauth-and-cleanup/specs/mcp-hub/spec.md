# mcp-hub Delta

## ADDED Requirements

### Requirement: MCP 协议资源与提示代理

Hub MUST 在 `initialize` 声明 resources/prompts 能力，并 MUST 代理 `resources/list`、`resources/templates/list`、`resources/read`、`prompts/list`、`prompts/get`；prompt 名称 MUST 使用 `<server>__<prompt>` 命名空间，重复资源 URI MUST 取首个上游并记录日志。

#### Scenario: 读取上游资源与提示

- **WHEN** 上游声明 resources/prompts 能力且客户端调用 `resources/read` 或 `prompts/get`
- **THEN** Hub 将请求转发到对应上游并返回其结果

### Requirement: 采样请求本地应答

stdio 上游发出 `sampling/createMessage` 请求时，Hub MUST 调用 `sampling_command`（或环境变量 `OKRON_HUB_SAMPLING_COMMAND`）以 JSON stdin/stdout 应答；未配置或命令失败时 MUST 返回 JSON-RPC error。

#### Scenario: sampling 命令应答

- **WHEN** 上游在工具调用中发起 `sampling/createMessage` 且已配置 `sampling_command`
- **THEN** Hub 执行本地命令并将输出作为采样结果返回上游，工具调用成功

### Requirement: 上游断线自动重连

上游进程退出或连接错误时，Hub MUST 重新连接并刷新能力清单，然后重试当前调用一次。

#### Scenario: 首次调用进程退出

- **WHEN** 上游首次工具调用时进程退出，重连后第二次调用成功
- **THEN** 客户端收到成功的工具结果

### Requirement: HTTP 上游 OAuth 2.0

HTTP MCP 上游 MUST 支持 oauth 配置与 `okron mcp oauth <name>` 登录；支持 client_credentials、refresh_token 自动续期、issuer 元数据发现与 PKCE 授权码流程，令牌缓存 MUST 为 0600 且连接时自动注入 Bearer token。

#### Scenario: 过期令牌自动刷新

- **WHEN** 令牌缓存过期且包含 refresh_token
- **THEN** Hub 连接前调用 token endpoint 刷新并保存新令牌，再以新 Bearer token 连接上游
