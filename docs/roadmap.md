# Okron 演进路线图（v1.1 – v1.3）

本文档沉淀 `okron` 在完成 Rust 单二进制重写（`v1.0.0`）及 P0–P2 安全与运维加固（`v1.0.1+`：HTTP 凭据 Broker、门控与钩子沙箱、HTTP MCP Sampling、OAuth 自动发现、IANA 时区调度、多源 Webhook 限流与文件过滤）之后的下一阶段演进规划，重点吸收同系项目 **`okdo`（5 项能力门面与上下文治理经验）** 与 **`okom`（3 项可信边界、故障隔离与原生协议经验）** 的硬核设计。

---

## 一、演进总原则（架构护栏）

1. **交接为主、桥接为辅**：`okron` 坚决不内置大模型推理循环或业务知识/记忆主权，始终专注**「确定性前置零 Token 门控 + 多宿主触发交接 + 薄而可审计的工具与凭据治理层」**。
2. **单二进制零外部运行时依赖**：所有新能力继续收敛在单一 Rust 原生可执行文件中，不引入 Python / Node 运行时依赖。
3. **默认向后兼容、按需渐进开启**：存量 `~/.okron` 状态文件、`agent` / `gate` MCP profile、CLI 参数与退出码保持 100% 兼容；更严格的隔离或紧凑门面通过新 profile 或显式配置项启用。
4. **OpenSpec + 端到端实机验证驱动**：每项迭代均遵循「OpenSpec 提案与严格校验 → 实现 → 单元/集成与真实 Provider 端到端测试 → 代码 Review → 文档与归档」闭环。

---

## 二、跨项目借鉴来源对照表

| 编号 | 能力主题 | 借鉴来源 | 解决 `okron` 当前的核心痛点 | 规划阶段 |
|---|---|---|---|---|
| R1 | **必需 vs 可选 MCP 上游分级与优雅降级（`required`）** | `okom` | 关键 MCP 失联时 Agent 仍被唤醒空烧 Token；非关键增强工具离线时缺少脱敏降级引导 | `v1.1` |
| R2 | **紧凑发现/调用门面（`--profile compact` / `gate-compact`）** | `okdo` | 多 MCP 上游挂载后全量工具 schema 挤占宿主上下文，弱模型工具选择准确率下降 | `v1.1` |
| R3 | **大结果落盘与摘要投影（Artifact Spillover & Digest）** | `okdo` | `okron call` 超 8192 字符时直接截断丢弃尾部数据，既可能丢失关键字段又缺乏原文留存 | `v1.1` |
| R4 | **MCP 健康账本、TTL 缓存与 `[stale]` 状态标记** | `okdo` | `doctor --probe` 仅为瞬时探测，Hub 与 `metrics` 缺少持久化的上游健康度与过期退避视图 | `v1.1` |
| R5 | **全传输凭据 Broker（扩展托管 stdio MCP + 跨 UID 模式）** | `okdo` | 当前 Broker 仅覆盖 HTTP MCP；开启 `gate_sandbox` 后沙箱内无法通过 `okron call` 调带凭据的 stdio MCP | `v1.2` |
| R6 | **`cleanup_unconfirmed` 与 `audit_unavailable` 故障隔离态** | `okom` | 子进程树回收未确认时若继续复用槽位存在残留隐患；高敏写操作需保证“审计先落盘再放行” | `v1.2` |
| R7 | **严格写工具判定与带外一次性审批令牌（`okron approve`）** | `okdo` | 未标注 `readOnlyHint` 的未知工具可能漏判；高风险写操作缺少绑定参数哈希的人工单次放行机制 | `v1.2` |
| R8 | **`codex app-server` 原生协议适配与动态工具治理** | `okom` | `codex` 预设目前仅走 `codex exec` CLI，不支持会话复用、Webhook `replace` 取消与细粒度权限拦截 | `v1.3` |

---

## 三、分阶段演进路线

### 阶段一（`v1.1`）：MCP 上下文经济性与依赖韧性分级

目标：在不改变安全心智的前提下，直接降低多工具场景下的 Token 开销与上游故障时的无效唤醒成本。

