## 1. 实机 CLI Provider 测试与矩阵

- [x] 1.1 新增 `tests/real_cli_providers.rs`：`OKRON_REAL_CLI_TESTS=1` 门控、二进制缺失跳过、本地 mock Anthropic/Responses SSE 服务与隔离 HOME/CODEX_HOME。
- [x] 1.2 通过 okron 预设与实际 `agent test --exec` 验证 Claude Code 与 Codex CLI 的 argv 提示词、stdout 采集、退出码与请求体；不读取宿主登录态、不发起付费调用。
- [x] 1.3 实际运行 `OKRON_REAL_CLI_TESTS=1 cargo test --test real_cli_providers -- --nocapture` 并确认通过；`make check` 在默认模式下通过。
- [x] 1.4 更新 `docs/providers.md` 矩阵（Claude/Codex 已验证、Hermes 版本、qodercli 环境阻塞）与 CHANGELOG，归档 OpenSpec。
