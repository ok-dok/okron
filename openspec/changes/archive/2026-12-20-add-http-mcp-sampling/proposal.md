## Why

MCP Streamable HTTP 允许上游在工具调用响应的 SSE 流中发起 `sampling/createMessage`，但 Hub 当前只对 stdio 上游处理服务端主动请求；HTTP 上游的采样请求被忽略并可能让上游等待超时。需要为 HTTP 上游补齐 SSE 采样往返，并在凭据 Broker 模式下同样可用。

## What Changes

- HttpMcpClient 直接连接时，对 `Content-Type: text/event-stream` 响应逐行解析 SSE `data:` JSON：遇到带 `method` + `id` 的服务端请求（`sampling/createMessage`）时调用本地 `sampling_command`，通过独立 POST（原请求头 + 会话 ID）回传 JSON-RPC result/error，然后继续读取直到匹配的最终响应；记录响应中的 `Mcp-Session-Id` 供后续请求与应答使用。
- Broker 模式在上游侧做同样的 SSE 事件处理：Broker 调用本地采样命令并带着注入后的 secrets/OAuth 头与会话 ID 回传应答，客户端只接收最终响应。
- SSE 响应解析跳过带 `method` 的服务端请求，只匹配无 `method` 且 id 匹配的最终 JSON-RPC 响应，避免双向 id 冲突。
- 未配置 `sampling_command` 或命令失败时 MUST 回传 JSON-RPC error（code -32601），不得挂起。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `mcp-hub`：HTTP 上游采样请求在 POST SSE 流中的处理与 Broker 侧应答。

## Impact

- 仅影响收到 `text/event-stream` 响应且其中包含 JSON-RPC 请求的 HTTP MCP 调用；常规 JSON 响应与 stdio 路径不变。
- 不实现 Streamable HTTP 可选独立 GET SSE 推送流；上游需在工具调用对应的 POST 响应流中发送采样请求。
