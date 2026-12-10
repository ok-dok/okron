# Tasks

## 1. 协议层

- [x] 1.1 新增 `src/okron/acp/`：JSON-RPC 2.0 over stdio，支持行长度上限、pending 请求、通知、server→client 请求与进程退出清理
- [x] 1.2 实现 `initialize` / `session/new` / `session/set_mode` / `session/prompt` / `session/cancel`
- [x] 1.3 实现 `session/update` 路由与 `Turn` 事件缓冲（message/thought/tool_call/plan）
- [x] 1.4 实现默认 `read`、`write`、`bypass` 三种权限策略，处理 `session/request_permission`

## 2. Agent runtime

- [x] 2.1 新增 `src/okron/runtime.py`：`run_acp(agent, prompt, ...)` 返回与 CLI 相同的 run 结果形状
- [x] 2.2 将 `agents.spawn()` 按 `protocol` 分派；`protocol=cli` 行为不变
- [x] 2.3 扩展 agent 定义校验与 CLI：`--protocol`、`--permission-mode`、`--permission-policy`
- [x] 2.4 新增 `hermes-acp`、`qoder-acp` preset，保留现有 CLI preset

## 3. 调度与记录

- [x] 3.1 `jobs.run_job()` 在 run record 写入 `protocol`、`session_id`、`stop_reason`
- [x] 3.2 超时映射为 `status=timeout`、`exit=124`，并回收整个 Provider 进程组
- [x] 3.3 缺少 ACP Provider/命令失败时写 `status=error`，不抛出未捕获异常

## 4. 测试

- [x] 4.1 新增 `tests/fixtures/fake_acp.py`，真实处理 initialize/session/prompt/update/permission/cancel
- [x] 4.2 测试 ACP 成功执行、message/tool 事件与 run record 字段
- [x] 4.3 测试默认 `read` 拒绝 edit，`write` 允许 edit，`bypass` 允许未知工具
- [x] 4.4 测试 `Turn.cancel()` 后同一 session 再次 prompt 可用
- [x] 4.5 测试 ACP 超时、进程退出、非法协议与 CLI 回归

## 5. 规格与文档

- [x] 5.1 新增 `specs/acp-runtime/spec.md`，更新 `specs/agent-harness/spec.md` 与 `specs/job-scheduling/spec.md`
- [x] 5.2 README 增加 ACP 选择、权限策略与 Hermes/Qoder 示例
- [x] 5.3 CHANGELOG 增加 0.12.0 段
- [x] 5.4 运行 `openspec validate add-acp-runtime --strict`、`ruff check src tests`、`mypy` 与 `pytest`

## Workflow follow-up

- 全部任务完成后归档 `add-acp-runtime`
- 后续 change `add-webhook-trigger` 使用本变更的 `AcpSession.cancel()` / 同 session `prompt()` 实现 `after_agent=replace`