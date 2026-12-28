# Proposal: 安全边界加固与丢数据 / 调度缺陷修复（v1.0.2）

## Why
基于对 `okron` 全量 22 个源码模块的逐行审计（见 `docs/roadmap.md`），当前基线存在多处高危安全边界绕过（沙箱 `state/`/`locks/`/`run/` 可写软链劫持、`/tmp` 下 `$OKRON_HOME` 沙箱失效、Linux `bwrap` 缺少 PID/IPC 隔离、Broker/Call 写保护绕过、ACP `command:<glob>` 元字符注入与 `allow_always` 提权、`tool_is_read_only` `camelCase`/默认放行漏判、OAuth 非回环明文与 SSRF/未锁定刷新端点）以及严重丢数据/正确性缺陷（Webhook 优雅停机丢弃在途事件 payload、`prune` 误删 `dead` 死信、`webhook_failed` 告警漏发、SQLite 未启用 WAL、`is_locked` 竞态、`every Nm` 漂移漏跑、`launchd` 未对齐整分、断路器 `budget` 恢复未清零、`okron check` 模板写盘污染、`+0800` 时间解析失败、`--filter-action` 缺逗号分隔、CI 缺少测试与 OpenSpec 校验门禁）。

在推进后续瘦身与功能增强之前，必须先完成 `v1.0.2` 止血修复。

## What Changes
- **沙箱与引擎内部状态隔离**：新增 `$OKRON_HOME/internal/`（`0700`，沙箱内禁止读写），迁移门控状态（含读取旧 `state/<gate>.json` 兼容回退）、Webhook ACP 检查点、缺陷标记、写标记与内部锁文件；保留 `$OKRON_HOME/state/` 作为门控/钩子可写草稿目录（`GATE_STATE`）。所有内部路径与日志/锁文件强制 `O_NOFOLLOW` 并拒绝软链；目录权限统一 `0700`、日志文件统一 `0600`；修复 `/tmp` 下 `$OKRON_HOME` 只读重锁；移除沙箱对 `locks/` 与 `run/` 的目录级可写权限，仅按需放行单文件 `broker.sock`；收敛 macOS `mach-lookup` 危险服务；为 Linux `bwrap` 补齐 `--unshare-pid --unshare-ipc --new-session` 与轮转日志绑定；修复 `sandbox status` 顶层 `ok` 与退出码；为 `sampling` 沙箱失败补写 `hook_failed` 审计。
- **Broker 与 `okron call` 写保护闭环**：Broker 启动时生成 `$OKRON_HOME/internal/broker.token`（`0600`），`jobs` 评估带 `allow_write=true` 的门控时签发一次性 `$OKRON_HOME/internal/grants/<grant_id>.json`（执行后销毁）；`okron call` 结合沙箱哨兵文件 `internal/.sentinel`、`OKRON_IN_GATE` 与 `OKRON_WRITE_GRANT` 阻止 `env -u OKRON_JOB` 绕过；Broker 新增客户端 `peer_uid` 校验、`Drop` 连接计数守卫、请求读取总超时、禁用服务拒绝以及非授权调用方的 MCP 方法/只读工具约束。
- **ACP 权限策略与常驻指纹修复**：`command:<glob>` 禁止回退 `title` 并拦截未引号包裹的 shell 元字符、引号内命令替换、换行与未闭合引号；合并 `rawInput.command` + `args`；非空未知 `rawInput` 不再回退解析 `title`；无 `kind` 时若存在命令或危险工具名则拒绝 `read:title`；非 `bypass` 策略仅允许 `allow_once`；常驻 `AcpRunner` 指纹改为基于未展开静态模板与已启用 MCP 注册表摘要计算，失败时清理陈旧检查点，并在取消/结束时安全注销对应 `Turn`。
- **MCP 只读启发式、Hub 与 OAuth 加固**：`tool_is_read_only` 改为 `destructiveHint` 优先、不剥原始工具名 `__`、先按 `camelCase`/缩略词切词、扩大写词集合并要求命中读词才判只读；Hub 重连后在重试前重检 `cat.blocked`、全部告警统一走 `core::emit_alert`、`resources/read` 未知 URI 仅按匹配 `resourceTemplates` 前缀转发；OAuth 非回环强制 `https://`、阻断公网发现跳转私网/回环 SSRF、校验 RFC 9728 `resource` 与 RFC 8414 `issuer`、`bearer_token` 刷新优先复用缓存 `token_url`、校验 `getrandom` 与 `redirect_uri`/`open_browser` scheme，并修复 macOS PKCE 回调非阻塞继承与 `/favicon.ico` 预连接容错。
- **Webhook 丢数据、调度、门控、服务、时间戳、CLI 与 CI 修复**：SQLite 启用 WAL；优雅停机 `interrupted` 回退 `queued` 且崩溃 `recover()` 保留 `payload`；`retry` 支持重放带 `payload` 的 `dead`/`interrupted` 事件；`prune` 显式保留 `dead` 与未清空 `payload` 的 `interrupted` 事件；任务定义瞬时缺失时保留 `payload` 并记 `invalid` 死信；耗尽重试真正进入 `dead` 时补发 `webhook_failed` 告警；仅对 ACP 任务创建 `AcpRunner`；修复 `replace` 积压水位与 HTTP `?query` 剥离并扩大 header 上限至 128；修复 `is_locked` 竞态、`every Nm` 抖动容差、`launchd StartCalendarInterval` 整分对齐、`jobs/` 文件名与 `name` 一致性、手工 `job run` 不污染 cron `last_slot`、断路器 `budget` 恢复清零与 `opened` 计算、内置门控模板 `GATE_DRY_RUN=1` 干跑不写盘、`service.rs` 转义/生命周期/`--dry-run` 副作用、`+0800` 与纯日期解析、`--filter-action` 等逗号分隔、CLI 帮助文案与 CI 测试/`openspec validate` 门禁。

