## Why

Webhook 服务目前只有连接数上限，缺少按任务维度的请求速率限制；单个任务被高频事件刷入队列时可能挤占工作线程与队列空间。公网部署也缺少可直接套用的反向代理限流模板。

## What Changes

- 任务定义新增 `webhook_rate_per_min`（0..60000，默认 0 不限；仅用于 webhook 任务）与 CLI `--webhook-rate-per-min`。
- Webhook 服务为每个任务维护固定容量令牌桶（容量 = 每分钟令牌数，按时间线性补充）；验签通过且任务启用后扣减令牌，超限返回 `429 {"status":"rate_limited"}` + `Retry-After: 1` 且不入队，写 `webhook.rate_limited` 审计；验签失败/未启用/非法请求不消耗配额。
- `docs/install.md` 增加 Nginx `limit_req` 与 Caddy 反向代理模板，强调保留签名头、限制请求体与仅回环转发。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `webhook-trigger`：任务级令牌桶限流、429 响应与计量。
- `job-scheduling`：`webhook_rate_per_min` 配置与校验。

## Impact

- 默认 0 不改变现有行为；限流状态保存在 Webhook 服务进程内存中，重启后重置。代理模板仅文档变更。
