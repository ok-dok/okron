# ACP 接入

okron 的 ACP 运行时是一个内嵌的 JSON-RPC 客户端，不依赖 `acpx` 之类的 CLI
包装。CLI 路径仍然保留，给任意本地命令和没有稳定 ACP adapter 的 Agent 使用。

## 协议流程

```text
okron                         ACP Provider（hermes acp / qodercli --acp …）
  │  initialize                  │
  │ ───────────────────────────▶ │
  │ ◀─────────────────────────── │  protocolVersion / agentCapabilities
  │  session/new {cwd, mcpServers:[]}
  │ ───────────────────────────▶ │
  │ ◀─────────────────────────── │  sessionId
  │  (optional) session/set_mode │
  │ ───────────────────────────▶ │
  │  session/prompt              │
  │ ───────────────────────────▶ │
  │ ◀── session/update (message/thought/tool_call)
  │ ◀── session/request_permission（带 JSON-RPC id）
  │ ─── selected / cancelled ──▶ │
  │ ◀─────────────────────────── │  {stopReason}
  │  session/cancel（需要打断时）│
  │ ───────────────────────────▶ │
```

一个 `sessionId` 同时只有一个 `session/prompt`。取消后可以在**同一个**
`sessionId` 再发一次 `session/prompt`；这就是后续 webhook `after_agent=replace`
的底层原语，okron 不自己发明并发插话协议。

## 注册

```bash
# 内置 preset
okron agent add hermes-acp --preset hermes-acp

# 自定义 ACP Provider
okron agent add my-acp \
  --protocol acp \
  --command qodercli \
  --args=--acp \
  --args=--some-provider-flag \
  --permission-policy read \
  --timeout 1800

okron agent test my-acp
okron agent test my-acp --exec --prompt "回复 OK"
```

生成的定义形如：

```json
{
  "name": "my-acp",
  "protocol": "acp",
  "command": "qodercli",
  "args": ["--acp", "--some-provider-flag"],
  "permission_policy": "read",
  "permission_mode": null,
  "timeout_s": 1800,
  "env": {},
  "cwd": null
}
```

ACP 的提示词**不进入 argv**；`--args` 中出现 `{{prompt}}` 会在注册时被拒绝。
启动参数仍可展开 `{{job}}` / `{{run_id}}` / `{{mcp_config}}` / `{{gate_context}}`。

## 权限

| 策略 | 客户端行为 |
|---|---|
| `read`（默认） | 只批准 `read` / `search` / `think` / `fetch`；其余拒绝 |
| `write` | 读类 + `edit` / `delete` / `move` / `execute` / `switch_mode` |
| `bypass` | 批准任何 Provider 提供的 allow 选项 |

每次权限决策会在输出摘要里带结果，例如：

```text
[permission] execute allowed
[permission] edit denied
```

`permission_mode` 是另一层：它通过 `session/set_mode` 交给 Provider。Provider
可能使用 `default` / `acceptEdits` / `bypassPermissions` / `plan` 等名字，具体
由 Provider 决定；okron 设置失败时继续用默认模式，客户端权限策略仍然生效。

如果 Provider 的 `toolCall.kind` 缺失，okron 会按标题中的读动词保守判断；
`write` 还会按写动词判断。完全无法判断时，`read` / `write` 都拒绝，只有
`bypass` 可以放行。

> 这是**客户端策略边界，不是沙箱**。Provider 本身仍以启动它的用户权限运行；
> 需要强隔离时使用独立 UID、容器或平台级隔离。

## 结果与超时

- `stopReason=end_turn` → `status=ok`，退出码 `0`；
- `max_tokens` / `max_turn_requests` / `refusal` / `cancelled` → `status=error`；
- prompt 超时 → `status=timeout`，退出码 `124`，并回收整个 Provider 进程组；
- run record 写入 `protocol`、`session_id`、`stop_reason`。

`tick` 采用 ephemeral 模式：每个 run 启动、握手、执行、关闭，不引入常驻调度器。
`AcpProvider` / `AcpSession` / `Turn` 已经支持在同一进程内复用 session 与
`cancel()`；后续 `webhook serve` 的 resident 模式直接复用这些接口。

## 当前边界

- `session/new` 的 `mcpServers` 固定为空，尚未接入 okron MCP hub；
- 不做 `session/load` / 断线恢复；
- 不把宿主文件系统能力声明给 Provider（`clientCapabilities.fs` 为 false）；
- 测试使用 `tests/fixtures/fake_acp.py` 真实子进程，覆盖 framing、权限、取消与超时。