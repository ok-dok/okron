# cli-and-service Delta

## ADDED Requirements

### Requirement: Doctor 版本与服务单元信息

`okron doctor` MUST 显示本机已安装 Provider 的版本（无法获取时回退 ok）并报告 systemd/launchd 在用户级与系统级目录中的服务单元安装状态。

#### Scenario: 显示 Provider 版本

- **WHEN** 本机存在 `hermes` / `opencode` 等可执行文件且执行 `okron doctor`
- **THEN** `agents  : providers` 行包含对应版本字符串或 `ok`，不存在的标记 `missing`
