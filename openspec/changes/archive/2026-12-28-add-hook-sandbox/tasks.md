## 1. 钩子命令沙箱

- [x] 1.1 重构 `sandbox.rs` 支持 Gate/Hook 两个 scope、`hook_sandbox` 配置/环境变量与 `sandbox::hook_command`，bwrap 支持任意 program+args。
- [x] 1.2 alert_command、notify_command、sampling_command 接入 hook 沙箱；配置非法/后端不可用 fail-closed 并写 `sandbox.hook_failed` 审计，notify 保留重试与 notify_failed。
- [x] 1.3 `sandbox status` 增加 hook 对象；doctor sandbox 行展示 gate/hook；metrics 新增 hook 沙箱 gauges；更新 config/CLI 帮助。
- [x] 1.4 新增 `tests/hook_sandbox.rs` 覆盖配置/status/doctor/metrics、三类钩子 secrets/定义写入拦截与 state 可写、后端缺失 fail-closed。
- [x] 1.5 更新 README/install/SECURITY/CHANGELOG 并归档 OpenSpec。
