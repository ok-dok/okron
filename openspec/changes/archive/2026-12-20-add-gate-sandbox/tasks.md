## 1. 门控执行沙箱

- [x] 1.1 新增 `src/sandbox.rs`：`gate_sandbox` 模式解析、后端探测、macOS SBPL profile 与 Linux bwrap 参数构造、fail-closed。
- [x] 1.2 新增配置键 `gate_sandbox` 校验、`OKRON_GATE_SANDBOX` 覆盖与 `okron sandbox status` 命令。
- [x] 1.3 `gate::run_gate_script` 集成沙箱包装，非法配置或后端缺失时返回明确错误且不执行脚本。
- [x] 1.4 新增 `tests/sandbox_gate.rs` 覆盖配置校验/status、secrets 与定义写入拦截、state 可写、内置模板与 `okron call` 兼容、后端缺失 fail-closed。
- [x] 1.5 更新 README、安装文档、SECURITY、CHANGELOG 并归档 OpenSpec 变更。
