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
# 内置 preset（按需挂载本机 MCP Hub 只读或完整工具面）
okron agent add hermes-acp --preset hermes-acp --mcp-hub gate
okron agent add opencode-acp --preset opencode-acp --mcp-hub gate

# 自定义 ACP Provider
okron agent add my-acp \
  --protocol acp \
  --command qodercli \
  --args=--acp \
  --args=--some-provider-flag \
  --permission-policy auto \
  --allow-tool apply_patch \
  --allow-command 'git *' \
  --mcp-hub agent \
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
  "mcp_hub": "agent",
  "timeout_s": 1800,
  "env": {},
  "cwd": null
}
```

ACP 的提示词**不进入 argv**；`--args` 中出现 `{{prompt}}` 会在注册时被拒绝。
启动参数、`cwd` 与 `env` 在启动前单遍展开 `{{job}}` / `{{run_id}}` / `{{gate_context}}`，并与 run record 中的 `argv` 完全一致。
`--mcp-hub` 默认关闭（`null`）；启用时在 `session/new` 和 `session/load` 的 `mcpServers` 中仅注入本机 stdio 启动项 `okron --home <OKRON_HOME> mcp serve --profile <gate|agent>`，凭据仍留在 okron 侧。旧的 `--mcp-target` 静态配置导出已移除。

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

命令字段仅读取 `toolCall.rawInput.command` / `cmd` / `shellCommand` / `argv`（对象含 `args`/`arguments` 时自动拼接）；非空未知 `rawInput` 不得回退解析标题。`command:<glob>` **只匹配 `kind=execute` 的执行类请求**（区分大小写），不会回退匹配 `title`，并会拒绝引号外 shell 串联/重定向/扩展元字符（`; & | ` $ < > ( )`）、双引号内未转义 `$`/`` ` ``、换行/NUL 与未闭合引号。`kind:` 与 `tool:` 匹配忽略大小写。当 Provider 显式提供 `toolCall.name`（例如 OpenCode 发送 `name="write", title="apply_patch"`）时，`tool:<glob>` 与裸工具名只匹配工具名而不匹配标题，防止目标文件名绕过白名单；仅当 Provider 未提供 `toolCall.name` 时才回退匹配标题。除 `bypass` 策略外，批准选项严格限定为 `allow_once`（不会选中 `allow_always`）。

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

## 结果、超时与会话生命周期

- `stopReason=end_turn` → `status=ok`，退出码 `0`；
- `max_tokens` / `max_turn_requests` / `refusal` / `cancelled` → `status=error`，退出码 `1`；
- Provider 返回缺失 `stopReason` 的对象 → `status=error`，`stop_reason=null`（不伪造 `end_turn`）；
- Webhook `after_agent=replace` 确认取消 → `status=replaced`，退出码 `130`，`stop_reason=cancelled`，保留同一会话供新事件继续；
- 取消未获确认或服务停止打断 → `status=interrupted`，退出码 `130`，`stop_reason=null`，立即回收进程组并丢弃会话检查点；
- prompt 超时 → `status=timeout`，退出码 `124`，按初始进程组 PGID 升级 `SIGTERM` → `SIGKILL` 回收整棵子进程树；
- run record 写入 `protocol`、`session_id`、`stop_reason` 与 `session_action`（`new` / `reused` / `loaded` / `fallback`）。

执行模式分两种：

1. **`tick` / `job run`（ephemeral）**：每次执行独立启动、握手、执行并回收 Provider，不留常驻进程。
2. **`webhook serve`（resident）**：每个 Webhook 任务按「未展开每轮变化字段（`run_id`、`gate_context`）的静态 Agent 配置 + 工作目录 + Hub 配置 + 已启用 MCP 注册表摘要」计算指纹，串行复用常驻 `AcpRunner`（`session_action=reused`），并在 `$OKRON_HOME/internal/webhook/<job>.json` 记录检查点（兼容读取旧 `state/webhook/<job>.json`）。进程重启或 Provider 异常退出后，仅当 `initialize` 返回 `agentCapabilities.loadSession=true` 时调用 `session/load` 恢复（`loaded`）；不支持或加载失败时自动回退 `session/new`（`fallback`）并写审计日志，且绝不自动重放结果未知的在途提示词。加载期间回放的历史消息不会混入新一轮输出。

## 流式进度与附件

- `okron agent test <name> --exec --stream` 会在 stderr 实时输出 `session/update` 精简进度行（`[message]` / `[thought]` / `[tool]`），stdout 仍只输出最终 JSON 摘要；不加 `--stream` 行为不变。
- ACP `agent_message_chunk` 支持非文本 ContentBlock：`image` / `audio` 渲染为 `[image <mime>]` / `[audio <mime>]`，`resource_link` 渲染为 `[resource_link <name> <uri>]`，内嵌 `resource` 渲染为 `[resource <uri>]` 并附文本内容。无文本的附件块也会在输出中保留占位符。
- 附件元数据写入 ACP 结果与 run record 的 `attachments` 字段（最多 50 条去重）：包含 `type`、`mime_type`、`uri`/`name`/`title`/`description`、`text_chars`、`blob_bytes`、`size_bytes` 与 `sha256` 短指纹；**绝不保存或输出 image/audio 的 base64 `data` 与 blob 原始内容**。工具调用更新（`tool_call_update`）中的附件同样登记，并在流式进度行显示占位符。
- 流式进度行仅用于本机可观测性，不写入 run record；run record 仍保存最终 `stdout_tail`、`stderr_tail` 与 `attachments` 元数据。

## 真实 Provider 验收与边界

完整兼容矩阵与验证状态见 [providers.md](providers.md)；安全模型见 [SECURITY.md](../SECURITY.md)。

- **OpenCode v2.5.1（`opencode acp`）实测通过**：
  - 原生发起 `session/request_permission`（含 `shell`、`write`、`edit`），`--permission-policy auto` 与命令/工具白名单可直接拦截未授权命令与写文件请求；支持 `--permission-mode build|plan`；
  - `--mcp-hub gate` 注入的只读工具通过 OpenCode 的 Code Mode `execute`（`tools.okron["<server>__<tool>"]`）可正常调用，写工具在 Hub 边界被拦截；
  - 运行中 `session/cancel` 约 110ms 返回 `stopReason=cancelled`；跨进程重启后 `session/load` 约 780ms 恢复原 `sessionId`、历史上下文及 MCP Hub 绑定。
- **Hermes Agent v1.0.5（`hermes acp`，commit `e84079c`）实测通过**：
  - 冷启动网关并挂载 `okron mcp serve`；okron Hub 现在立即响应 `initialize` 并把上游发现放后台，避免 Hermes 宿主编辑期 MCP 连接超时（上游仍有 5s `connect_timeout` 硬限制，详见 `docs/upstream/hermes-acp-editor-mcp-connect-timeout.md`）；
  - `--mcp-hub gate` 注入的只读工具通过 Hermes 的 `tool_search` / `tool_call` 桥接层可正常检索和调用，写工具按预期被隐藏；
  - 同进程会话热复用、运行中 `session/cancel`、跨进程 `session/load` 恢复原 `sessionId`、历史上下文及 MCP Hub 绑定均通过真实进程测试。
- **文件系统能力**：不向 Provider 暴露客户端文件读写或终端代理（`clientCapabilities.fs` 与 `terminal` 均为 `false`）。
- **权限边界**：客户端策略只拦截 `session/request_permission`；对不发权限请求的内置工具（如 Hermes `terminal`）需结合 Provider 配置或系统级隔离。