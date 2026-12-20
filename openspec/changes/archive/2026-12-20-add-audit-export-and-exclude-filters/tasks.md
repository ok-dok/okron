## 1. 审计日志导出

- [x] 1.1 实现 `audit` 模块：轮转日志按时间顺序读取、时间/字段过滤、limit 与 pretty 输出。
- [x] 1.2 新增 `okron audit export` CLI 与时间/名称参数校验。

## 2. Webhook 排除过滤

- [x] 2.1 `event_matches_filter` 重构为统一正反向规则判定，新增 `exclude_*` 六类字段。
- [x] 2.2 `job add` 新增 `--exclude-event/action/branch/path/label/comment` 并通过定义校验。

## 3. 验证与归档

- [x] 3.1 新增 audit_ops 与过滤排除回归测试；全量测试与 OpenSpec 校验通过并归档。
