# cli-and-service Specification

## Purpose
TBD - created by archiving change rewrite-rust-cli-and-service. Update Purpose after archive.
## Requirements
### Requirement: 清晰的命令帮助与安装期命令补全

`okron -h` 与 `--help` MUST 清晰说明工具的核心用途（先运行零 token 门控判定，有活再唤起 Agent）、各子命令职责与典型示例。系统 MUST 提供 `okron completions` 生成并安装 `bash`、`zsh`、`fish` 补全脚本。

#### Scenario: 查看顶层帮助说明

- **WHEN** 用户执行 `okron -h` 或 `okron --help`
- **THEN** 输出包含清晰的用途简介、完整子命令说明及快速使用示例

#### Scenario: 生成并安装 Shell 补全

- **WHEN** 用户执行 `okron completions zsh` 或 `okron completions --install --shell zsh`
- **THEN** 生成合法的补全脚本并写入指定或默认的用户补全目录

### Requirement: 系统服务自启与生命周期管理

系统 MUST 提供 `okron service` 子命令，支持 `enable`、`disable`、`start`、`stop`、`restart`、`status` 操作，按目标（`all`、`tick`、`webhook`）生成并管理 Linux `systemd` 单元（含 `okron-tick.timer` 与 `okron-webhook.service`）及 macOS `launchd` 配置。

#### Scenario: 启用并管理 systemd 服务

- **WHEN** 用户执行 `okron service enable --target all` 及 `okron service start / restart / stop / status`
- **THEN** 系统使用当前 `okron` 绝对路径与 `$OKRON_HOME` 生成规范的单元文件，并调用对应服务管理器完成自启注册与生命周期控制

