# cli-and-service Delta

## ADDED Requirements

### Requirement: 配置与运维命令

CLI MUST 提供 `okron config show|set|unset`（维护 `$OKRON_HOME/config.json` 的 `alert_command`、`runs_keep`）与 `okron metrics`（Prometheus 文本输出）；`doctor` MUST 报告告警配置、探测本机 Provider 二进制与服务单元状态。

#### Scenario: 设置并读取配置

- **WHEN** 用户执行 `okron config set runs_keep 100` 与 `okron config show`
- **THEN** 配置写入 0600 的 `$OKRON_HOME/config.json` 并在 show 中显示

### Requirement: 门控模板初始化

CLI MUST 提供 `okron gate init <template> [--name <gate>]`，将内置门控模板写入 `$OKRON_HOME/gates`；缺少模板或名称冲突时 MUST 给出明确错误或拒绝覆盖。

#### Scenario: 初始化模板

- **WHEN** 用户执行 `okron gate init http-json --name site-check`
- **THEN** 在 `$OKRON_HOME/gates/site-check.py` 生成可执行门控模板
