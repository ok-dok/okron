## MODIFIED Requirements

### Requirement: 本地凭据 Broker 命令与配置

CLI MUST 提供 `okron broker serve [--socket <path>]` 启动本地凭据 Broker，提供 `okron broker status [--socket <path>]` 探测连通性与版本。配置 MUST 支持 `okron config set|unset broker_socket`（值非空且不超过 4096 字节）及环境变量 `OKRON_BROKER_SOCKET`，默认 socket 路径为 `$OKRON_HOME/run/broker.sock`。同一 `$OKRON_HOME` MUST 只允许一个 Broker 实例；socket 权限 MUST 为 `0600`；路径已存在但不是 socket 时 MUST 拒绝启动且不得删除该文件。

Broker MUST 支持 `http_mcp` 与 `stdio_mcp` 两类上游代理操作：启用 `broker_socket` 时，客户端 `McpSession` MUST 将 `stdio` 与 `http` 上游均路由至 Broker；Broker 的 `stdio_mcp` 池 MUST 按 `(spec, merged_secrets.env)` 指纹复用与热轮转常驻子进程、施加整请求超时 deadline（覆盖槽位锁等待与 RPC 调用）、在断线重连后重新刷新并校验工具只读性、在收到 `SIGTERM`/`SIGINT` 退出时排空并回收全部常驻子进程组，且 MUST 直接启动上游而不得递归回调自身。

#### Scenario: 启动并探测 Broker

- **WHEN** 用户执行 `okron broker serve` 后执行 `okron broker status`
- **THEN** `status` 输出 `ok: true` 与 Broker 版本
- **AND** socket 文件权限为 `0600`

#### Scenario: 拒绝重复实例与非 socket 路径

- **WHEN** 同一 home 已运行 Broker 时再次启动，或 `--socket` 指向普通文件
- **THEN** 启动失败并返回明确错误
- **AND** 已运行实例不受影响，普通文件保持原样

#### Scenario: Broker 纳管 stdio MCP 热轮转与停机回收

- **WHEN** 启用 `broker_socket` 后通过 `okron call` 调用携带 secrets 的 `stdio` 上游，随后修改 secrets 文件并最终向 Broker 发送 `SIGTERM`
- **THEN** 首次调用成功且客户端未读取原始 secrets；更新 secrets 后自动轮转子进程使用新值
- **AND** Broker 退出后其纳管的全部上游子进程组已被回收
