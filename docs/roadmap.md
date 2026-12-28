# Okron 全量审计盘点与演进路线图（v1.0.2 – v1.2）

本文档基于对 `okron` 全部 22 个 Rust 源码模块（约 1.77 万行）、9 份 OpenSpec 主规格、CI 流水线与文档的逐行审计，并结合对同系项目 `okdo` / `okom` 借鉴项的奥卡姆剃刀裁剪评估，确立**「先止血修复 → 再减法瘦身 → 后精准增强」**的整体演进路线。

---

## 一、架构护栏与已拍板取舍决策

### 1.1 核心护栏
1. **交接为主、桥接为辅**：`okron` 坚决不内置大模型推理循环、业务记忆或复杂平台业务客户端，专注**「确定性前置零 Token 门控 + 多宿主触发交接 + 薄而可审计的工具与凭据治理层」**。
2. **单二进制零外部运行时依赖**：保持纯 Rust 单可执行文件交付。
3. **单一命名空间（决策 2B）**：彻底清理历史改名包袱，全局唯一保留 `OKRON_*` 环境变量、`~/.okron` 状态目录与 `okron` 命令入口。

### 1.2 已确认的架构减法与不采纳清单

| 决策项 | 结论 | 取舍依据 |
|---|---|---|
| **Webhook 平台查文件客户端 (`webhook_files.rs`)** | **彻底移除（1B）** | 在 `v1.1` 移除 `src/webhook_files.rs` 及 `--webhook-fetch-files` / `--webhook-api-token-env` / `--webhook-api-base`，改由 `okron gate init github-pr-files` 门控模板读取 `OKRON_EVENT_FILE` 实现；让 HTTP 入口回归纯粹验签与入队，消除同步翻页阻塞 HTTP 线程池与 URL 路径穿越风险，并归并 Webhook 双层重试参数。 |
| **三代历史兼容别名与 v0 门控遗产** | **彻底清理（2B）** | 移除 `OKCRON_*` / `OKDO_*` 环境变量读写与子进程 3 倍注入、移除 `~/.okcron` / `~/.okdokit` 目录回退、移除 `scripts/install.sh` 的 `okcron` 软链；清理 `gate.rs` 中违背 `gate-protocol` 规格的 v0 隐式规则（空输出/`exit 10` 当 `skip`、`wakeAgent` 旧格式）及 `mcp export` / `{{mcp_config}}` 残余。 |
| **紧凑元工具门面 (`--profile compact`: `search`+`call`)** | **不采纳** | OpenCode ACP（Code Mode JS Proxy）、Hermes ACP（`tool_search`/`tool_call`）、Claude Code 均已原生实现工具延迟披露；再包一层会导致双重套娃发现、推理轮次翻倍。改用**任务级 `--mcp` 按需挂载**从源头消除 schema 膨胀。 |
| **带外交互审批流 (`okron approve`)** | **不采纳** | 与 `okron` 无人值守批处理、`tick` 跑完即退无常驻进程的设计根基冲突；改用**严格只读判定 + 工具级写白名单**在事前做确定性边界控制。 |
| **独立 `state/mcp-health.json` + TTL 状态机** | **不采纳** | 避免短生命周期进程频繁争抢健康状态文件锁及陈旧状态误导；直接复用现有 `audit summary` / `metrics` 按 `server` 聚合失败计数。 |
| **`codex app-server` 实验私有协议适配** | **搁置** | 依赖 `experimentalApi: true` 且协议维护成本高；`okron` 已有标准 ACP（OpenCode / Hermes）承载常驻 `replace`，待 Codex 官方稳定支持标准 ACP 后再零包袱接入。 |

---

## 二、现存问题全量盘点清单（审计基线：`ba2cb5b`）

