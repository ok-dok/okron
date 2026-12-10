# 设计与决策

## Context

`AcpProvider` 在收到 `session/request_permission` 时，按 `permission_policy`
决定是否选择 Provider 的 allow 选项。当前策略只有读/写/全放行三档，无法表达
“自动审批，但只允许 `git status` 和 `apply_patch`”这类任务级授权。

## Goals

- 增加一个无需人工、但比 `write` 更窄的 `auto` 档。
- 允许任务作者用命令和工具白名单表达授权范围。
- 决策可审计：run 输出能看到命中哪条规则。
- 不改变默认 `read`，存量定义零迁移。

## Non-Goals

- 不做交互式审批 UI；okron 仍是无人值守调度器。
- 不解析 shell 语法或执行命令；只匹配 Provider 给出的 `toolCall` 事实。
- 不保证 Provider 一定发送权限请求；策略是客户端边界。

## D1: `auto` = 读类 + 白名单，而不是全放行

`auto` 的语义是“自动批准安全的已知操作”，不是 `bypass` 的别名：

- 读类（`read` / `search` / `think` / `fetch`）直接批准。
- 其他工具/命令只有命中 `permission_allow` 才批准。
- 白名单为空时等同 `read`。

这样 `auto` 可以在无人值守任务里使用，而不会因为 Provider 的工具名变化就
意外放行所有写操作。需要全放行时仍显式选择 `bypass`。

## D2: `write` 的白名单用于收窄，而不是扩大

`write` 不配置白名单时保持原有行为：读类 + 已知写类。配置白名单后，写类必须
命中白名单；读类仍自动放行。这样同一个字段可以表达“只允许这几个写命令”的
严格模式，而不需要新增第二套策略。

`read` 和 `bypass` 不接受非空白名单：前者本来不放开写，后者已经全放行，
允许白名单只会制造“已限制”的错觉，因此在注册/加载时直接拒绝。

## D3: 白名单语法

`permission_allow` 是字符串列表，条目使用 glob（`fnmatchcase`）：

| 前缀 | 匹配对象 |
|---|---|
| `kind:` | `toolCall.kind` |
| `tool:` | 工具标题、工具名 |
| `command:` | 命令字段；缺失时回退到标题 |
| 无前缀 | kind 或工具标题/名字 |
| `*` | 全部 |

命令提取顺序：`rawInput.command` / `cmd` / `shellCommand` / `argv`，然后是
`toolCall.command` / `cmd`，最后从标题的 `Run command: ...` 形式提取。命令匹配
区分大小写；kind 和工具名忽略大小写。

## D4: 规则进入审计输出

`Turn.record_permission` 增加 `rule`。允许时记录实际命中条目（如
`auto:command:git *`），拒绝时为空。`Turn.full_output()` 输出
`[permission] <kind> allowed via <rule>` 或 `[permission] <kind> denied`；
不把完整工具参数写进 run record。

## D5: 兼容性

- 缺少 `permission_allow` 的存量 agent 等价于空列表。
- 缺少 `permission_policy` 仍默认 `read`。
- CLI 兼容路径不读取权限策略；字段保留但不影响 CLI 执行。
- `permission_mode` 设置失败仍回退 Provider 默认模式，客户端策略继续生效。

## Risks

- Provider 的 `kind`/标题不可靠或缺失时，白名单可能无法命中；应显式配置
  `kind:` 或接受拒绝。
- `bypass` 或 `permission_mode=bypassPermissions` 可能让 Provider 根本不发
  权限请求；这是 Provider 行为，不能由客户端白名单补救。
- 这是策略边界，不是沙箱；Provider 仍能访问启动用户的文件系统。