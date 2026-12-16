## Why

`okron v1.0.0` Rust 单二进制已具备门控、调度、ACP/MCP 与 Webhook 基础能力，但投入日常/团队使用前仍缺少生产运维闭环（统一告警、指标与健康检查、run 自动清理、任务重试、doctor 体检）、Webhook 生产化能力（事件过滤、死信与重放）、以及面向生态的模板/兼容性验证；同时 v1 发布前需要清理已弃用入口并准备 GitHub 开源发布面。

## What Changes

- 新增 `okron config` 配置存储与统一告警命令钩子（`alert_command`、`runs_keep`），将断路器打开、Webhook 失败等告警统一送往本地日志与外部命令。
- 新增 `okron metrics` Prometheus 指标输出，以及 Webhook HTTP `GET /healthz` / `GET /metrics` 端点；扩展 `doctor` 对环境、服务单元、告警与 Provider 可用性的体检。
- 调度器在 `tick` / Webhook 分发后按配置自动裁剪 `runs/`；任务支持 `max_retries` / `retry_backoff_s` 瞬时失败重试。
- Webhook 支持事件过滤（事件名、动作、分支、路径、标签、评论内容）、失败事件死信状态与 `okron webhook retry` 重放，并保留已有签名验签、去重与替换策略。
- MCP Hub 支持按上游配置连接/调用超时、上游失败可观测字段与工具缓存元数据；提供内置门控模板库（`okron gate init <template>`）。
- 强化 ACP/CLI 边界：保留同 UID 策略模型并明确边界，补充 Provider 预设与兼容矩阵文档/可选实机测试，完善权限与审计文档。
- 发布收口：移除已弃用的 `mcp export` 与 `generated/` 写入逻辑，更新 README/CHANGELOG/docs，打 `v1.0.0` 标签并推送到 GitHub 开源仓库（当前仅支持 macOS/Linux，Windows 列为后续）。

## Capabilities

### New Capabilities

- `ops-observability`：统一告警钩子、配置存储、Prometheus 指标、健康检查与增强 doctor。

### Modified Capabilities

- `job-scheduling`：任务重试/退避、runs 自动清理与调度可观测字段。
- `webhook-trigger`：事件过滤、死信与重放、健康/指标端点。
- `mcp-hub`：按上游超时配置与失败可观测性、延迟初始化行为写入规格。
- `cli-and-service`：新增 config/metrics/gate 模板命令，移除 v1 弃用命令，发布与平台边界。
- `agent-harness` / `acp-runtime`：Provider 兼容矩阵、ACP/CLI 边界与权限策略文档化。

## Impact

仅影响 `okron` 自身源码、测试、文档与发布流程；保持 `$OKRON_HOME` 原有目录、JSON 定义、`webhook.sqlite3` 与既有环境变量兼容（SQLite 增量为自动迁移列）。当前版本继续仅支持 macOS/Linux。