### 2.1 安全漏洞与边界绕过（P0 必达）
1. **系统沙箱（`gate_sandbox` / `hook_sandbox`）跨平台逃逸与越权（`src/sandbox.rs`、`src/core.rs`）**
   - **可写 `state/` 软链劫持主进程**：沙箱可写挂载整个 `$OKRON_HOME/state`，而主进程读写/删除 `state/defects/<kind>/<name>.json`、`state/writes/` 未加 `O_NOFOLLOW`；门控将 `state/defects/job` 软链至 `$OKRON_HOME/jobs` 或 `secrets` 即可借下次 `tick` 删改真实配置。
   - **macOS 二跳软链提权与无限制 `mach-lookup`**：Seatbelt 允许替换 `locks` / `log.jsonl` 为软链，下一轮 `canonical_ish` 会将软链目标写进 SBPL `(allow file-write*)`；全局 `(allow mach-lookup)` 允许借 `launchd` 派生无沙箱进程；相对路径或含 `~` 的 `OKRON_HOME` 会导致 SBPL 编译失败。
   - **Linux `bwrap` 缺少命名空间隔离与轮转绑定**：挂载 `--proc /proc` 未加 `--unshare-pid`、`--unshare-ipc`、`--new-session`（沙箱进程可 `kill` 宿主 `broker`/`webhook`）；未挂载 `log.jsonl.1..3` 导致沙箱内 `okron call` 触发日志轮转失败。
   - **`/tmp` / `$TMPDIR` 下 `$OKRON_HOME` 沙箱完全失效**：放行临时目录写入后未对 `$OKRON_HOME` 重新收紧只读，可改写 `config.json` 或在 macOS 下 `rename` 移走 `secrets/`。
   - **`run/` 与 `locks/` 目录级可写及默认权限过宽**：沙箱内可 `unlink` 并抢绑 `run/broker.sock` 或软链锁死 `locks/*.lock`；`ensure_dirs()`（`0755`）与 `touch_log()`（`0644`）未强制 `0700` / `0600`。
2. **沙箱门控对 MCP 写保护的双重绕过（`src/broker.rs`、`src/call.rs`）**
   - `broker.rs` 在原始 HTTP POST 层盲转并注入凭据，不校验 MCP 方法、只读策略与 `enabled` 状态，沙箱内直连 `run/broker.sock` 可执行任意写工具；且客户端 `send_request` 未校验服务端 `peer_uid`。
   - `call.rs::task_grant()` 仅读自身 `OKRON_JOB` 环境变量，门控通过 `env -u OKRON_JOB okron call ... --allow-write` 即可绕过任务级 `allow_write=false`。
3. **ACP 权限策略绕过与常驻会话提权（`src/permissions.rs`、`src/acp.rs`）**
   - `command:<glob>` 使用纯 `fnmatchcase` 匹配整串，`--allow-command 'git *'` 会自动放行 `git status && <任意命令>`、`;`、`|`、`$(...)` 及多行命令；
   - Provider 省略 `kind` 时，`read:title` 仅看 `title` 首词读动词，忽略 `toolCall.name` 与 `rawInput`（如 `name="bash", title="View status"` 在 `read` 策略下被误批）；
   - `rawInput` 为 `{"code": "..."}` 等未知键名时回退拿 `title` 匹配 `command:`；`{"command":"git","args":[...]}` 漏拼 `args`；
   - `choose_allow_option` 在无 `allow_once` 时会选中 `allow_always`，导致常驻会话后续操作永久免审。
4. **MCP 只读启发式（`tool_is_read_only`）系统性漏判（`src/mcp.rs`、`src/hub.rs`）**
   - 先 `to_lowercase()` 再按非字母数字切词，导致所有未标 `readOnlyHint` 的 `camelCase` 写工具（`createIssue`、`deleteRepository`、`executeSql`）均不切词、100% 误判为只读；
   - 原始工具名含 `__`（如 `delete__record`）被误剥前缀；名词前缀写工具（`issue_close`、`pr_merge`）与未知动词默认返回 `true`；`readOnlyHint: true` 优先于 `destructiveHint: true`；Hub 重连重试时漏检 `cat.blocked`；`resources/read` 未知 URI 顺序广播给所有上游存在跨源 URI 泄露风险。
