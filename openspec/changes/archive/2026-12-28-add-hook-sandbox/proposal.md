## Why

门控沙箱已经限制了门控脚本对 secrets 与定义的访问，但 `alert_command`、`notify_command`、`sampling_command` 仍由 `/bin/sh -c` 无沙箱执行，可读取 `$OKRON_HOME/secrets` 或改写任务/MCP 定义。需要把这些本地钩子也纳入同一可选系统沙箱边界，并在 doctor/metrics/status 中可观测。

## What Changes

- 新增配置 `hook_sandbox`（`off` 默认 / `auto` / `sandbox-exec` / `bwrap`，环境变量 `OKRON_HOOK_SANDBOX` 可覆盖），与 `gate_sandbox` 相同的文件边界：禁读 `secrets/`、禁写 `jobs/` `gates/` `mcp/` `config.json`，仅允许写 `state/`、`locks/`、`run/`、`log.jsonl` 与临时目录，保留网络与子进程。
- `core::run_hook_command`（alert_command）、`jobs::notify`（notify_command）与 `hub::run_command_input`（sampling_command）改经 `sandbox::hook_command` 构造命令；配置非法或后端不可用时 fail-closed，记录 `kind=sandbox, action=hook_failed` 审计；notify 仍按 3 次重试后触发 `notify_failed`。
- `okron sandbox status` 顶层保留 gate 字段并新增 `hook` 对象；doctor `sandbox` 行展示 gate 与 hook 状态（gate 默认格式保持兼容）；metrics 新增 `okron_hook_sandbox_active|available|configured`。
- 新增 `tests/hook_sandbox.rs` 覆盖配置校验、status/doctor/metrics、notify/alert/sampling 三类钩子在沙箱内禁读 secrets/禁写定义且 state 可写、后端缺失 fail-closed；更新 README/install/SECURITY/CHANGELOG。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `cli-and-service`：`hook_sandbox` 配置与钩子命令沙箱执行。
- `ops-observability`：hook 沙箱的 status/doctor/metrics 可观测性。

## Impact

默认 `hook_sandbox=off` 行为不变；启用后 alert/notify/sampling 只能写允许目录（例如 `cat >> ~/okron-alerts.jsonl` 需改为写 `$OKRON_HOME/state/` 或临时目录），后端不可用时钩子 fail-closed。
