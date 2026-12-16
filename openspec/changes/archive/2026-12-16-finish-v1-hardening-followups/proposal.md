## Why

v1.0 首轮交付后的 review 发现若干生产边界需要补齐：告警钩子在门控/任务锁内同步执行可能阻塞主流程；Webhook 去重记录与终态事件同表裁剪会削弱幂等性；失败事件缺少自动退避重试；路径过滤对 payload 结构覆盖不足；metrics 与 doctor 在只读观测和平台信息上仍有限。

## What Changes

- 告警钩子改为有界后台队列（最多 64 条待处理，单次执行 10s 超时），CLI 退出时短暂 flush；保留 `OKRON_IN_ALERT_HOOK=1` 防递归。
- Webhook 新增独立 `webhook_dedupe` 表并在迁移时回填历史事件；终态裁剪不再删除去重记录。
- Webhook 失败事件支持自动指数退避重试（任务级 `webhook_max_retries` 默认 2、`webhook_retry_backoff_s` 默认 30），耗尽后进入 `dead` 并支持手动重放；队列新增 `next_retry_at` 列调度。
- 扩展路径过滤提取：递归支持 `added/modified/removed`、`files`、`changes` 与 `path/filename/new_path/old_path` 等常见字段。
- `okron metrics` 使用只读任务加载不产生告警/日志副作用；`doctor` 显示 Provider 版本与用户级/系统级服务单元安装位置。

## Capabilities

### Modified Capabilities

- `ops-observability`：异步有界告警队列与只读指标加载。
- `webhook-trigger`：独立去重表、自动退避重试与扩展路径过滤。
- `cli-and-service`：Webhook 重试参数与 doctor 增强。

## Impact

仅本地行为与 SQLite 增量迁移；保持既有 `$OKRON_HOME` 数据与接口兼容。