5. **OAuth 自动发现 SSRF、明文降级与凭据外泄（`src/oauth.rs`）**
   - `WWW-Authenticate: resource_metadata` 及发现的 `authorization_servers` / `token_endpoint` 未强制 `https://`（非本机回环时）、未校验 RFC 9728/8414 `resource`/`issuer` 一致性；`bearer_token()` 刷新时不读已缓存的 `token_url`，过期重跑发现会将 `client_secret` / `refresh_token` 发送至未授信端点；`open_browser` 未限制 `http(s)://` scheme。

### 2.2 代码逻辑缺陷、丢数据、死锁与资源泄漏（P0 / P1）
1. **Webhook 队列 3 处静默丢数据与告警缺失（`src/webhook.rs`、`src/webhook_queue.rs`）**
   - **正常重启丢失在途事件**：`SIGTERM` / `service restart` 打断在途 ACP 轮次返回 `interrupted`，误走 `queue.finish()` 清空 `payload = NULL`，同时 `webhook_dedupe` 拦截上游重投（`200 duplicate`）且 `webhook retry` 仅支持 `dead`，在途事件永久丢失；
   - **死信被裁剪误删**：自动裁剪与 `webhook prune` 按 `status NOT IN ('queued', 'running')` 删除，把未重放的 `dead` 死信一并删掉；任务定义瞬时损坏时也会把队列事件置 `invalid` 并抹空 `payload`；
   - **告警/重试/替换缺陷**：真实失败分支漏调 `emit_alert("webhook_failed")`（`okron_webhook_failures_total` 恒为 `0`）；积压超单批上限时 `latest_pending == watermark` 导致 `replace` 失效；CLI 任务无意义创建并淘汰常驻 `AcpRunner`；停机不打断 CLI 任务最长卡 30 分钟；SQLite 未开 WAL（空闲每秒开关连接 25 次）；HTTP 请求头上限 64 偏小且未剥离 URL query string。
2. **子进程组泄漏与管道同步写死锁（`src/hub.rs`、`src/acp.rs`、`src/core.rs`、`src/jobs.rs`、`src/gate.rs`）**
   - `StdioMcpClient::shutdown` 仅在 `try_wait() == Ok(None)` 时 `killpg`，外层包装进程先退出时 100% 泄漏孙进程；`mcp serve` 遇 `SIGTERM` 或提前 EOF 时泄漏后台初始化线程创建的全部子进程；
   - `acp.rs`、`hub.rs`、`core::run_hook_command`、`jobs::notify` 均存在超时循环外同步阻塞写 `stdin`（子进程卡死写满管道即永久死锁，击穿超时），且钩子未建独立进程组、`gate.rs`/`agents.rs` 超时后无条件 `join` 继承了管道的逃逸孙进程。
3. **无界读内存（OOM）与 HTTP MCP 会话断链（`src/hub.rs`、`src/broker.rs`、`src/acp.rs`、`src/agents.rs`）**
   - HTTP/SSE 响应、ACP 单轮累计分块、CLI/Gate 子进程输出均无总字节上限；`sampling/createMessage` 无并发/次数上限与递归保护；`broker.rs` 存在单字节慢速连接占满 32 槽位及 panic 永久漏槽问题；
   - 直连 HTTP MCP 缺少 `401` OAuth 动态刷新与 `404` `Mcp-Session-Id` 会话重建，不支持多行 `data:` SSE 帧，退出未发 `HTTP DELETE`，且默认跟随 HTTP 重定向、报错原样回显含 query 密钥的 URL。
