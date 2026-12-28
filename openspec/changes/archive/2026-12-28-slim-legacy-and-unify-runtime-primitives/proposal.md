# 阶段 1 提案：历史减法瘦身与运行时原语统一（v1.1.0-alpha）

## Why

完成 `v1.0.2` 安全止血后，代码库仍存在以下架构冗余与底层重复实现：
1. **Webhook 入口耦合平台客户端（1B）**：`src/webhook_files.rs` 在同步 HTTP 请求路径中翻页调用 GitHub/GitLab API，阻塞入口线程并引入双重重试参数相乘（`max_retries` × `webhook_max_retries`）。
2. **三代命名空间与 v0 遗产（2B）**：`OKCRON_*` / `OKDO_*` 环境变量别名、子进程 3 倍环境变量注入、`~/.okcron` / `~/.okdokit` 回退、`okcron` 软链、`gate.rs` 中的 v0 隐式 `wakeAgent`/空输出/`exit 10` 输入规则及 `mcp.rs` 的导出残余增加了心智与维护负担，且违背 `gate-protocol` 主规格。
3. **底层原语分散重复**：存在 5 套独立子进程/超时代码、2 套 HTTP/SSE/Sampling 栈、2 套文件锁、未类型化的 JSON 定义校验、3,006 行单体 `src/cli.rs`，以及 15 遍全量读盘解析且轮转即倒退的 Prometheus 日志指标。

## What Changes

- **落地 1B**：删除 `src/webhook_files.rs` 与 `--webhook-fetch-files` / `--webhook-api-token-env` / `--webhook-api-base`；新增 `okron gate init github-pr-files` 门控模板；将 Webhook 双层重试参数统一归并至任务级 `--max-retries` / `--retry-backoff` / `--retry-jitter`（兼容读取旧 JSON 键，且 webhook 分发不再叠加进程内 sleep 重试）。
- **落地 2B**：全局统一为单一 `OKRON_*` / `~/.okron` / `okron` 命名空间，移除 `OKCRON_*` / `OKDO_*`、`~/.okcron` / `~/.okdokit` 及 `okcron` 软链；移除 `gate.rs` 的 v0 输入兼容回退（保留 `okron run -p hermes|exit|json` 宿主输出协议）；清理 `mcp.rs` 与 OpenSpec 导出残余；用真实 Rust release 基准重写 `docs/perf.md`。
- **统一四大运行时原语**：
  1. 新增 `src/process.rs`（`ProcessGroupRunner`）：`setsid`、异步 `stdin` 写入、有界尾部采集、超时/中断无条件 `killpg(SIGTERM -> SIGKILL)` 与 `cleanup_unconfirmed` 判定，统一替换 `gate`、`agents`、`core`、`jobs`、`hub` 五处子进程逻辑，并加固 `StdioMcpClient::shutdown`、`hub::serve` 清理与 `acp.rs` 输出上限。
  2. 新增 `src/http_mcp.rs`（`StreamableHttpTransport`）：由 `hub.rs` 与 `broker.rs` 共用，禁用重定向、`16 MiB` 字节上限、多行 SSE `data:` 帧拼接、`sampling` 次数上限（8）与递归拦截、`401` OAuth 强制刷新重试、`404` 会话重建、关闭时 `HTTP DELETE` 与错误 URL 脱敏。
  3. 统一 RAII `Flock`（移除废弃 `_stale_s` 参数与 `lock_stale_seconds`）；引入强类型 `AgentDef` / `McpServerDef` / `JobDef` 单点校验模型；将 `src/cli.rs` 拆分为 `src/cli/` 子模块。
  4. 统一流式 `BufReader` 日志扫描、`rotate_log` 顺移修复与退役文件单调累计（`internal/metrics_retired.json`），为 `WebhookQueue` 增加只读打开模式（`SQLITE_OPEN_READ_ONLY`），统一指标名 `okron_webhook_service_up`。

## Impact

- 破坏性变更（已由用户确认 1B/2B）：移除 `--webhook-fetch-files`、`--webhook-api-token-env`、`--webhook-api-base`、`--webhook-max-retries`、`--webhook-retry-backoff`、`--webhook-retry-jitter`、`OKCRON_*`/`OKDO_*` 环境变量、`~/.okcron`/`~/.okdokit` 目录回退、`okcron` 软链及门控输入 v0 隐式 `skip` 回退；`okron metrics` 的 `okron_webhook_service_running` 更名为 `okron_webhook_service_up`；移除 `okron_webhook_files_fetched_total` / `okron_webhook_file_fetch_failures_total`。
- 兼容保留：旧 `jobs/*.json` 中的 `webhook_max_retries` / `webhook_retry_backoff_s` / `webhook_retry_jitter_s` 仍可在加载与分发时读取；`okron run -p hermes|exit|json` 输出协议保持不变。
- 受影响规格：`webhook-trigger`、`job-scheduling`、`mcp-hub`、`gate-protocol`、`agent-harness`、`cli-and-service`、`ops-observability`。
