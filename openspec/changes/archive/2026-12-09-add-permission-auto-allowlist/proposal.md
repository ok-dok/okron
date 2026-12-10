# 增加 auto 权限策略与工具/命令白名单

## Why

ACP 目前只有 `read`、`write`、`bypass` 三档。`write` 会放行所有已知写类，
无人值守时仍然过宽；`bypass` 更宽。需要一个“自动审批但只允许已知工具/命令”的
中间档，并允许任务作者按命令或工具名收窄授权。

## What Changes

- 新增 `permission_policy=auto`：自动放行读类，以及 `permission_allow` 白名单
  命中的工具/命令；其余拒绝，不产生交互询问。
- 新增 agent 字段 `permission_allow`：glob 白名单，支持
  `kind:<glob>`、`tool:<glob>`、`command:<glob>` 和裸条目。
- `write` 在配置白名单后收窄写操作；未命中白名单的写类仍拒绝。未配置白名单时
  保持原有行为。
- `agent add` 新增 `--permission-allow`、`--allow-tool`、`--allow-command`；
  `--permission-policy` 接受 `auto`。
- 权限摘要记录命中规则，例如 `[permission] execute allowed via auto:command:git *`。
- `read` / `bypass` 与非空白名单组合在注册/加载时拒绝，避免误以为被限制。

## Non-goals

- 不改变 `permission_mode` 的语义；它仍是 Provider 的 `session/set_mode`。
- 不把 ACP 权限策略包装成沙箱；强隔离仍靠独立 UID、容器或平台隔离。
- 不实现交互式人工审批；`auto` 是客户端自动决策。