# agent-harness Delta

## ADDED Requirements

### Requirement: 门控模板库

项目 MUST 提供至少 3 个内置门控模板（通用命令、Git 变更、HTTP JSON 变化），模板 MUST 遵循 GATE/1 协议并在无变化时输出 skip。

#### Scenario: 模板符合门控协议

- **WHEN** 使用 `okron gate init git-changes` 生成模板并执行 `okron check <name>`
- **THEN** 模板可运行并输出 `run` 或 `skip` 裁决
