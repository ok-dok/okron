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
  --permission-policy auto \
  --allow-tool apply_patch \
  --allow-command 'git *' \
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
  "permission_policy": "auto",
  "permission_allow": ["tool:apply_patch", "command:git *"],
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
| `write` | 读类 + `edit` / `delete` / `move` / `execute` / `switch_mode`；配置白名单后，写类必须命中白名单 |
| `auto` | 读类 + 白名单命中的工具/命令；自动审批，不询问 |
| `bypass` | 批准任何 Provider 提供的 allow 选项 |

`auto` 不是“全部放行”：没有白名单时等同 `read`；要开放写操作，必须显式
在 `permission_allow` 中列出工具或命令。`write` 配置白名单后同样会收窄写操作，
不会因为 kind 是 `edit` 就无条件放行。

### 白名单

`permission_allow` 是一个 glob 白名单，条目可以是：

| 条目 | 匹配对象 | 示例 |
|---|---|---|
| `kind:<glob>` | ACP `toolCall.kind` | `kind:execute`、`kind:edit` |
| `tool:<glob>` | 工具标题/名字 | `tool:apply_patch`、`tool:*patch*` |
| `command:<glob>` | 命令字段 | `command:git *`、`command:npm test` |
| 裸条目 | kind 或工具标题/名字 | `apply_patch`、`execute` |
| `*` | 全部 | 只有明确信任时才用 |

命令字段优先读取 `toolCall.rawInput.command` / `cmd` / `shellCommand` /
`argv`；如果 Provider 没有提供，则尝试从标题中的
`Run command: ...` 部分提取。命令匹配默认区分大小写，kind/工具名匹配忽略
大小写。

白名单只对 `auto` 和 `write` 生效；`permission_policy=read` 或 `bypass` 时
配置非空白名单会在注册/加载时被拒绝，避免产生“以为被限制了”的假象。

每次权限决策会在输出摘要里带规则来源，例如：

```text
[permission] execute allowed via auto:command:git *
[permission] edit denied
```

`permission_mode` 是另一层：它通过 `session/set_mode` 交给 Provider。Provider
可能使用 `default` / `acceptEdits` / `bypassPermissions` / `plan` 等名字，具体
由 Provider 决定；okron 设置失败时继续用默认模式，客户端权限策略仍然生效。

如果 Provider 的 `toolCall.kind` 缺失，okron 会按标题中的读动词保守判断；
`write` 还会按写动词判断；`auto` 只按读动词或白名单判断。完全无法判断时，
`read` / `write` / `auto` 都拒绝，只有 `bypass` 可以放行。

> 这是**客户端策略边界，不是沙箱**。Provider 本身仍以启动它的用户权限运行；
> 需要强隔离时使用独立 UID、容器或平台级隔离。

策略只在 Provider 主动发起 `session/request_permission` 时生效。实测 Hermes ACP
执行 `terminal` 工具时**不发**权限请求，直接完成并返回 `tool` 事件，因此 `auto`
白名单既不会被命中、也无法阻断该操作。要约束这类 Provider，需要同时设置
Provider 侧审批（`permission_mode`，例如 `default` / `acceptEdits`），或改用默认
会询问的 Provider。okron 不猜测 Provider 行为，也不会把“未收到请求”当成“已批准”。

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