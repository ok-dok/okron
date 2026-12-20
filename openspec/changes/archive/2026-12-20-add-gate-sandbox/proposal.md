## Why

门控脚本是半可信本地代码，默认与 `okron` 同 UID 运行，能直接读取 `$OKRON_HOME/secrets` 并改写任务/门控/MCP 定义与配置。凭据 Broker 已把 HTTP MCP 凭据从 Hub 客户端移出，但仍需要为门控进程提供可选的操作系统级文件访问边界，与 Broker 组合形成 P0 安全加固。

## What Changes

- 新增配置 `gate_sandbox`（`off` 默认 / `auto` / `sandbox-exec` / `bwrap`，环境变量 `OKRON_GATE_SANDBOX` 可覆盖）与 `okron sandbox status`。
- 启用后 `run_gate_script` 通过 macOS `sandbox-exec` 或 Linux `bwrap` 包裹门控脚本：禁止读取 `$OKRON_HOME/secrets`、禁止写 `jobs/` `gates/` `mcp/` `config.json` 等定义与配置，仅允许写 `state/`、`locks/`、`run/`、`log.jsonl`（及轮转文件）与临时目录；保留网络与子进程，不改变门控协议。
- 所配置后端不可用或值非法时必须 fail-closed，不得静默回退为无沙箱执行。
- 保持 `gate_sandbox=off` 默认行为不变；文档与 SECURITY 明确沙箱仅覆盖门控进程、不隔离 Agent/上游/Broker，且门控内经 `okron call` 使用 HTTP MCP 凭据需配合 Broker。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `gate-protocol`：门控脚本支持可选操作系统沙箱及失败关闭语义。
- `cli-and-service`：新增 `gate_sandbox` 配置与 `okron sandbox status` 命令。

## Impact

- 默认关闭，不影响现有门控。
- 启用沙箱后门控无法直接读取 secrets；stdin/stdout GATE/1 协议、环境变量与 `okron call` 调用保持兼容，`okron call` 写审计日志/locks 所需路径已放行。
