## ADDED Requirements

### Requirement: 门控脚本可选系统沙箱

系统 MUST 支持配置 `gate_sandbox=off|auto|sandbox-exec|bwrap`（默认 `off`，环境变量 `OKRON_GATE_SANDBOX` 可覆盖）。当配置为非 `off` 时，每次门控脚本执行 MUST 在对应系统沙箱内运行：macOS 使用 `sandbox-exec`，Linux 使用 `bwrap`。沙箱 MUST 禁止门控读取 `$OKRON_HOME/secrets`，MUST 禁止门控改写 `$OKRON_HOME` 下的任务/门控/MCP/Agent 定义与配置文件，MUST 仅允许写 `state/`、`locks/`、`run/`、`log.jsonl`（及轮转副本）与临时目录；网络与子进程 MUST 保持可用，门控协议与 `GATE_*` 环境变量 MUST 不变。配置值非法或所需后端不可用时，门控执行 MUST fail-closed（返回明确沙箱错误且 MUST NOT 执行脚本）。

#### Scenario: 沙箱阻止读取 secrets 与改写定义

- **WHEN** `gate_sandbox=auto` 且后端可用时执行门控脚本
- **THEN** 脚本读取 `$OKRON_HOME/secrets/*` 失败且内容不出现在输出中
- **AND** 脚本写入 `$OKRON_HOME/jobs/*` 失败
- **AND** 脚本仍可写入 `GATE_STATE` 指向的 `$OKRON_HOME/state`

#### Scenario: 沙箱内允许 okron call 与内置模板

- **WHEN** `gate_sandbox=auto` 且后端可用时运行内置 `basic` 模板或调用 `okron call` 的门控
- **THEN** 子进程与网络可用，`okron call` 能正常写审计日志/锁并返回工具结果

#### Scenario: 后端不可用时失败关闭

- **WHEN** 配置了不可用的沙箱后端执行门控
- **THEN** 门控返回 `sandbox error` 且脚本不产生任何副作用
