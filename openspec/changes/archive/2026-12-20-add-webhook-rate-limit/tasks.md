## 1. Webhook 任务级限流与反代模板

- [x] 1.1 任务校验/持久化与 CLI 支持 `webhook_rate_per_min` / `--webhook-rate-per-min`（仅 webhook，0..60000）。
- [x] 1.2 Webhook HTTP 服务增加每任务令牌桶、429 `rate_limited` 响应（含 `Retry-After: 1`）与 `webhook.rate_limited` 审计；未通过验签的请求不扣配额。
- [x] 1.3 新增 `tests/webhook_rate_limit.rs` 覆盖参数校验、验签失败不扣配额、前两次入队/第三次 429、事件不落库、审计与令牌桶补充。
- [x] 1.4 更新 README、CHANGELOG 与 `docs/install.md`（Nginx/Caddy 反代限流模板）并归档 OpenSpec。