## Capabilities

### Modified Capabilities
- `gate-protocol`: 强化门控系统沙箱隔离边界（`$OKRON_HOME/internal/`、`/tmp` 重锁、`bwrap` 命名空间、`O_NOFOLLOW`）与断路器恢复清零语义。
- `cli-and-service`: 修复 `sandbox status` 顶层 `ok` 与退出码、`hook_sandbox` 边界一致性、`launchd StartCalendarInterval` 与生命周期/转义、`okron check` `GATE_DRY_RUN=1` 真干跑及 `--filter-*` 逗号分隔。
- `gate-tool-access`: 通过 `internal/.sentinel`、`OKRON_IN_GATE`、`OKRON_WRITE_GRANT` 与 Broker 写授权校验阻断沙箱门控写保护绕过。
- `acp-runtime`: 收紧 `command:<glob>` shell 元字符/参数提取/无 `kind` 判定，非 `bypass` 仅选 `allow_once`，修复常驻会话指纹与取消后 `Turn` 隔离。
- `mcp-hub`: 修复 `tool_is_read_only`、`resources/read` 模板前缀匹配、重连后 `blocked` 重检、Hub 统一告警、Broker 客户端校验/超时/角色约束以及 OAuth HTTPS/SSRF/RFC 9728/8414/刷新锁定/PKCE 回调。
- `webhook-trigger`: 启用 WAL、保护在途停机事件与 `dead` 死信、补发 `webhook_failed` 告警、修复 `replace` 积压水位、ACP runner 分配及 HTTP query/header 处理。
- `job-scheduling`: 增加 `every Nm` 抖动容差、`jobs/` 文件名一致性校验、手工 `job run` 与 cron `last_slot` 解耦。
- `ops-observability`: 确保 Hub 告警统一通过 `emit_alert` 投递，Webhook 耗尽重试触发 `webhook_failed` 告警。

## Impact
- **受影响模块**：`src/core.rs`, `src/sandbox.rs`, `src/gate.rs`, `src/broker.rs`, `src/call.rs`, `src/permissions.rs`, `src/acp.rs`, `src/mcp.rs`, `src/hub.rs`, `src/oauth.rs`, `src/webhook.rs`, `src/webhook_queue.rs`, `src/webhook_http.rs`, `src/jobs.rs`, `src/service.rs`, `src/metrics.rs`, `src/cli.rs`, `.github/workflows/{ci,release}.yml`, `codeup-flow.yml`。
- **兼容性**：`$OKRON_HOME/state/` 仍作为用户门控/钩子 `GATE_STATE` 可写目录，既有脚本与测试兼容；旧 `state/<gate>.json` 与 `state/webhook/<job>.json` 提供读取回退；OAuth 非回环 `http://` 被拒绝，本机回环 `127.0.0.1` / `localhost` / `::1` 保持支持。
- **版本号**：`1.0.1` → `1.0.2`。