4. **调度精度、锁竞争、ACP 指纹与可观测性缺陷**
   - `core::is_locked` 用排他 `LOCK_EX` 探测导致与并发 `tick` 撞车漏跑；`file_lock` 无 `O_NOFOLLOW` 且打开失败静默无锁；
   - `every 1m` 精确浮点秒差判定在定时器微抖动下漏跑率 ~50%；macOS `launchd` 用 `StartInterval=60` 未对齐整分 `StartCalendarInterval`；`jobs/` 文件名与 `"name"` 不一致时无限重跑；手工 `job run` 覆盖 `last_slot`，`--force` 污染门控跳过计数；断路器恢复撞上 `source="budget"` 时漏清 `consecutive_errors`；内置门控模板在 `okron check` 干跑时写盘吃掉变更；
   - `acp.rs` 先展开 `{{run_id}}` / `{{gate_context}}` 再算 `fingerprint` 导致占位符常驻会话每次重启，而 `mcp/*.json` 变更却不更新指纹；`replace` 后同 `sessionId` 迟到分块跨轮串流；
   - `oauth.rs` macOS PKCE 回调继承 `O_NONBLOCK` 导致 `WouldBlock` 假失败；`service.rs` 未转义 `systemd` 特殊字符、macOS `start` 覆盖自定义端口、`disable` 重启复燃、删任务后 `--target auto` 漏管残留 webhook 服务；
   - `metrics.rs` 单次抓取重复全量读盘解析日志 15 遍、轮转后 counter 倒退、对 SQLite 执行两次读写迁移、把 `state/*.json` 杂项文件全当成门控指标；`core::iso()` 输出 `+0800` 被自己的 `--since` / `tick --now` 拒绝；短命令退出时 `flush_alert_hooks` 超时静默丢告警。
5. **CLI / 文档 / CI 偏差**
   - `README.md` 与 `okron job -h` 的 `--filter-action opened,synchronize` 因缺 `value_delimiter = ','` 导致 100% 事件被静默过滤；`okron agent -h` 的 `--permission-policy read --allow-command ...` 复制即报错；`write` 策略说明隐瞒了 `execute` 权限；
   - `okron metrics` 与 Webhook `/metrics` 指标名不一致（`running` vs `up`）；`sandbox status` 在 `hook_sandbox` 非法时仍退出 `0`；`hub.rs` 告警未走 `emit_alert`；`release.yml` 发版未跑测试，CI 均未跑 `openspec validate --all --strict`；`docs/perf.md` 仍为旧 Python 数据。

---

## 三、四阶段统一演进路线

### 阶段 0（`v1.0.2`）：安全止血与丢数据 / 死锁修复（最高优）

- **沙箱与权限边界加固**：
  - 将门控自用目录拆分为独立的 `$OKRON_HOME/gate-state/`，沙箱内严禁写引擎内部 `state/`、`locks/`、`run/` 目录（仅按需单文件只读/套接字挂载 `run/broker.sock`）；全链路内部状态/日志读写加 `O_NOFOLLOW`，目录统一 `0700`、敏感与日志文件统一 `0600`；
  - 修复 `/tmp` / `$TMPDIR` 下 `$OKRON_HOME` 只读保护、拒绝软链组件、收敛 macOS `mach-lookup` 服务白名单、为 Linux `bwrap` 补齐 `--unshare-pid --unshare-ipc --new-session` 及轮转日志兼容；
  - 修复 ACP `command:<glob>`（拦截未引号包裹的 `;`、`&`、`|`、`` ` ``、`$`、换行与重定向，禁止未知 `rawInput` 回退匹配 `title`，拼接 `command`+`args`，非 `bypass` 禁用 `allow_always`，收紧无 `kind` 时的 `read:title`）；
  - 修复 `mcp::tool_is_read_only`（先做 `camelCase` 边界切词、不在原始工具名上剥 `__`、`destructiveHint` 优先、未知动词保守归写、重连后重检 `blocked`）；
  - 修复 `oauth.rs`（非回环强制 `https://`、校验 RFC 9728/8414 `resource`/`issuer` 一致性、刷新优先锁定已缓存 `token_url`、校验浏览器打开 URL scheme、修复 macOS PKCE 回调阻塞模式与非回调路径容错、校验 `getrandom` 与回环 `redirect_uri`）。
