# Design: v1.0.2 安全边界加固与丢数据 / 调度缺陷修复

## 1. `$OKRON_HOME/internal/` 与沙箱隔离边界
- 目录分层：
  - `$OKRON_HOME/state/`（`0700`）：用户门控/钩子草稿区，继续作为 `GATE_STATE` 注入，沙箱内可读写。
  - `$OKRON_HOME/internal/`（`0700`）：引擎可信私有区，沙箱内同时禁止读与写（macOS Seatbelt `deny file-read*` + `deny file-read-metadata` + 继承 `deny file-write*`；Linux `bwrap` 使用 `--tmpfs <internal>`）。包含：
    - `internal/.sentinel`（`0600`）：初始化后存在的哨兵文件；`okron call` 据此判定当前进程是否位于 OS 沙箱内（即使调用方执行 `env -i`）。
    - `internal/gates/<gate>.json`：门控水位线与断路器状态（读取时若不存在则回退旧 `state/<gate>.json`）。
    - `internal/webhook/<job>.json`：Webhook ACP 常驻会话检查点（读取时若不存在则回退旧 `state/webhook/<job>.json`）。
    - `internal/defects/<kind>/<key>.json`：定义缺陷去重记录。
    - `internal/writes/<run_id>.jsonl`：写操作标记。
    - `internal/locks/<name>.lock`：内部协调锁（`gate-*`、`oauth-*`、`job-definition-*`）。
    - `internal/broker.token`（`0600`）：Broker 运行期签发的 32 字节随机 hex 代理凭据，退出时清理。
    - `internal/grants/<grant_id>.json`（`0600`）：门控执行期间为 `allow_write=true` 任务临时签发、结束即删的单次写授权凭证。
- `locks/`、`run/` 目录在沙箱内均不可写；仅当配置的 `broker_socket` 实际为 Unix socket 时，按单文件放行写入/绑定。
- `OKRON_HOME` 若位于 `/tmp` 或 `$TMPDIR` 下，Seatbelt 在临时目录放行规则之后追加 `(deny file-write* (subpath "<home>"))` 再单独放行 `state/`、`log.jsonl(.1..3)` 与 `broker.sock`；`bwrap` 在 `--bind /tmp` 之后追加 `--ro-bind <home> <home>` 再挂载 `--tmpfs <secrets>`、`--tmpfs <internal>`、`--bind <state>` 与日志文件。
- `append_log` 直接对 `O_NOFOLLOW` 打开的 `log.jsonl` fd 加 `flock`，不再依赖 `internal/locks/log.lock`；在单文件绑定挂载下若 `rotate_log` 遭遇 `EBUSY` 则跳过轮转继续追加。
- `is_locked` 与 `webhook::is_service_running` 改为只读 + `O_NOFOLLOW` + `LOCK_SH | LOCK_NB` 探测，配合 `acquire_lock` 对 `WouldBlock` 的最多 3 次 × 2ms 短暂重试消除微秒级探针撞车。

## 2. Broker 与 `okron call` 双重防绕过
- `okron call` 检测 `sandbox_restricted = home/jobs.is_dir() && !home/internal/.sentinel.is_file()`。
- 在沙箱内或携带 `OKRON_IN_GATE=1` 时，仅接受可校验的 64 位 hex `OKRON_WRITE_GRANT`；若无法直读 `internal/grants/` 且已配置 `broker_socket`，则将 `write_grant` 交由宿主 Broker 权威核验。
- Broker 对非授权请求（无匹配 `broker.token` 且无有效 `write_grant`）：强制 JSON-RPC 为单对象、拒绝批次数组与禁用服务器，仅放行只读发现/读取方法；对 `tools/call` 要求目标服务器 `read_only=true` 且工具经缓存 annotations 与 `mcp::tool_is_read_only` 判定为只读。
- Broker 客户端 `send_request` 校验服务端 `peer_uid == geteuid()`；服务端使用 `ActiveConnGuard` RAII 守卫与 5s 请求行 wall-clock 截止时间防 panic 漏槽与慢速连接占满。

## 3. ACP 权限与会话指纹
- `has_unsafe_shell_syntax` 在词法层面识别引号状态与转义，拦截引号外 `; & | ` $ < > ( )`、双引号内未转义 `$`/`` ` ``、控制换行/NUL 与未闭合引号。
- `command_value` 在对象中拼接 `command` 与 `args`/`arguments`；非空未知 `rawInput` 禁止回退 `title`；`command:<glob>` 禁止回退 `title`。
- `choose_allow_option_for_policy` 仅在 `policy == "bypass"` 时允许回退 `allow_always`，其余策略严格要求 `allow_once`。
- 常驻 `AcpRunner`（`state_path.is_some()`）计算指纹前移除每轮变化的 `run_id`/`gate_context`，并将已启用 MCP 定义纳入摘要。

## 4. MCP 只读判定、Hub 与 OAuth 安全
- `tool_is_read_only`：`destructiveHint=true` 优先于 `readOnlyHint=true`；不剥 `__`；按 `camelCase`/缩略词边界切词；任意写/执行动词即返回 `false`；未知动词默认返回 `false`。
- Hub 重连重建索引后在重试前重新检查 `cat.blocked` 与 `cat.index`；`resources/read` 未知 URI 仅匹配 `resourceTemplates` 静态前缀命中的上游。
- OAuth 非回环强制 `https://`，阻断非回环源向回环/私网/链路本地 SSRF；校验 RFC 9728 `resource` 与 RFC 8414 `issuer`；刷新优先锁定已缓存 `token_url`；PKCE 回调切回阻塞模式并忽略 `/favicon.ico` 与空预连接直到超时。

## 5. Webhook 队列与调度可靠性
- `WebhookQueue::open` 启用 `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;`。
- 停机中断（`interrupted`）走 `release()`（保留 `payload` 且回退 `attempts`）；崩溃 `recover()` 仅改状态为 `interrupted` 而保留 `payload`；`prune` 显式排除 `dead` 及仍带 `payload` 的 `interrupted` 事件；`retry` 支持重放带 `payload` 的 `dead`/`interrupted`；真实进入 `dead` 时发 `webhook_failed` 告警。
- `replace` 策略通过 `claim_for_policy` 将超批积压的旧 `queued` 标为 `replaced` 并返回 `max_claimed_seq` 作为水位线。
- `every Nm`（`>=60s`）增加 5s 抖动容差并兼容时钟回拨；`launchd` tick 改为 `StartCalendarInterval`（`Second=0`）整分对齐。