#### 1.1 必需 / 可选 MCP 上游分级与优雅降级（源自 `okom`）
- **配置与 CLI**：
  - `okron mcp add <name> ... [--required]`（默认 `required: false`，保持现有容错启动兼容）；
  - `okron job add <name> ... [--require-mcp <server>...]` 支持按任务声明强依赖的 MCP 上游。
- **运行期语义**：
  - **唤醒前准入拦截（`required=true`）**：在 `tick`、`job run` 或 `webhook` 准备唤醒 Agent 前（以及 Hub 初始化必需上游时），若声明为必需的 MCP 上游连接失败、凭据缺失或处于隔离态，**直接 fail-closed 阻断本次唤醒**，记录 `mcp_required_unavailable` 告警与任务失败状态，避免拉起大模型空耗一轮冷启动 Token。
  - **可选工具优雅降级（`required=false`）**：可选增强型上游离线或超时时，不阻断主流程；当 Agent 调用该上游工具时，Hub 返回脱敏的非致命降级引导（告知该可选工具暂时不可用，请基于其余可用工具或已有上下文继续处理，绝不泄露本机命令、内部 URL 或凭据错误原文）。
- **涉及模块**：`src/mcp.rs`、`src/jobs.rs`、`src/hub.rs`、`src/cli.rs`。

#### 1.2 紧凑发现 / 调用门面 Profile（源自 `okdo`）
- **CLI 与挂载**：`okron mcp serve --profile compact`（读写全量）与 `--profile gate-compact`（严格只读），同时允许 `okron agent add --mcp-hub compact|gate-compact`。
- **两级披露协议**：
  - `tools/list` 仅暴露两个低开销元工具：
    1. `okron__search`：按关键字 / 上游名检索可用工具，返回精简工具名、一句话描述与只读标记，并支持 `detail=true`（或 `inspect`）按需拉取单个工具的完整 `inputSchema`；
    2. `okron__call`：传入 `tool: "<server>__<tool>"` 与 `arguments` 路由至对应上游执行（在 `gate-compact` 下复用严格只读拦截）。
  - 原有 `agent` 与 `gate` profile 原样保留，供工具数量少或 prompt cache 命中率高的长会话继续使用原生直出 schema。
- **涉及模块**：`src/hub.rs`、`src/acp.rs`、`src/agents.rs`、`src/cli.rs`。

#### 1.3 大结果落盘与摘要投影（源自 `okdo`）
- **行为升级**：
  - 当 `okron call`（以及可选开启落盘的 Hub `okron__call`）返回结果超过 `OKRON_CALL_MAX_OUTPUT`（默认 8192 字符）时，不再简单丢弃尾部内容，而是将完整原始 JSON 原子写入 `$OKRON_HOME/state/artifacts/<ts>-<short_sha256>.json`（权限 `0600`）。
  - 标准输出返回紧凑摘要信封：包含 `truncated: true`、`artifact_path`、`artifact_bytes`、`artifact_sha256` 以及头部预览片段；门控脚本或受控进程可按需流式/分段读取落盘文件。
- **生命周期清理**：`runs prune`、自动留存清理与 `doctor` 同步纳管 `state/artifacts/`（按保留条数与 `runs_max_age_days` 回收过期产物）。
- **涉及模块**：`src/call.rs`、`src/hub.rs`、`src/jobs.rs`、`src/cli.rs`。

#### 1.4 MCP 健康账本与 TTL / `[stale]` 状态（源自 `okdo`）
- **状态账本**：Hub 连接/重连与 `okron doctor --probe` 将每个上游的健康快照（`status: healthy|degraded|unreachable`、`checked_at`、`ttl_s`、`latency_ms`、`tool_count`、脱敏 `last_error_code`）更新至 `$OKRON_HOME/state/mcp-health.json`（`0600`）。
- **观测与退避**：
  - `okron mcp list` 与 `okron doctor` 直接展示各上游新鲜度（超过 TTL 标注 `[stale]`）；
  - `okron metrics` 导出每个上游的健康 gauge 与最近探测耗时；
  - `compact` 门面的 `okron__search` 对处于瞬时退避期的可选上游标注 `[stale/offline]`，引导模型避开故障工具。
