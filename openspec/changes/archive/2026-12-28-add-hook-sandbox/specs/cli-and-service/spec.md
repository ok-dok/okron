## ADDED Requirements

### Requirement: 钩子命令可选系统沙箱

配置 MUST 支持 `hook_sandbox`（`off` 默认 / `auto` / `sandbox-exec` / `bwrap`，别名与 `gate_sandbox` 一致，非法值拒绝；环境变量 `OKRON_HOOK_SANDBOX` 非空时覆盖），`okron config unset hook_sandbox` 可移除。`hook_sandbox` 非 `off` 时，`alert_command`、`notify_command` 与 `sampling_command` MUST 在对应系统沙箱（macOS `sandbox-exec` / Linux `bwrap`）内执行，文件边界 MUST 与门控沙箱一致：禁止读取 `$OKRON_HOME/secrets`，禁止改写 `jobs/`、`gates/`、`mcp/`、`config.json` 等定义与配置，仅允许写 `$OKRON_HOME/state`、`locks`、`run`、`log.jsonl`（及轮转副本）与临时目录；网络与子进程 MUST 保持可用。配置值非法或所需后端不可用时，钩子命令 MUST NOT 执行（fail-closed），MUST 写入 `kind=sandbox, action=hook_failed` 审计（含 hook 类型与截断错误）；notify 仍按既有 3 次重试后触发 `notify_failed`。`okron sandbox status` MUST 保留现有顶层 gate 字段并在 `hook` 对象中输出 hook 作用域的 `ok`/`setting`/`backend`/`available`/`active`（含可选 `error`）。

#### Scenario: 三类钩子均受沙箱约束

- **WHEN** 启用 `hook_sandbox=auto` 且后端可用时分别执行 `notify_command`、`alert_command`、`sampling_command`
- **THEN** 三者读取 `secrets/remote.json` 均失败、写入 `jobs/evil.json` 均失败
- **AND** 写入 `$OKRON_HOME/state/` 成功，sampling 仍能返回采样结果

#### Scenario: 后端不可用时 fail-closed

- **WHEN** `hook_sandbox` 指定不可用后端（如空 PATH 下的 `bwrap`）执行带 `notify_command` 的任务
- **THEN** notify 命令不执行且不生成其副作用文件
- **AND** 日志包含 `kind=sandbox, action=hook_failed, hook=notify`，任务最终触发 `notify_failed`

#### Scenario: 独立配置 gate 与 hook

- **WHEN** 仅配置 `hook_sandbox=auto` 而 `gate_sandbox=off`
- **THEN** `sandbox status` 顶层 `setting` 为 `off`，`hook.setting` 为 `auto` 且解析到可用后端
