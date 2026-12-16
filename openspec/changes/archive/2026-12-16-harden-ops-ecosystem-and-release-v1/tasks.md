## 1. 运维 Observability 与告警

- [x] 1.1 新增 `config.json` 配置存储与 `okron config show|set|unset`（支持 `alert_command`、`runs_keep`，环境变量覆盖）。
- [x] 1.2 统一告警函数 `core::emit_alert`：写 `log.jsonl` 并在配置 `alert_command` 时调用本地钩子；接入断路器、Webhook 失败与配置缺陷告警。
- [x] 1.3 新增 `okron metrics` Prometheus 输出，并扩展 `doctor`（告警配置、runs、服务单元、Provider 可用性）。

## 2. 调度与 Webhook 生产化

- [x] 2.1 任务新增 `max_retries` / `retry_backoff_s` 重试退避，CLI `--max-retries` / `--retry-backoff` 校验与文档。
- [x] 2.2 `tick` 与 Webhook 分发后按 `runs_keep` 自动裁剪运行记录。
- [x] 2.3 Webhook 事件过滤（事件/动作/分支/路径/标签/评论）与 CLI `--filter-*` 参数。
- [x] 2.4 Webhook 死信（`dead`、`attempts`、`last_error`、保留 payload）与 `okron webhook retry` 重放。
- [x] 2.5 Webhook `GET /healthz` 与 `GET /metrics` 回环端点。

## 3. MCP / Agent / Gate 生态

- [x] 3.1 MCP server 定义支持 `--connect-timeout` / `--call-timeout`，Hub 优先使用并在失败日志中带上配置。
- [x] 3.2 新增 `okron gate init <template>` 内置门控模板库并文档说明。
- [x] 3.3 补充 Provider 兼容矩阵文档与权限/同 UID 安全边界文档；增加权限边界回归测试。

## 4. v1 发布收口与开源

- [x] 4.1 移除已弃用 `mcp export` 及 `generated/` 逻辑，更新 CLI 帮助与文档。
- [x] 4.2 更新 CHANGELOG/README/安装文档与 SECURITY 说明；`make check`、OpenSpec 严格校验全通过。
- [x] 4.3 打 `v1.0.0` 标签并推送 GitHub 公开仓库（保留 Codeup remote）。