- **涉及模块**：`src/mcp.rs`、`src/hub.rs`、`src/metrics.rs`、`src/cli.rs`。

---

### 阶段二（`v1.2`）：强安全边界、故障隔离态与写操作受控审批

目标：把“同 UID 策略边界”推进到可支撑半可信门控脚本、多类型 MCP 凭据全外置与关键写操作防混淆代理的企业级边界。

#### 2.1 全传输凭据 Broker（扩展覆盖 stdio MCP + 跨 UID 部署）（源自 `okdo`）
- **stdio MCP 纳入 Broker**：
  - 扩展 `okron broker serve` 协议，除 `http_mcp` 外新增 `stdio_mcp`（支持 `list_tools` / `call_tool` / `resources` / `prompts` 请求转发）；
  - 由 Broker 在沙箱外统一读取 `secrets/<server>.json`、注入环境变量并托管/回收 stdio MCP 子进程；
  - 开启 `broker_socket` + `gate_sandbox=auto` 时，沙箱内的门控脚本执行 `okron call <stdio-server> <tool>` 自动经 `broker.sock` 完成调用，彻底打通**“门控禁读 `secrets/` 但仍能受控调用全部 stdio/HTTP MCP”**的闭环。
- **跨 UID 强隔离部署支持**：
  - 支持在 Broker 配置中声明允许连接的客户端 UID 白名单（如 `broker_allowed_uids`）与受控 socket 目录权限指南，使管理员可将 `okron broker serve` 与 `secrets/` 运行在独立系统账号或独立容器中，与运行门控/Agent 的账号彻底物理隔离。
- **涉及模块**：`src/broker.rs`、`src/hub.rs`、`src/call.rs`、`src/sandbox.rs`、`SECURITY.md`。

#### 2.2 `cleanup_unconfirmed` 与 `audit_unavailable` 故障隔离态（源自 `okom`）
- **进程清理确认与 `quarantined` 隔离态**：
  - 在 ACP 运行时（`acp.rs`）、stdio MCP 管理（`hub.rs` / `broker.rs`）及门控执行（`gate.rs`）回收子进程组（`SIGTERM` → `SIGKILL`）后，显式核验进程组存活状态（`killpg(pgid, 0)` == `ESRCH`）与管道关闭情况；
  - 若出现无法确认回收的僵尸/脱离进程（`cleanup_unconfirmed`），将该常驻会话槽位（如 `webhook serve` 中对应任务的 `AcpRunner`）或 Broker 上游槽位标记为 **`quarantined`（隔离态）**，写入高优告警 `process_cleanup_unconfirmed` 与 `okron_quarantined_slots` 指标，**严禁在未确认清理的现场上继续复用会话或静默重放任务**，直至复检确认进程消亡或管理员显式恢复。
- **审计优先放行（Audit-First Fail-Closed）**：
  - 新增 `strict_audit=true|false`（写操作默认可开启严格模式）：对所有写类调用（`okron call --allow-write`、Hub 写工具转发、审批令牌消费），必须在审计记录成功写入并 `fsync` 确认后才执行/向客户端返回结果；
  - 若审计日志不可写或磁盘满（`audit_unavailable`），立即进入写操作熔断拒绝态，绝不发生“执行了外部写操作却无迹可查”的静默漏记。
- **涉及模块**：`src/acp.rs`、`src/core.rs`、`src/webhook.rs`、`src/hub.rs`、`src/broker.rs`、`src/call.rs`、`src/metrics.rs`。

#### 2.3 严格写工具判定与带外一次性审批令牌（源自 `okdo`）
- **严格只读判定模式与显式写白名单**：
  - 新增 MCP 级/全局策略 `strict_read_only`：启用后不再把“缺少 `readOnlyHint` 且名字不像写动词”的未知工具默认当只读，凡未显式声明 `annotations.readOnlyHint == true` 或带有 `destructiveHint == true` 的工具一律归入写类；
  - 支持任务级与 Agent 级 `mcp_write_allow`（如 `github__create_issue`、`linear__update_*`），把“整库 `--allow-write`”收窄到具体工具白名单。
