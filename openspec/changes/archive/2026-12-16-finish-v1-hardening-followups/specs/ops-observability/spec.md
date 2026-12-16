# ops-observability Delta

## ADDED Requirements

### Requirement: 有界异步告警队列

告警钩子 MUST 通过有界后台队列（上限 64）异步执行，等待超时 10s；排满时 MUST 丢弃最旧待处理任务而不阻塞主流程；CLI 命令结束前 MUST 在有限时间内 flush 已排队钩子。

#### Scenario: 告警不阻塞门控主路径

- **WHEN** 一次门控执行触发告警且 `alert_command` 较慢
- **THEN** 门控判定与状态写盘不等待钩子进程结束，CLI 退出前最多等待 12s flush

### Requirement: 指标加载只读

`okron metrics` MUST 以只读方式加载任务定义，MUST NOT 因损坏定义写缺陷文件或触发告警钩子。

#### Scenario: 损坏任务不影响 metrics

- **WHEN** `$OKRON_HOME/jobs` 中存在损坏 JSON 且用户执行 `okron metrics`
- **THEN** 命令正常输出其余指标且不新增日志告警