- **核心正确性与 CLI/CI 修复**：
  - Webhook 停机/中断将未完成在途事件安全回退为 `queued`（保留 `payload`），`prune` 显式排除 `status = 'dead'`，真实失败路径补发 `webhook_failed` 告警，SQLite 启用 WAL，仅对 ACP 任务分配 `AcpRunner`，修复 `replace` 积压水位判定与 query string 剥离；
  - 修复 `core::is_locked`（改用不抢锁探测或共享/进程内协调）、`every Nm` 槽位抖动容差与 `launchd StartCalendarInterval` 整分对齐、`jobs/` 文件名与 `"name"` 一致性校验、手工 `job run` 不污染定时槽位、断路器 `budget` 恢复清零、门控模板 `okron check` 干跑不写盘；
  - 修复 ACP 常驻指纹（基于未展开的静态模板 + MCP 注册表摘要计算）、`service.rs` 转义与启停生命周期、`+0800` 时间戳解析、`--filter-action` 逗号分隔、CLI 帮助文案与示例、`sandbox status` 退出码、`hub.rs` 告警接入 `emit_alert`，以及 GitHub / Codeup CI 的测试与 `openspec validate --all --strict` 发版门禁。

### 阶段 1（`v1.1.0-alpha`）：内部原语收敛与架构大瘦身（落地 1B + 2B）

- **执行减法 1B（移除 `webhook_files.rs` 与归并重试）**：
  - 删除 `src/webhook_files.rs` 及 `--webhook-fetch-files` / `--webhook-api-token-env` / `--webhook-api-base`，新增 `okron gate init github-pr-files` 官方门控模板；归并任务重试参数，消除双层重试相乘。
- **执行减法 2B（彻底移除历史别名与 v0 遗产）**：
  - 全局移除 `OKCRON_*` / `OKDO_*`、`~/.okcron` / `~/.okdokit`、`okcron` 安装软链；移除 `gate.rs` 的 v0 空输出/`exit 10`/`wakeAgent` 隐式分支，严格对齐 `gate-protocol`；清理 `mcp.rs` 与 OpenSpec 中残留的 `mcp export` / `{{mcp_config}}` 条文，重写 Rust 版 `docs/perf.md`。
- **四大底层原语去重统一**：
  1. **单一 `ProcessGroupRunner`**：统一封装 `setsid`、异步有界写 `stdin`、有界环形缓冲读 `stdout`/`stderr`、超时无条件 `killpg(SIGTERM -> SIGKILL)` 与进程组消亡确认，替换 `gate`、`agents`、`hub`、`core`、`jobs` 中分散的 5 套子进程代码（彻底根治管道死锁、孙进程泄漏与输出 OOM）；
  2. **单一 `StreamableHttpTransport`**：合并 `hub.rs` 与 `broker.rs` 重复的 HTTP/SSE/Sampling 客户端栈，统一禁用重定向、响应总字节上限、标准多行 `data:` SSE 解析、`sampling` 次数/递归上限、`401` OAuth 自动刷新、`404` 会话自动重建、`HTTP DELETE` 会话释放与错误 URL 脱敏；
  3. **单一 RAII `Flock` + 强类型定义模型**：合并 `core.rs` 两套文件锁并移除废弃 `_stale_s` 读盘逻辑；将 `Job` / `Agent` / `McpServer` 升级为 `serde` 强类型结构体单点校验，按模块职责拆分 3,000 行的 `src/cli.rs`；
  4. **单遍流式日志扫描与持久化单调指标**：合并 3 处日志读取器为流式按行读取，引入轻量持久化累计计数消除 `metrics` 15 次全量读盘、SQLite 写事务副作用与日志轮转 counter 倒退，统一 `/metrics` 指标命名并仅导出已注册/真实门控指标。

### 阶段 2（`v1.1.0`）：高 ROI 核心能力补强

