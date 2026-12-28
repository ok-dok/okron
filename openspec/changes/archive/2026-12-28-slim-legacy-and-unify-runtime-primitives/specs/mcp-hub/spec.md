## MODIFIED Requirements

### Requirement: 注册 MCP server 定义

系统 MUST 支持注册、查询、移除 MCP server 定义，传输类型支持 `stdio` 与 `http`（Streamable HTTP）。HTTP+SSE 传输已于 2025-03-26 弃用，系统 MUST NOT 接受 `sse` 传输类型：注册时拒绝，历史定义在连接时也 MUST 拒绝并给出迁移提示，MUST NOT 静默按其它传输处理。每条定义 MUST 带有 `read_only` 标记，缺省为 `true`；`read_only=true` 的定义不得声明写工具。

写工具 MUST 按**工具**判定，不能只按 server 标签：工具自带 `annotations.readOnlyHint=true` 视为只读；未标注时 MUST 按名称动词启发式判定（`write_*`、`create_*`、`delete_*`、`send_*` …），拿不准 MUST 归为写。

#### Scenario: 注册 stdio server

- **WHEN** 用户注册命令为 `npx`、参数为 `["-y","@modelcontextprotocol/server-filesystem","/data"]` 的 server
- **THEN** `mcp list` 显示该 server 及 `read_only=true`
- **AND** 参数以数组形式保存，不经 shell 拼接

#### Scenario: 参数以短横线开头

- **WHEN** 用户提供的参数中包含 `-y`
- **THEN** 系统正确保存该参数，不把它误判为命令行选项

### Requirement: 采样请求本地应答

stdio 上游发出 `sampling/createMessage` 请求时，Hub MUST 调用 `sampling_command`（或环境变量 `OKRON_HUB_SAMPLING_COMMAND`）以 JSON stdin/stdout 应答；未配置或命令失败时 MUST 返回 JSON-RPC error。HTTP 上游在工具调用对应的 POST 响应的 `text/event-stream`（SSE）流中发起带 `method` 与 `id` 的 `sampling/createMessage` JSON-RPC 请求时，Hub（未启用 Broker）MUST 调用同一本地采样命令，并通过独立 POST（携带协议请求头、secrets/OAuth 注入头与会话 ID）回传 JSON-RPC `result` 或错误（未配置/命令失败时 MUST 为 `error` 且 code `-32601`），然后继续读取 SSE 直到匹配的最终响应。启用 `broker_socket` 时，上述 SSE 采样应答 MUST 由 Broker 在上游侧完成，Hub 客户端只接收最终响应。单次 MCP 请求中允许处理的 `sampling/createMessage` 回调 MUST 不超过 8 次，超限返回 JSON-RPC error（code `-32000`）；采样钩子子进程 MUST 注入 `OKRON_IN_SAMPLING_HOOK=1`，当检测到该标记时 MUST 拒绝递归触发并记录 `ok=false` 审计。SSE 响应解析 MUST 仅把无 `method` 字段且 id 与请求匹配的消息当作最终响应，避免与服务端请求 id 冲突。系统不要求实现独立 GET SSE 推送流。

#### Scenario: sampling 命令应答

- **WHEN** stdio 上游在工具调用中发起 `sampling/createMessage` 且已配置 `sampling_command`
- **THEN** Hub 执行本地命令并将输出作为采样结果返回上游，工具调用成功

#### Scenario: 递归或超限采样被拦截

- **WHEN** 采样钩子在 `OKRON_IN_SAMPLING_HOOK=1` 下再次触发采样，或单次请求发出超过 8 次采样请求
- **THEN** 系统拒绝执行采样命令并返回 JSON-RPC 错误

## ADDED Requirements

### Requirement: Streamable HTTP 会话韧性与传输边界

Hub 与 Broker MUST 复用同一 `StreamableHttpTransport` 实现：禁用 HTTP 重定向、对响应与 SSE 流强制施加 16 MiB 总字节上限、按 SSE 规范用换行符拼接同一事件内的多行 `data:` 行、在所有错误文本中脱敏 URL 的 query 与 fragment。面对 OAuth 上游返回 `401` 时 MUST 执行一次加锁强制令牌刷新（优先锁定已缓存 `token_url`）并重试原请求一次；直连 `HttpMcpClient` 在非 `initialize` 请求返回 `404` 且存在 `Mcp-Session-Id` 时 MUST 清空会话并重新 `initialize` 后重试一次；会话关闭时 MUST 尽力发送带 `Mcp-Session-Id` 的 `HTTP DELETE`（1s 超时）。

#### Scenario: 多行 SSE 帧与重定向拦截

- **WHEN** 上游以多行 `data:` SSE 返回 JSON-RPC 响应，或返回 `302` 重定向
- **THEN** 多行 SSE 事件被正确拼接解析；`302` 重定向不被跟随并报错

#### Scenario: 401 刷新、404 重建与 DELETE 释放

- **WHEN** 上游依次返回 `401`（OAuth）或 `404`（会话过期），且最终会话正常关闭
- **THEN** 系统自动完成一次令牌刷新重试或会话重建重试，并在关闭时发送 `HTTP DELETE`

## REMOVED Requirements

### Requirement: 导出为宿主要求的配置格式

**Reason**: 按架构减法决策 2B 移除旧式静态宿主配置导出（`mcp export` / `{{mcp_config}}` 残余）。
**Migration**: 统一通过 `okron mcp serve` 以单条目 stdio Hub 接入宿主。
