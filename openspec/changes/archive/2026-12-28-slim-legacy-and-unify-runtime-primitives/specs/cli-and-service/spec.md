## ADDED Requirements

### Requirement: 单一命名空间契约

系统 MUST 仅使用 `OKRON_*` 环境变量、`~/.okron` 默认状态目录与 `okron` 命令入口。系统 MUST NOT 再读取 `OKCRON_*` / `OKDO_*` 环境变量、回退 `~/.okcron` / `~/.okdokit` 目录、向子进程多倍注入历史别名，或在 `scripts/install.sh` 中创建 `okcron` 软链（安装脚本可移除指向 `okron` 的陈旧软链，且严禁触碰 `okdo`）。

#### Scenario: 忽略历史环境变量与目录

- **WHEN** 用户仅设置 `OKCRON_HOME` / `OKDO_HOME` 或仅存在 `~/.okcron` / `~/.okdokit` 而未设置 `OKRON_HOME`
- **THEN** `okron doctor` 忽略历史别名并指向 `$HOME/.okron`
- **AND** 门控与 Agent 子进程仅接收 `OKRON_JOB` 与 `OKRON_RUN_ID`
