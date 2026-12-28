## 1. OpenSpec 与契约校验

- [x] 1.1 编写 `proposal.md`、`design.md`、`tasks.md` 及 5 份 delta specs，并通过 `openspec validate --strict add-job-mcp-scope-and-stdio-broker`

## 2. Broker `stdio_mcp` 常驻池与可观测性

- [x] 2.1 在 `src/hub.rs` 开放 `StdioMcpClient` 内部接口为 `pub(crate)`，新增 `BrokerStdioMcpClient` 与 `McpSession::BrokerStdio`，配置 `broker_socket` 时路由 `stdio` 上游至 Broker
- [x] 2.2 在 `src/broker.rs` 实现 `StdioPool`（按 `(spec, merged_secrets.env)` 指纹复用与轮转）、`handle_stdio_mcp`、`stdio_mcp_request`、`deadline` 轮询锁、无写授权只读校验与断线重连复检、多行 SSE annotations 解析、`STOP` 全池回收及审计记录
- [x] 2.3 在 `src/core.rs` 与 `src/metrics.rs` 新增 `okron_broker_stdio_mcp_requests_total`、`okron_broker_stdio_mcp_failures_total` 与 `okron_mcp_required_unavailable_total`

## 3. 任务级 MCP 按需挂载与唤醒前预检

- [x] 3.1 在 `src/cli/args.rs`、`src/cli/job_cmd.rs`、`src/cli/mcp_cmd.rs` 与 `src/jobs.rs` 增加 `job add --mcp / --require-mcp`（持久化到 `JobDef` 并校验存在、启用、子集关系）及 `mcp serve --servers / --require`
- [x] 3.2 在 `src/hub.rs` 实现 `serve_with_options`、`sanitize_upstream_error`、`failed_upstreams` 脱敏降级提示、必需上游 fail-closed 退出码 `1` 与 `hub::preflight_required_servers`
- [x] 3.3 在 `src/jobs.rs`、`src/acp.rs`、`src/agents.rs` 接入唤醒前预检（`status="error"`, `attempts=0`, `mcp_preflight`, `mcp_required_unavailable`）、`hub_servers` 透传 `--servers`/`--require`、按作用域过滤 `mcp_digest` 与 `OKRON_MCP_SERVERS`

## 4. `okron call` 字节上限与受控落盘

- [x] 4.1 在 `src/call.rs`、`src/cli/args.rs`、`src/cli/mcp_cmd.rs` 新增 `--output <path>`、`--max-output <bytes>` 与 `call::execute_with_options`，严格按 UTF-8 字节计量截断
- [x] 4.2 实现 `O_NOFOLLOW` + `0600` 拒绝软链写入及自动落盘隔离（`runs/<job>/artifacts/` 或 `state/call-artifacts/<job>/`，不写入 `runs/<job>/*.json`）
- [x] 4.3 在 `src/jobs.rs::prune_runs_with` 中增加产物清理并汇报 `artifacts_removed`

## 5. 测试、文档、发布与归档

- [x] 5.1 新增 `tests/stage2_mcp_scope_stdio_broker_and_call_spill.rs` 覆盖任务级按需挂载/预检/降级提示、沙箱 `stdio_mcp` Broker 闭环与权限/热重载/回收/指标、`okron call` UTF-8 字节截断/软链拒绝/落盘裁剪
- [x] 5.2 将 `Cargo.toml` 升级至 `1.1.0`，更新 `CHANGELOG.md`、`README.md`、`SECURITY.md`、`docs/gate-authoring.md`、`docs/install.md`、`docs/roadmap.md`
- [x] 5.3 通过 `make check` 与 `OKRON_REAL_CLI_TESTS=1 cargo test --test real_cli_providers`
- [x] 5.4 执行 `openspec archive --yes add-job-mcp-scope-and-stdio-broker && openspec validate --all --strict`、`make install`、提交并推送至 `origin` 与 `github`
