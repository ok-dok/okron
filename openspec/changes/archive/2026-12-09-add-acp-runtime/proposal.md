# Proposal

## Why

当前 okron 的 Agent harness 是命令行模板：`claude -p`、`codex exec`、`hermes chat -q`，由 `agents.spawn()` 用一次 `Popen` + `communicate()` 执行。这个模型适合“跑完就退出”，但没有会话、取消、权限请求与结构化事件，无法支撑后续 webhook 事件的打断/合并。

ACP（Agent Client Protocol）把 Agent 抽象成常驻的 JSON-RPC 对端：`initialize`、`session/new`、`session/prompt`、`session/cancel`、`session/update`、`session/request_permission`。它已经在 `dingbot` / `astrabot` 的 ACP 运行时中验证过，也能覆盖 Hermes、Qoder 等支持 ACP 的 Agent。

因此本变更把 ACP 提升为 okron 的一等执行协议，CLI 保留为兼容协议：

- ACP：有会话、可取消、可接收结构化事件、可应答权限请求；
- CLI：只支持一次性执行，作为不支持 ACP 的 Agent/任意本地命令的兜底；
- 不把 ACP 设为唯一协议，也不引入 `acpx` 这类再包装一层 CLI 的方案。

## What Changes

- **Agent 定义新增 `protocol`**：`acp` 或 `cli`，缺省 `cli`，存量 agent 不需要迁移。
- **新增 `okron.acp` 纯协议模块**：JSON-RPC over stdio、子进程生命周期、ACP 会话与 turn 句柄；不依赖 job/webhook。
- **新增 `okron.runtime` 业务桥接**：`AcpProvider` / `AcpSession` / `Turn`，统一被 `agents.spawn()` 调用。
- **ACP 权限策略**：`permission_policy` 支持 `read`（默认）、`write`、`bypass`；`permission_mode` 透传 `session/set_mode`，支持 Provider 的 `bypassPermissions` 等模式。
- **定时任务使用 ephemeral ACP**：`okron tick` 每次启动 Provider、建立 session、执行一次 prompt、关闭；不引入常驻调度器。
- **为 webhook 常驻会话留出接口**：`AcpSession.cancel()` 与同一 session 再次 `prompt()` 已可用；`webhook serve` 的 resident 模式在后续变更接入，本变更不实现 webhook。
- **CLI 兼容不变**：`claude`、`codex`、`hermes`、`echo` 等现有 preset 与命令模板继续可用；新增 `hermes-acp`、`qoder-acp` preset 作为 ACP 示例。
- **文档与规格**：更新 `agent-harness`，新增 `acp-runtime`，在 README 记录协议选择与权限边界。

## Capabilities

### New Capabilities

- `acp-runtime`: ACP 协议客户端、会话/turn 生命周期、取消、权限请求、进程回收与错误映射。

### Modified Capabilities

- `agent-harness`: harness 增加 `protocol` 选择；ACP 不再要求 `{{prompt}}` 命令模板，改为 `session/prompt` 投递。
- `job-scheduling`: run record 记录 `protocol`、`session_id`、`stop_reason`；定时任务使用 ephemeral ACP，不改变 `tick` 无常驻的约束。

## Impact

- **代码**：新增 `src/okron/acp/` 与 `src/okron/runtime.py`；修改 `agents.py`、`jobs.py`、`cli.py`。
- **依赖**：仅 Python 标准库（`subprocess`、`threading`、`json`、`concurrent.futures`），不引入 ACP 第三方包。
- **兼容性**：`protocol` 缺省 `cli`；现有 agent 定义、job 定义、run record 读取路径不变；新增字段为向后兼容的可选字段。
- **安全边界**：ACP 权限请求默认按 `read` 策略拒绝写操作；`bypass` 必须显式配置。ACP 客户端不读取或写入宿主机文件，`clientCapabilities.fs` 为 false。
- **非目标**：本变更不实现 webhook ingress、事件队列、跨事件合并；这些依赖本变更提供的 resident session 接口，在 `add-webhook-trigger` 中实现。