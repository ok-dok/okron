## 1. 新能力可观测性

- [x] 1.1 `okron doctor` 增加 broker/sandbox 行与 jobs timezone 计数，处理不可达/未配置/后端不可用分支。
- [x] 1.2 `okron metrics` 增加 sandbox/broker gauges 与新日志 counters（含 ok/fail 拆分与 log 只读加载）。
- [x] 1.3 采样请求与 OAuth 自动发现失败写入结构化审计日志。
- [x] 1.4 新增 `observability_new_features` 测试并扩展 `http_sampling`/`oauth_auto_discovery` 断言；更新 README/CHANGELOG 并归档 OpenSpec。
