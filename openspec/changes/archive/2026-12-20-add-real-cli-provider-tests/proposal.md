## Why

Provider 兼容矩阵中 Claude 与 Codex CLI 仅有预设与版本输出，没有可复现的实机端到端测试；ACP 侧已有本地 mock 模型端点的实机进程测试，CLI 侧需要同等验证提示词投递、stdout 采集、退出码与预设注册链路，同时避免读取宿主登录态或产生外部付费调用。

## What Changes

- 新增 `tests/real_cli_providers.rs`：
  - 通过 `OKRON_REAL_CLI_TESTS=1` 显式开启，缺少 `claude`/`codex` 二进制时跳过；
  - 通过 `okron agent add --preset claude|codex` 注册并用 `okron agent test --exec` 真实拉起 CLI；
  - Claude 使用隔离 `HOME`/`CLAUDE_CONFIG_DIR`、`--bare`、`ANTHROPIC_BASE_URL` 指向本地 mock Anthropic SSE 服务；
  - Codex 使用隔离 `CODEX_HOME` 的 mock provider（`wire_api="responses"`）与本地 mock OpenAI Responses SSE 服务；
  - 断言 stdout 采样文本、请求路径/请求体包含 prompt、summary `status=ok`/`exit=0`，不读取宿主凭据且无外部付费调用。
- 更新 `docs/providers.md` 矩阵：Claude/Codex 标记实机 CLI E2E 已验证（含版本与隔离方式），`hermes-acp` 版本更新，`qoder-acp` 记录本机未安装 `qodercli` 的环境阻塞；更新 CHANGELOG。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `agent-harness`：新增可门控且隔离宿主凭据的实机 CLI Provider 验证契约。

## Impact

仅新增测试与文档，不改变运行时行为。默认 `make check` 下实机 CLI 测试跳过；显式执行环境变量并在本机存在二进制时运行。
