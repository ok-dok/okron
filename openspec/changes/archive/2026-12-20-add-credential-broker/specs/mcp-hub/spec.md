## MODIFIED Requirements

### Requirement: 凭据只由 hub 持有

上游需要的凭据 MUST 只存储在 `$OKRON_HOME/secrets/`（权限 `0600`），且不得出现在导出的配置、任务定义、run record 或审计日志中。未配置 `broker_socket` 时，hub MUST 在每次 `mcp serve` 启动、建立上游连接时重新读取 secrets 文件，不在其它位置缓存，也不依赖宿主 Agent 的凭据库。配置 `broker_socket`（或 `OKRON_BROKER_SOCKET`）时，hub MUST 把所有 HTTP MCP 请求交给该 Unix socket 上的 Broker 转发，由 Broker 读取 secrets/OAuth 缓存并注入凭据及刷新令牌；hub 与客户端 MUST NOT 读取或接收原始凭据，且 Broker 不可达时 HTTP 上游 MUST fail-closed。Broker MUST 只允许访问 `mcp` 注册表中已配置的 HTTP(S) 上游，仅转发协议白名单请求头并丢弃客户端传入的凭据头，仅记录 `kind=broker` 元数据审计，socket 权限 `0600`、校验同 UID、限制单实例与并发连接数。

#### Scenario: Agent 侧没有凭据

- **WHEN** Agent 通过 hub 调用需要 OAuth 的上游工具
- **THEN** Agent 的配置与环境变量中不存在该凭据
- **AND** 调用由 hub 完成，Agent 只看到工具结果

#### Scenario: 更新凭据

- **WHEN** 用户替换了 secrets 文件里的 token
- **THEN** 下一次启动 hub 时使用新值，注册定义无需改动
- **AND** 旧值不再出现在新的连接参数中

#### Scenario: Broker 注入凭据且不暴露给客户端

- **WHEN** 配置 `broker_socket` 后 hub 调用使用 secrets 或 OAuth 的 HTTP MCP 上游
- **THEN** 上游收到 Broker 注入的授权头与凭据
- **AND** hub/客户端只能看到工具结果，客户端自带的 `Authorization` 头被忽略
- **AND** 过期 OAuth 令牌由 Broker 刷新并写回缓存

#### Scenario: Broker 不可达时 fail-closed

- **WHEN** 配置了 `broker_socket` 但 Broker 未运行或 socket 不可连接
- **THEN** HTTP MCP 连接失败并返回明确错误
- **AND** hub 不得回退为直接读取 secrets 发起请求