- **带外一次性审批（Out-of-Band Single-Use Approval）**：
  - 对标记为需审批的高危写工具，首次触发时不直接执行，而是在 `$OKRON_HOME/state/approvals/` 生成 `0600` 待审批单（绑定 `job`、`server`、`tool`、`canonical_args_sha256` 与 `expires_at`），通过 `alert_command` 发出待审批通知并返回 `approval_required`；
  - 管理员核对摘要后通过 `okron approve <id>`（或签发单次令牌）批准，令牌仅限同任务、同工具、同参数摘要单次原子消费，过期或篡改参数即拒绝。
- **涉及模块**：`src/mcp.rs`、`src/call.rs`、`src/hub.rs`、`src/jobs.rs`、`src/cli.rs`。

---

### 阶段三（`v1.3`）：一等 Provider 协议纵深扩展

目标：将 `okom` 已验证的原生协议适配能力引入 `okron`，消除 CLI 模式在会话取消、热复用与工具治理上的短板。

#### 3.1 `codex app-server` 原生协议适配与预设 `codex-app`（源自 `okom`）
- **背景**：当前 `codex` 预设基于 `codex exec "{{prompt}}"` 一次性子进程，无法用于 Webhook `after_agent=replace` 运行中取消替换，也无法在会话层统一拦截权限请求或按需注入动态工具。
- **设计要点**：
  - 新增 `protocol = "codex-app"`（及内置预设 `codex-app` → `codex app-server`）：复用 `okron` 行分隔 JSON-RPC 传输与进程组管理，实现 `initialize` → `thread/start` → `turn/start` → `turn/interrupt` 状态机及兼容性指纹校验；
  - **权限与工具桥接**：将未授权的原生宿主权限请求统一按 `permission_policy` / `permission_allow` 审批或拒绝；当配置 `--mcp-hub gate|agent|compact` 时，既支持标准 MCP 注入，也支持映射为 `codex app-server` 动态工具（`item/tool/call`）直连 `okron` Hub / Broker；
  - **常驻复用与替换取消**：接入 `webhook serve` 常驻运行器，支持同线程多轮复用与新事件到达时的 `turn/interrupt` 优雅取消（`status=replaced`）；
  - **实机验证**：在 `tests/real_cli_providers.rs` / `tests/real_acp_providers.rs` 中基于本地 mock Responses 服务完成本机 Codex CLI `app-server` 全链路端到端验收。
- **附加生态补齐**：
  - 待测试环境安装 `qodercli` 后补齐 `qoder-acp` 实机端到端验收；补齐 `hermes` CLI 预设的本地 mock 实机回归。
- **涉及模块**：`src/agents.rs`、`src/acp.rs`（或独立 `src/codex_app.rs`）、`src/permissions.rs`、`src/webhook.rs`、`docs/providers.md`。

---

## 四、OpenSpec 变更拆解建议

后续进入开发时，建议按以下独立 OpenSpec change 依次推进，保持每次变更粒度清晰、易于 Review 与回滚：

| 顺序 | 建议 OpenSpec Change ID | 对应路线项 | 影响的 OpenSpec Specs |
|---|---|---|---|
| 1 | `add-mcp-required-tier-and-health-ledger` | R1 + R4 | `mcp-hub`、`job-scheduling`、`ops-observability` |
| 2 | `add-compact-mcp-facade-and-artifact-spillover` | R2 + R3 | `mcp-hub`、`gate-tool-access`、`acp-runtime`、`ops-observability` |
| 3 | `extend-broker-to-stdio-mcp` | R5 | `mcp-hub`、`gate-tool-access`、`cli-and-service` |
| 4 | `add-process-quarantine-and-audit-fail-closed` | R6 | `acp-runtime`、`webhook-trigger`、`mcp-hub`、`ops-observability` |
| 5 | `add-strict-write-policy-and-oob-approval` | R7 | `gate-tool-access`、`mcp-hub`、`cli-and-service` |
| 6 | `add-codex-app-server-protocol` | R8 | `agent-harness`、`acp-runtime`、`webhook-trigger` |
