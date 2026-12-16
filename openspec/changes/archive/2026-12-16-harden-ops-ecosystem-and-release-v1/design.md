## Context

`okron` 以本地零 Token 门控为核心，所有状态位于 `$OKRON_HOME`，单二进制无外部运行时依赖。本次变更聚焦生产运维、Webhook 生产化、MCP/ACP 生态与 v1 发布收口。

## Decisions

- **配置存储**：在 `$OKRON_HOME/config.json`（0600）保存 `alert_command`、`runs_keep` 等运维配置；环境变量 `OKRON_ALERT_COMMAND`、`OKRON_RUNS_KEEP` 可覆盖，便于 systemd/launchd 与测试注入。
- **告警钩子**：所有告警统一写入 `log.jsonl`（`kind=alert`），并在配置了命令时以 JSON 行作为 stdin、`OKRON_ALERT_CODE` 作为环境变量同步调用 `/bin/sh -c`（超时 10s），失败不影响主流程。
- **指标与健康**：`okron metrics` 输出 Prometheus 文本格式；Webhook 服务提供回环 `GET /healthz`（JSON）与 `GET /metrics`（Prometheus），仅监听 127.0.0.1。
- **Webhook 过滤与死信**：入队前按事件名/动作/分支/路径/标签/评论内容白名单过滤，被过滤事件返回 202 `{"status":"filtered"}` 且不落库；失败终态记为 `dead` 并保留 payload 与 `attempts`/`last_error`，`okron webhook retry` 重新入队（`attempts+1`）。
- **自动裁剪**：`runs_keep` 默认 200，`0` 表示关闭；在 `tick` 与 Webhook 分发完成后按任务裁剪旧 run record。
- **任务重试**：任务新增 `max_retries`（0..10，默认 0）与 `retry_backoff_s`（0..3600，默认 30），仅对 `error`/`timeout` 状态重试，run record 记录总 `attempts`。
- **MCP 上游超时**：`mcp add` 可选 `--connect-timeout` / `--call-timeout`（秒，写入定义），Hub 优先使用 server 级配置，否则回退 `OKRON_HUB_CONNECT_TIMEOUT`/`OKRON_HUB_CALL_TIMEOUT`；`initialize` 立即响应、上游初始化在后台完成。
- **门控模板**：`okron gate init <template>` 将内置模板写入 `$OKRON_HOME/gates/<name>.py`，模板包含 `basic`（自定义命令）、`git-changes`（仓库变更）、`http-json`（HTTP JSON 变更）等。
- **安全边界**：保持同 UID 策略与审计边界，文档明确非沙箱；不引入跨平台 Windows 支持。
- **发布**：移除 `mcp export` 与 `generated/`；准备 GitHub 开源（README、LICENSE、SECURITY、CI、Release note），保留 Codeup 远端并新增 GitHub remote。

## Risks

- Webhook SQLite 新增列需与旧库兼容，使用 `ALTER TABLE` 迁移并容错缺省字段。
- 告警钩子同步执行可能阻塞失败路径；通过超时限制与“失败不影响主流程”控制影响。
- 过滤规则基于事件 payload 的通用字段，不同代码平台字段差异需在文档中说明并保留 gate 兜底。
