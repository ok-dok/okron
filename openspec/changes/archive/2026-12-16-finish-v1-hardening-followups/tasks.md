## 1. 运维观测加固

- [x] 1.1 告警钩子改为有界后台队列 + CLI flush + 递归保护。
- [x] 1.2 `okron metrics` 改为只读加载任务定义；`doctor` 输出 Provider 版本及 systemd/launchd 用户/系统单元状态。

## 2. Webhook 幂等与自动重试

- [x] 2.1 独立 `webhook_dedupe` 表与历史回填，终态裁剪后旧事件仍拒绝重放。
- [x] 2.2 失败事件按任务级 `webhook_max_retries` / `webhook_retry_backoff_s` 自动指数退避重试，耗尽后 `dead`。
- [x] 2.3 扩展路径过滤提取常见 payload 结构并补回归测试。

## 3. 验证与归档

- [x] 3.1 全量测试、clippy、OpenSpec 严格校验通过并归档。
