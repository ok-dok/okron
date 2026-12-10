# Design

## Context

okron 现有 harness 是“命令模板 + 一次性子进程”。它足够通用，但无法表达 ACP 的会话、取消和权限语义。`dingbot` / `astrabot` 已经验证了内嵌 ACP JSON-RPC 客户端（stdio、行分隔 JSON-RPC 2.0）的可行性；`crawfish` 使用的 `acpx` 仍然是一次性 CLI 包装，拿不到 `session/cancel` 和权限请求的控制面，因此不作为本变更的基础。

约束：

- `tick` 仍然由外部 cron 驱动，执行完退出；不引入常驻调度器。
- 不把 ACP 设为唯一协议；CLI 必须继续可用。
- 默认安全：ACP 权限请求默认只允许读操作。
- 测试必须打真实子进程（fake ACP server），不能只 mock 内部函数。

## Goals / Non-Goals

**Goals:**

- 让 `okron agent add --protocol acp` 能注册并在 `tick` 中执行 ACP Agent。
- 提供可复用的 `AcpSession` / `Turn`，支持 `prompt()`、`cancel()`、同 session 再次 `prompt()`，为 webhook resident 模式留接口。
- 默认 `read` 权限策略；支持 `write` 与 `bypass`，并透传 `session/set_mode`。
- 保持 CLI harness 行为和存量测试不变。

**Non-Goals:**

- 不实现 webhook ingress、SQLite 事件队列、事件去重、打断/合并调度；这些属于 `add-webhook-trigger`。
- 不实现 ACP 的 `session/load`、远程 transport、MCP server 注入；`session/new` 的 `mcpServers` 先固定为空。
- 不把 `acpx` 作为运行时依赖。
- 不做强隔离；ACP 的权限策略是客户端策略边界，不是沙箱。

## Decisions

### D1. ACP 一等公民，CLI 兼容

`agents` 定义新增 `protocol` 字段：

- `cli`（缺省）：沿用现有命令模板、`prompt_mode`、超时与进程组回收；
- `acp`：`command + args` 只作为 ACP Provider 启动命令，提示词通过 `session/prompt` 发送。

不把 ACP 设为唯一协议，原因：

- 任意本地命令、测试用 `echo`、没有稳定 ACP adapter 的 Agent 仍需要 CLI；
- 现有 job/agent 定义不需要迁移；
- `astrabot` 的产品原则也明确“不要把 ACP 当作全部 Provider 的强制前提”。

### D2. 协议层与业务层分离

```text
src/okron/acp/         纯协议 SDK：JSON-RPC、进程、会话、turn
src/okron/runtime.py   业务桥接：把 ACP 结果映射成 run 结果
src/okron/agents.py    注册表与 spawn 分派
```

`okron.acp` 不 import `jobs`、`webhook`、`gate`，可以被其他项目复用。`okron.runtime` 只依赖 `okron.acp`，不把 ACP 细节泄漏到 job 调度。

### D3. ACP 会话的打断语义

ACP 的一个 `sessionId` 同时只有一个 `session/prompt` turn。所谓“插话”不是并发写第二条 prompt，而是：

```text
session/cancel {sessionId}
→ 当前 session/prompt 以 cancelled 结束
→ 同一 sessionId 再发 session/prompt（新事件）
```

本变更只实现并测试这个原语（`Turn.cancel()` + 同 session `prompt()`）；webhook 协调器在后续变更中决定何时调用它。

### D4. 权限策略默认 read

`permission_policy`：

| 值 | 行为 |
|---|---|
| `read`（默认） | 仅允许 `read` / `search` / `think` / `fetch` 类工具；写、删、移动、执行一律拒绝 |
| `write` | 允许读与已知写工具（`edit` / `delete` / `move` / `execute`） |
| `bypass` | 允许任何 allow 选项 |

`permission_mode` 单独透传 `session/set_mode`，用于 Provider 的 `bypassPermissions` / `acceptEdits` 等模式；它是 Provider 行为，不代替客户端策略。显式使用 `bypassPermissions` 的部署必须在文档中说明风险。

### D5. tick 使用 ephemeral ACP

`okron tick` 每次执行：

```text
启动 provider 进程 → initialize → session/new → session/prompt → 关闭进程
```

不常驻、不跨 run 复用 session。这样保持现有 cron 架构；webhook 的 resident provider 与持久 session 在后续变更中由 `serve` 持有。

### D6. 用 fake ACP server 测试协议

测试 fixture 是一个真实的 Python 子进程，处理：

- `initialize` / `session/new` / `session/prompt`；
- `session/update` 的 message、thought、tool_call；
- `session/request_permission` 的 allow/deny；
- `session/cancel` 的取消终态。

测试不 mock JSON-RPC 客户端内部函数；只有真实读写管道才能暴露 framing、id 冲突、取消时序和进程回收问题。

### D7. 错误映射

| ACP 情况 | run status | exit |
|---|---|---|
| `end_turn` | `ok` | 0 |
| `max_tokens` / `max_turn_requests` / `refusal` | `error` | 1 |
| `cancelled`（非超时） | `error` | 1 |
| `session/prompt` 超时 | `timeout` | 124 |
| 进程退出 / 协议错误 | `error` | 1 |

run record 额外写入 `protocol`、`session_id`、`stop_reason`。

## Risks / Trade-offs

- **ACP Provider 启动慢**：ephemeral 模式每次 run 启动一次 Provider，和现有 CLI 每次启动一次进程的成本同量级；如果实际明显更慢，再评估 resident 复用。
- **取消是协作式的**：`session/cancel` 不保证立即终止；测试覆盖取消终态，超时由上层回收进程组。
- **权限策略依赖 Provider 的 tool kind**：不同 Provider 的 `toolCall.kind` 可能缺失；缺失时按标题启发式判断，无法判断即拒绝（`bypass` 除外）。
- **session 不跨进程恢复**：Provider 重启后 session 失效；run record 标记失败，不假装可恢复。
- **默认 read 可能让 coding agent 无法改文件**：这是有意的安全默认；需要写的 job 显式设置 `permission_policy=write` 或 `permission_mode=bypassPermissions`。

## Migration Plan

1. 新增 `protocol` 字段，缺省 `cli`；存量定义不变。
2. 新增 ACP 模块、runtime 与 fake server 测试；`tick` 对 `protocol=acp` 走 ACP。
3. CLI 增加 `--protocol`、`--permission-mode`、`--permission-policy` 与 ACP preset。
4. 更新 README/CHANGELOG；`openspec validate --strict` 与 `pytest` 全绿。
5. 回滚：删除 ACP agent 或把 `protocol` 改回 `cli`；CLI 路径未改变。

## Open Questions

- `session/new` 的 `mcpServers` 是否应接入 okron hub；本期固定为空，等 webhook 变更后评估。
- ACP Provider 的 `session/load` 是否可用于 serve 重启恢复；本期不依赖。