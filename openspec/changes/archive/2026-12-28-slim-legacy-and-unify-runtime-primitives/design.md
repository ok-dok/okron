# 阶段 1 技术设计

## Architecture Decisions

### 1. Webhook 入口瘦身与重试归并（1B）
- 删除 `src/webhook_files.rs` 与 `webhook_http.rs` 中同步拉取 PR/MR 文件的路径，保持 HTTP 入口纯粹完成验签、限流、基于 payload 的过滤与 SQLite 入队。
- 通过内置 `okron gate init github-pr-files` 模板读取 `OKRON_EVENT_FILE` 异步执行 PR 文件查询与 `FILTER_PATHS` / `EXCLUDE_PATHS` 匹配，避免阻塞 Webhook HTTP 工作线程。
- 重试参数收敛为任务级 `max_retries`（默认 `webhook` 任务为 `2`，其他为 `0`）、`retry_backoff_s`（默认 `30`）、`retry_jitter_s`（默认 `0`）。`jobs::run_job` 在 `events.is_some()` 时固定执行单次尝试，由 `WebhookQueue` 独占退避与抖动重试；磁盘上的旧 `webhook_max_retries` / `webhook_retry_backoff_s` / `webhook_retry_jitter_s` 字段仍作为只读回退解析。

### 2. 单一命名空间与严格门控输入（2B）
- `core::env_value` 直接读取 `std::env::var(name)`；`core::home()` 仅按 `HOME_OVERRIDE -> OKRON_HOME -> ~/.okron` 解析；子进程环境仅注入 `OKRON_JOB` 与 `OKRON_RUN_ID`。
- `scripts/install.sh` 不再创建 `$BIN_DIR/okcron` 软链，仅清理指向 `okron` 的陈旧软链（严禁触碰 `okdo`）。
- `gate::parse_verdict` 与 `gate::decide` 移除 `wakeAgent`、空输出、`exit 10` 等 v0 隐式判定回退，确保非零退出码一律按 `crashed`、空输出或缺少 `decision` 一律按 `parse_error` 处理；宿主输出协议 `gate::emit`（`-p hermes|exit|json`）保持不变。

### 3. `ProcessGroupRunner`（`src/process.rs`）
- 每次调用均通过 `pre_exec(setsid)` 创建独立进程组，独立线程异步写入 `stdin` 并立即关闭句柄，两个有界尾部环形缓冲线程（默认 `4 MiB`）持续排空 `stdout`/`stderr` 并截断保留尾部（避免 `SIGPIPE` 与 OOM，同时保证最后一行 JSON 裁决完整）。
- 超时或中断回调触发时，无条件执行 `killpg(pgid, SIGTERM)` -> 等待 `100ms` -> `killpg(pgid, SIGKILL)` + `child.kill()` + `child.wait()`。
- 退出后通过 `mpsc::sync_channel::recv_timeout` 等待读取线程（超时再次 `killpg(SIGKILL)` 兜底），避免继承管道的孙进程阻塞 `join()`；最终探测 `kill(-pgid, 0) == 0` 返回 `cleanup_unconfirmed`。
- `webhook::dispatch_job` 对 CLI 任务也接入 `spawn_interruptible`，使 `SIGTERM` 可立即打断并释放事件回 `queued`。

### 4. `StreamableHttpTransport`（`src/http_mcp.rs`）
- `hub.rs` 与 `broker.rs` 共用客户端构造（`Policy::none()`）、`16 MiB` 响应/SSE 读上限、标准多行 `data:` SSE 帧拼接（以空行或 EOF 结束事件）、`sampling/createMessage` 次数上限（8）及 `OKRON_IN_SAMPLING_HOOK=1` 递归阻断、URL query/fragment 脱敏。
- HTTP `401` 时调用 `oauth::force_refresh_bearer_token`（持文件锁、优先锁定已缓存 `token_url`）并重试一次；`HttpMcpClient` 在非 `initialize` 请求遇 `404` 时清空 `Mcp-Session-Id` 并重新初始化后重试一次；`Drop` 时发送尽力而为的 `HTTP DELETE`（`1s` 超时）释放会话。

### 5. 锁、强类型定义、模块化 CLI 与流式单调指标
- `core::acquire_lock_at` / `is_locked_at` 提供统一 RAII `ExclusiveFlock`（`O_NOFOLLOW`、`0o600`、inode 校验、析构先删后放锁），移除废弃 `_stale_s`。
- `AgentDef`、`McpServerDef`、`JobDef` 采用 `serde` 强类型结构体承载单点校验，保留对外 JSON `Map` 兼容。
- `src/cli.rs` 按职责拆分为 `src/cli/{mod,args,gate_cmd,agent_cmd,mcp_cmd,job_cmd,webhook_cmd,ops_cmd}.rs`。
- `core::rotate_log` 修复 `i == 1` 被跳过的移位 bug，并在覆写最旧备份前将其计数累加至 `internal/metrics_retired.json`；`core::scan_log_rows` 提供单遍 `BufReader` 流式读取；`WebhookQueue::open_readonly` 以 `SQLITE_OPEN_READ_ONLY` 零写副作用服务 `metrics` 与 `doctor`。
