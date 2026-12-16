# acp-runtime Delta

## ADDED Requirements

### Requirement: 兼容矩阵与安全边界文档化

项目 MUST 明确列出已验证的 ACP/CLI Provider 兼容矩阵，并 MUST 在文档中声明当前权限白名单与审计为同 UID 策略边界而非系统级沙箱；不合作 Provider 或门控脚本可绕过该边界，需要额外沙箱/凭据 Broker 时应作为独立能力建设。

#### Scenario: 文档边界声明

- **WHEN** 用户阅读 `docs/acp.md` 或 README
- **THEN** 可看到 Provider 验证矩阵与同 UID 安全边界说明
