## Context

阶段 2 面向三个紧密衔接的目标：

1. 将 MCP 上游暴露范围与可用性准入收口到任务定义（`JobDef`）和 Hub 启动参数，替代高推理成本的双层元工具代理方案。
2. 补齐 `broker serve` 对 `stdio` MCP 上游的纳管能力，使 `gate_sandbox=auto` 下门控脚本能够安全调用携带 secrets 的全部 stdio 与 HTTP 上游，并在 Broker 侧执行权威角色校验。
3. 修复 `okron call` 输出预算按字符估算的偏差，并提供不污染 `runs/<job>/*.json` 的大输出受控落盘与自动裁剪。

## Decisions

### 1. 任务级 MCP 作用域与唤醒前预检

- `JobDef` 增加可选 `mcp: Option<Vec<String>>` 与 `require_mcp: Option<Vec<String>>`（`skip_serializing_if = "Option::is_none"`）。
- `jobs::validate` 对每个服务器名执行：匹配 `mcp::name_re()`、不含 `__`、去重保序、必须已注册且 `enabled=true`；当同时设置 `mcp` 与 `require_mcp` 时，`require_mcp` 中每一项必须包含在 `mcp` 中。
- `hub::serve_with_options(profile, servers, require)` 替代原单一入口（`hub::serve` 保留为 `serve_with_options(profile, None, None)` 兼容封装）。
  - 若指定了 `require`，则同步构建目录（不放后台延后报错）；任一必需上游连接/列工具失败即记录 `mcp_required_unavailable` 告警、向 stderr 打印脱敏错误并退出码 `1`。
  - 若仅指定可选上游（无 `require`），保持异步后台发现并在 `HubCatalog.failed_upstreams: BTreeMap<String, String>` 中缓存脱敏错误（剥离 URL query/fragment、脱敏长度 ≥ 6 的 secret 值、截断 180 字符）。`tools/call` 与 `prompts/get` 命中 `<failed>__*` 时返回包含该原因的显式降级提示。
- `hub::preflight_required_servers(reqs, profile)` 复用 `McpSession::connect_with_role` + `list_tools`，检查全部必需上游是否连通可用（并遵守 `connect_timeout`）；`jobs::run_job_with_mode` 在门控返回 `run` 后、唤醒 Agent 前执行预检。若失败，直接记录 `status="error"`、`attempts=0`、`mcp_preflight` 明细并触发 `mcp_required_unavailable` 告警，不启动 Agent。
- `acp::hub_servers(profile, mcp_servers, require_mcp)` 按需追加 `--servers` 与 `--require`；`AcpRunner::connect` 计算 `mcp_digest` 时仅纳入作用域内上游，避免无关上游变更触发无谓的常驻会话重建。`agents::spawn_interruptible` 注入 `OKRON_MCP_SERVERS`（逗号分隔）。

### 2. Broker `stdio_mcp` 常驻池与无递归路由

- `hub::StdioMcpClient` 的 `connect`、`request`、`notify`、`shutdown` 与 `capabilities` 开放为 `pub(crate)`。
- `hub.rs` 新增 `BrokerStdioMcpClient` 与枚举分支 `McpSession::BrokerStdio(BrokerStdioMcpClient)`。
  - `McpSession::connect_with_role` 在 `transport == "stdio"` 且配置了 `core::broker_socket()` 时构造 `BrokerStdioMcpClient`；`broker.rs` 的 `handle_stdio_mcp` 必须直接调用 `hub::StdioMcpClient::connect`，绝不经过 `McpSession::connect_with_role`，杜绝自递归死锁。
- `broker.rs` 维护 `StdioPool = Mutex<HashMap<String, Arc<Mutex<Option<StdioUpstreamSlot>>>>>`：
  - 每个槽位保存 `fingerprint`（SHA-256 of `(spec, merged_secrets.env)`）、`client: hub::StdioMcpClient`、`capabilities: Value` 与 `last_used`。
  - 每次请求按整请求 `deadline` 轮询 `try_lock`（`5ms`），避免单个慢请求锁死整个池或突破超时；当 `fingerprint` 变化（如 secrets 更新或定义改动）时先关闭旧槽位再重建。
  - `!has_write_auth` 时严格执行方法白名单、`spec.read_only == true` 校验、若 `tool_ann_cache` 缺失则先在槽位内自动执行一次 `tools/list` 缓存 annotations，再用 `mcp::tool_is_read_only` 判定。断线重连重试 `tools/call` 前必须重新刷新并核验只读性。
  - 进程收到 `SIGTERM` / `SIGINT` 置位 `STOP` 后，排空所有槽位并调用 `shutdown()` 回收全部子进程组。
- `cache_tools_list_annotations` 复用 `http_mcp::parse_sse_response_for_id` / 多行 SSE 拼接逻辑，支持多行 `data:` 帧提取工具 annotations。
- 审计写入 `{"kind": "broker", "action": "stdio_mcp", "server": server, "ok": result.is_ok()}`。

### 3. `okron call` 字节级上限与产物隔离

- 统一使用 `.len()`（UTF-8 字节数）替代 `.chars().count()` 计量输出上限，`truncate_head_utf8_bytes` 严格按 `is_char_boundary` 回退，杜绝多字节字符截断 panic。
- `--max-output <bytes>` 范围 `256..=16_777_216`，默认读取 `OKRON_CALL_MAX_OUTPUT`（默认 `8192` 字节）。
- `--output <path>`：通过 `symlink_metadata` 拒绝软链，使用 `OpenOptions::custom_flags(libc::O_NOFOLLOW)` 与 `mode(0o600)` 写入完整未截断 JSON（`ok` 与错误均受控），在有界 stdout 中附加 `artifact_path` 与 `artifact_bytes`。
- 自动落盘条件：未传 `--output`、`ok == true`、`full_text.len() > limit_bytes`、`OKRON_CALL_SPILL != "0"`。
  - 沙箱外目录：`$OKRON_HOME/runs/<job>/artifacts/`
  - 沙箱内目录（`is_sandbox_restricted()`）：`$OKRON_HOME/state/call-artifacts/<job>/`
  - 若 `OKRON_JOB` 缺失或不符合 `agents::name_re()`，作用域回退为 `_adhoc`。
  - 绝不将产物直接写入 `runs/<job>/*.json`，确保 `jobs::recent_runs`（`okron job logs`）只读取运行记录。
- `jobs::prune_runs_with` 在裁剪 `runs/<job>/*.json` 的同时，清理 `runs/<job>/artifacts/` 与 `state/call-artifacts/<job>/` 中超过保留期或数量上限的 `.json` 产物，并在输出 JSON 中新增 `artifacts_removed` 字段。

## Risks / Trade-offs

- **Broker 单槽位串行化**：同一 stdio 上游并发请求通过 `Arc<Mutex<Option<StdioUpstreamSlot>>>` 串行化以保证 JSON-RPC stdin 帧安全；不同上游互不阻塞，且 `try_lock` 遵守整请求 `deadline`。
- **同步启动延迟**：只有设置了 `--require` 时 `mcp serve` 才同步连接必需上游并等待就绪；未设 `--require` 保持原有秒回 `initialize` 的异步启动体验。
- **沙箱内产物目录**：受限于门控沙箱仅允许写 `$OKRON_HOME/state`（及 `gate-state`），沙箱内自动落盘改用 `state/call-artifacts/<job>/`，避免突破沙箱边界。
