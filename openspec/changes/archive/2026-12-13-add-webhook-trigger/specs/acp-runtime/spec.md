## ADDED Requirements

### Requirement: 执行结果与权限忠实反映请求

客户端 MUST 只为执行类请求匹配命令规则，避免将单词中的子串当作读动词。启动参数 MUST 使用展开后的值。结束原因缺失时 MUST 记录空值并报错。超时 MUST 清理同一进程组内的派生进程。

#### Scenario: 空响应

- **WHEN** Provider 返回没有 stopReason 的对象
- **THEN** 记录失败，stop_reason 为 null

### Requirement: 按能力恢复会话并接入 Hub

Webhook 任务 MUST 按任务隔离 ACP 会话。配置启用 Hub 时，新建和加载会话 MUST 传递本机 stdio Hub 定义。重启后仅在 Provider 声明支持时尝试恢复，失败时 MUST 明确记录回退，不得重放结果未知的请求。

#### Scenario: 支持重新加载

- **WHEN** 已保存会话且 Provider 声明 loadSession 能力
- **THEN** 后续事件通过 session/load 恢复该会话，使用当前 Hub 配置
