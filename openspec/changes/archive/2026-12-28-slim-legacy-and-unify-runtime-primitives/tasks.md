## 1. OpenSpec 规范与减法 1B

- [x] 1.1 编写并校验 `slim-legacy-and-unify-runtime-primitives` 提案、设计与 7 份增量规格
- [x] 1.2 移除 `src/webhook_files.rs` 与 `--webhook-fetch-files`/`--webhook-api-token-env`/`--webhook-api-base`，保留非文件拉取过滤测试
- [x] 1.3 新增 `okron gate init github-pr-files` 门控模板并归并任务重试参数（消除双层重试相乘）

## 2. 减法 2B 与单一命名空间

- [x] 2.1 移除 `OKCRON_*`/`OKDO_*` 环境变量别名、`~/.okcron`/`~/.okdokit` 回退及 `scripts/install.sh` 的 `okcron` 软链
- [x] 2.2 移除 `gate.rs` v0 输入回退（`wakeAgent`、空输出、`exit 10`）与 `mcp.rs` 导出残余

## 3. 四大运行时原语统一

- [x] 3.1 新增 `src/process.rs`（`ProcessGroupRunner`）并替换 5 处子进程执行点，加固 `StdioMcpClient`/`hub::serve`/`acp.rs`
- [x] 3.2 新增 `src/http_mcp.rs`（`StreamableHttpTransport`）并在 `hub.rs`/`broker.rs` 共用（`401` 刷新、`404` 重建、`DELETE`、多行 SSE、字节上限、sampling 上限与递归拦截、URL 脱敏）
- [x] 3.3 统一 RAII `Flock`（移除 `_stale_s`）、引入 `AgentDef`/`McpServerDef`/`JobDef` 强类型校验模型，将 `src/cli.rs` 拆分为 `src/cli/` 子模块
- [x] 3.4 实现流式日志扫描、修复 `rotate_log` 并持久化退役计数（`internal/metrics_retired.json`），增加 `WebhookQueue::open_readonly` 并统一 `okron_webhook_service_up`

## 4. 测试、基准、文档与交付

- [x] 4.1 更新受影响测试并新增 `tests/stage1_slim_and_primitives.rs`
- [x] 4.2 使用 Release 二进制实测性能并重写 `docs/perf.md`
- [x] 4.3 升级 `Cargo.toml` 至 `1.1.0-alpha`，更新 `CHANGELOG.md`、`README.md`、`docs/install.md`、`docs/gate-authoring.md`、`docs/roadmap.md`
- [x] 4.4 通过 `make check` 与实机 CLI 测试，归档 OpenSpec，执行 `make install`，提交并推送 `origin` 与 `github`
