## Why

MCP Hub 当前在每个 Hub 进程内直接读取 `secrets/<server>.json` 与 OAuth 缓存并把凭据注入上游请求。凭据虽然不进入 Agent 配置与审计日志，但仍会被每个 Hub 进程持有；需要一个本地 Broker 把凭据读取、OAuth 刷新与上游请求转发收口到单一受控进程，并限制客户端伪造凭据头或访问未配置上游。

## What Changes

- 新增 `okron broker serve [--socket <path>]` 与 `okron broker status [--socket <path>]`，通过 `0600` Unix socket 提供 `ping` 与 `http_mcp` 操作。
- 新增配置键 `broker_socket` / 环境变量 `OKRON_BROKER_SOCKET`；设置后 Hub 的 HTTP MCP 会话经 Broker 转发，Broker 负责读取 secrets、注入 `Authorization`/自定义头、按需刷新 OAuth 令牌。
- Broker 只允许访问 `mcp` 注册表中已配置的 HTTP(S) 上游；仅转发白名单协议头，丢弃客户端自带的 `Authorization` 等凭据头；校验同 UID、单实例锁、32 路并发上限、0600 socket、非 socket 路径拒绝删除；仅写 `kind=broker` 元数据审计。
- 未配置 `broker_socket` 时保持 Hub 直接读取凭据的兼容路径；配置后 Broker 不可达则 fail-closed。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `mcp-hub`：HTTP MCP 凭据可由本地 Broker 持有并注入，Hub/客户端不读取原始凭据。
- `cli-and-service`：新增 Broker 命令与 `broker_socket` 配置。

## Impact

- 未启用 Broker 时行为与现有凭据路径兼容；启用后 HTTP MCP 增加一次本机 Unix socket 代理，stdio 上游不受影响。
- 同 UID 策略边界不变：Broker 不是系统级沙箱，同 UID 进程仍可读取 secrets 或改写注册表；文档与 `SECURITY.md` 已明确限制与后续沙箱规划。
