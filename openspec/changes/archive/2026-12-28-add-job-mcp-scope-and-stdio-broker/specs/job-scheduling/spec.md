## ADDED Requirements

### Requirement: 任务级 MCP 按需挂载与唤醒前准入预检

任务定义（`JobDef`）与 `okron job add` MUST 支持可选 `--mcp <s1,s2>`（逗号分隔或重复传入）与 `--require-mcp <s1>` 字段，校验服务器名称匹配 `mcp::name_re()`、不含 `__`、已注册且 `enabled=true`，且当同时配置 `mcp` 时 `require_mcp` 每一项 MUST 属于 `mcp` 子集。配置 `require_mcp` 的任务在门控返回 `run` 后、唤醒 Agent 前 MUST 执行必需上游连通与凭据预检；任一必需上游不可用时 MUST fail-closed 阻断唤醒，直接写入 `status="error"`、`attempts=0` 与 `mcp_preflight` 字段的 run record，并触发 `mcp_required_unavailable` 告警。对 ACP 任务，系统 MUST 将 `mcp` 与 `require_mcp` 透传至 `mcp serve --servers / --require` 且仅按作用域内上游计算 `mcp_digest`；对 CLI 任务，系统 MUST 注入 `OKRON_MCP_SERVERS`（配置了 `mcp` 时）。

#### Scenario: 必需上游不可用时阻断唤醒

- **WHEN** 任务配置 `--mcp core,opt --require-mcp core` 且 `core` 不可连接或凭据缺失，门控返回 `run`
- **THEN** 系统不唤醒 Agent，生成 `status="error"`、`attempts=0` 且包含 `mcp_preflight` 失败明细的 run record
- **AND** 日志记录 `kind=alert, code="mcp_required_unavailable"`

#### Scenario: 非法或越界作用域在注册时拒绝

- **WHEN** 用户执行 `okron job add` 传入未注册/禁用服务器，或 `--mcp a --require-mcp b`
- **THEN** 命令拒绝注册并返回非零退出码

#### Scenario: ACP 按作用域计算指纹与挂载上游

- **WHEN** 任务仅配置 `--mcp alpha` 并绑定启用 `mcp_hub` 的 ACP Agent
- **THEN** 启动 Hub 时携带 `--servers alpha`，且修改无关上游 `beta` 不会导致该任务常驻会话重建

## MODIFIED Requirements

### Requirement: 运行记录自动裁剪

当配置 `runs_keep`（默认 200，0 表示关闭，环境变量 `OKRON_RUNS_KEEP` 可覆盖）大于 0 时，`tick` 与 Webhook 分发完成后 MUST 按任务保留最新 `runs_keep` 条记录并删除更旧记录。`okron runs prune`（及自动裁剪）MUST 同时回收 `runs/<job>/artifacts/` 与 `state/call-artifacts/<job>/` 中的受控 `okron call` 产物文件并在结果中报告 `artifacts_removed`，且不得把产物计入 `okron job logs` 的运行记录列表。

#### Scenario: tick 后自动裁剪

- **WHEN** `runs_keep=2` 且某任务已有 4 条运行记录后执行 `tick`
- **THEN** 该任务 `runs/<job>/` 下仅保留最新 2 条 JSON

#### Scenario: 清理 call 产物不影响运行记录

- **WHEN** 任务存在 `runs/<job>/artifacts/*.json` 与 `state/call-artifacts/<job>/*.json` 并执行 `okron runs prune --keep 1 --max-age-days 0`
- **THEN** 超出保留策略的产物被删除且返回结果包含 `artifacts_removed`
- **AND** `okron job logs <job>` 仅返回真实运行记录
