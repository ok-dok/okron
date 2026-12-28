# Change: 任务级 MCP 按需挂载、Broker stdio MCP 闭环与 `okron call` 大输出受控落盘

## Why

在阶段 0（`v1.0.2`）与阶段 1（`v1.1.0-alpha`）完成安全止血、架构减法与底层原语收敛后，`okron` 仍存在三项高 ROI 缺口：

1. **工具 schema 膨胀与无效唤醒**：所有启用 `mcp_hub` 的 Agent 均默认挂载全部上游 MCP 上游进程，既增加无关工具 schema 开销，也无法在唤醒 Agent 前阻断必需上游故障导致的无效 Token 消耗；非必需上游故障时也缺少脱敏降级提示。
2. **沙箱门控无法安全闭环调用 stdio MCP**：`okron broker serve` 当前仅代理 Streamable HTTP MCP；当启用 `gate_sandbox=auto` 且存在携带 secrets 的 stdio 上游时，门控仍无法通过 Broker 以只读/写授权受控方式访问 stdio 上游。
3. **`okron call` 输出按字符截断且无受控落盘**：现有输出限制按 Unicode 字符数估算而非 UTF-8 字节数，中文/多字节 JSON 仍可能超出字节预算；大结果直接截断也会导致门控脚本 JSON 比对失效。

## What Changes

- **任务级 MCP 按需挂载与唤醒前预检**（`job-scheduling` / `mcp-hub`）：
  - `okron job add` 新增 `--mcp <s1,s2>` 与 `--require-mcp <s1>`，持久化到 `JobDef` 并校验合法性（存在、启用、不含 `__`，且 `require_mcp` 必须是 `mcp` 子集）。
  - `okron mcp serve` 新增 `--servers <s1,s2>` 与 `--require <s1,s2>`，支持按需挂载上游、必需上游失败同步 fail-closed 退出码 `1` 并触发 `mcp_required_unavailable` 告警、非必需上游失败记录脱敏错误并在 `tools/call` 与 `prompts/get` 中返回显式降级提示。
  - 任务执行在门控放行后、唤醒 Agent 前执行必需上游连通与凭据预检；失败时直接记录 `status="error"`、`attempts=0`、`mcp_preflight` 与 `mcp_required_unavailable` 告警，不唤醒 Agent。
  - ACP `hub_servers` 透传 `--servers` / `--require` 并仅按作用域内上游计算 `mcp_digest`；CLI Agent 注入 `OKRON_MCP_SERVERS`。
- **Broker 纳管 stdio MCP 与角色感知强制约束**（`cli-and-service` / `gate-tool-access`）：
  - `okron broker serve` 新增 `stdio_mcp` 操作与常驻子进程池（按 `(spec, merged_secrets.env)` 指纹自动轮转、整请求 `deadline` 控制、断线重连后重检只读性、`STOP` 时排空回收）。
  - `McpSession::connect_with_role` 在配置 `broker_socket` 时将 `stdio` 上游也路由至 Broker（Broker 内部直连 `hub::StdioMcpClient::connect`，严禁递归回调自身）。
  - 无写授权调用时在 Broker 侧执行方法白名单、`read_only` 检查及 `tools/list` annotations 自动补全校验；多行 SSE 响应同样支持 annotations 提取。
- **`okron call` 严格 UTF-8 字节上限与受控落盘**（`gate-tool-access` / `job-scheduling`）：
  - `okron call` 新增 `--output <path>` 与 `--max-output <bytes>`（256..=16_777_216，默认 `OKRON_CALL_MAX_OUTPUT=8192`），统一按 UTF-8 字节数（`.len()`）计量与安全字符边界截断。
  - `--output <path>` 拒绝软链并以 `0600`、`O_NOFOLLOW` 写入完整未截断 JSON，stdout 返回有界摘要与 `artifact_path` / `artifact_bytes`。
  - 未传 `--output` 且成功输出超限时（`OKRON_CALL_SPILL != "0"`），自动落盘至 `runs/<job>/artifacts/`（沙箱内落盘至 `state/call-artifacts/<job>/`，无有效任务名时用 `_adhoc`），绝不直接写入 `runs/<job>/*.json` 以免污染 `okron job logs`。
  - `runs prune` 一并清理受控产物目录并汇报 `artifacts_removed`。
- **可观测性指标扩展**（`ops-observability`）：
  - `okron metrics` 新增 `okron_broker_stdio_mcp_requests_total`、`okron_broker_stdio_mcp_failures_total` 与 `okron_mcp_required_unavailable_total`。

## Impact

- 涉及规格：`job-scheduling`、`mcp-hub`、`cli-and-service`、`gate-tool-access`、`ops-observability`
- 涉及模块：`src/broker.rs`、`src/hub.rs`、`src/call.rs`、`src/jobs.rs`、`src/acp.rs`、`src/agents.rs`、`src/core.rs`、`src/metrics.rs`、`src/cli/{args,job_cmd,mcp_cmd}.rs`
- 兼容性：未传 `--mcp` / `--require-mcp` / `--servers` / `--require` / `--output` / `--max-output` 时保持现有默认行为；版本升至 `v1.1.0`。