1. **任务级 MCP 按需挂载与唤醒前准入预检**（融合原 R1 + 替代 R2）
   - `okron job add <name> ... [--mcp <s1,s2>] [--require-mcp <s1>]`：
     - 任务仅向 Agent 暴露所声明的 MCP 上游（未指定时兼容默认全量），从源头消除无关工具 schema 膨胀与多余上游子进程开销；
     - 对 `--require-mcp` 声明的必需上游，在唤醒 Agent 前（及 Hub 启动时）执行连通与凭据预检，不可用时直接 fail-closed 阻断唤醒并触发 `mcp_required_unavailable` 告警，不花冤枉 Token；非必需上游故障时返回脱敏降级提示。
2. **凭据 Broker 纳管 stdio MCP 与调用方角色强约束**（原 R5 核心）
   - `okron broker serve` 新增 `stdio_mcp` 托管与客户端/服务端双向 `peer_uid` 校验、整请求总超时及 `Drop` 槽位保护；
   - Broker 升级为 **MCP 语义与调用方角色感知**：区分 `agent` 会话与门控 `call` 请求（结合运行期签发的任务级单次调用凭据而非可伪造的 `OKRON_JOB` 环境变量），在 Broker 侧直接强制执行只读/写授权策略，彻底打通 `gate_sandbox=auto` 下门控安全调用全部 stdio/HTTP MCP 的闭环。
3. **`okron call` 大输出受控落盘**（轻量版 R3）
   - `okron call` 支持 `--output <path>` / `--max-output <bytes>`（严格按 UTF-8 字节计量），超限时可选将完整 JSON 落盘至受 `runs prune` 自动回收的私有产物文件并在响应中返回路径与摘要，避免门控 JSON 比对因截断失效。

### 阶段 3（`v1.2.0`）：企业级写边界与故障隔离加固

1. **严格只读策略与工具级写白名单**（原 R7 前半）
   - 新增 `strict_read_only` 配置（启用后凡未显式标注 `annotations.readOnlyHint == true` 或带 `destructiveHint == true` 的工具一律按写工具拦截）；
   - 新增任务级 / Agent 级 `--mcp-write-allow <server__tool_glob>`，将原本粗粒度的整任务 `--allow-write` 收窄到具体工具白名单。
2. **写操作“审计先落盘再执行”与残留进程槽位隔离**（轻量版 R6）
   - 对所有外部写工具调用（`okron call --allow-write` 与 Hub 写工具转发），要求审计记录写入并 `fsync` 成功后才放行执行（`audit_unavailable` 时对写操作严格 fail-closed）；
   - 当 `ProcessGroupRunner` 在 `SIGKILL` 后仍检测到进程组未完全消亡（`cleanup_unconfirmed`）时，自动废弃并隔离 `webhook serve` / `broker serve` 中对应的常驻会话槽位并告警，杜绝脏现场复用。

---

## 四、建议的 OpenSpec 实施序列

| 顺序 | OpenSpec Change ID | 阶段 | 核心交付 |
|---|---|---|---|
| 1 | `fix-security-boundaries-and-data-loss` | 阶段 0 (`v1.0.2`) | ✅ 已完成：沙箱/ACP/MCP/OAuth/Broker 安全漏洞清零 + Webhook 丢数据/调度/时间戳/CLI/CI 修复 |
| 2 | `slim-legacy-and-unify-runtime-primitives` | 阶段 1 (`v1.1.0-alpha`) | ✅ 已完成：落地 1B（移除 `webhook_files.rs` + `github-pr-files` 模板 + 统一重试）与 2B（单一 `OKRON_*` 命名空间 + 移除 v0 门控输入回退与导出残余 + Rust 实测 `docs/perf.md`）+ 四大原语去重收敛 |
| 3 | `add-job-mcp-scope-and-stdio-broker` | 阶段 2 (`v1.1.0`) | ✅ 已完成：任务级 `--mcp`/`--require-mcp` 唤醒前预检 + Broker `stdio_mcp` 角色感知闭环 + `call` UTF-8 字节上限与受控落盘 |
| 4 | `harden-write-policy-and-slot-quarantine` | 阶段 3 (`v1.2.0`) | `strict_read_only` + `mcp_write_allow` 工具级写白名单 + 写审计 `fsync` fail-closed + 槽位残留隔离 |
