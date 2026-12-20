## MODIFIED Requirements

### Requirement: 采样请求本地应答

stdio 上游发出 `sampling/createMessage` 请求时，Hub MUST 调用 `sampling_command`（或环境变量 `OKRON_HUB_SAMPLING_COMMAND`）以 JSON stdin/stdout 应答；未配置或命令失败时 MUST 返回 JSON-RPC error。HTTP 上游在工具调用对应的 POST 响应的 `text/event-stream`（SSE）流中发起带 `method` 与 `id` 的 `sampling/createMessage` JSON-RPC 请求时，Hub（未启用 Broker）MUST 调用同一本地采样命令，并通过独立 POST（携带协议请求头、secrets/OAuth 注入头与会话 ID）回传 JSON-RPC `result` 或错误（未配置/命令失败时 MUST 为 `error` 且 code `-32601`），然后继续读取 SSE 直到匹配的最终响应。启用 `broker_socket` 时，上述 SSE 采样应答 MUST 由 Broker 在上游侧完成，Hub 客户端只接收最终响应。SSE 响应解析 MUST 仅把无 `method` 字段且 id 与请求匹配的消息当作最终响应，避免与服务端请求 id 冲突。系统不要求实现独立 GET SSE 推送流。

#### Scenario: sampling 命令应答

- **WHEN** stdio 上游在工具调用中发起 `sampling/createMessage` 且已配置 `sampling_command`
- **THEN** Hub 执行本地命令并将输出作为采样结果返回上游，工具调用成功

#### Scenario: HTTP SSE 采样往返

- **WHEN** HTTP 上游在工具调用的 SSE 响应流中发送 `sampling/createMessage` 请求且已配置 `sampling_command`
- **THEN** 客户端执行采样命令并通过 POST 回传采样结果（携带会话 ID）
- **AND** 工具调用继续并返回最终结果，响应与日志不包含采样命令内部凭据

#### Scenario: Broker 模式 SSE 采样

- **WHEN** 启用 `broker_socket` 后 HTTP 上游在 SSE 流中发起采样请求
- **THEN** Broker 读取 SSE 事件、执行本地采样命令并携带注入的 secrets 头与会话 ID 回传应答
- **AND** Hub 客户端只收到最终工具结果

#### Scenario: 未配置采样命令

- **WHEN** 上游发起采样请求但未配置 `sampling_command`
- **THEN** 客户端/Broker 回传 JSON-RPC error（code -32601）且调用在超时前结束
