## 1. 调度与可靠性

- [x] 1.1 `parse_cron` 支持常用 Cron 宏并测试。
- [x] 1.2 新增 `runs_max_age_days` 配置与 `runs prune --max-age-days`，tick/Webhook 自动裁剪应用年龄阈值。
- [x] 1.3 `notify_command` 重试 3 次并在失败时 `emit_alert("notify_failed")`。

## 2. 门控工具链

- [x] 2.1 `okron check --env K=V` 支持额外环境变量注入。
- [x] 2.2 新增 `rss-atom` 模板并接入 `gate init`。

## 3. 验证

- [x] 3.1 新增 scheduling_tools 测试，全量测试与 OpenSpec 校验通过并归档。
