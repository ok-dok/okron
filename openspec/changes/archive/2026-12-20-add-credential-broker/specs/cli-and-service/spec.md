## ADDED Requirements

### Requirement: 本地凭据 Broker 命令与配置

CLI MUST 提供 `okron broker serve [--socket <path>]` 启动本地凭据 Broker，提供 `okron broker status [--socket <path>]` 探测连通性与版本。配置 MUST 支持 `okron config set|unset broker_socket`（值非空且不超过 4096 字节）及环境变量 `OKRON_BROKER_SOCKET`，默认 socket 路径为 `$OKRON_HOME/run/broker.sock`。同一 `$OKRON_HOME` MUST 只允许一个 Broker 实例；socket 权限 MUST 为 `0600`；路径已存在但不是 socket 时 MUST 拒绝启动且不得删除该文件。

#### Scenario: 启动并探测 Broker

- **WHEN** 用户执行 `okron broker serve` 后执行 `okron broker status`
- **THEN** `status` 输出 `ok: true` 与 Broker 版本
- **AND** socket 文件权限为 `0600`

#### Scenario: 拒绝重复实例与非 socket 路径

- **WHEN** 同一 home 已运行 Broker 时再次启动，或 `--socket` 指向普通文件
- **THEN** 启动失败并返回明确错误
- **AND** 已运行实例不受影响，普通文件保持原样
