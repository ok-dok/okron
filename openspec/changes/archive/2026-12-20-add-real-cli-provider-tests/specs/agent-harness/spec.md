## ADDED Requirements

### Requirement: 可门控的实机 CLI Provider 端到端验证

测试套件 MUST 提供 `tests/real_cli_providers.rs` 覆盖 `claude` 与 `codex` 两个内置 CLI 预设的实机端到端链路。测试 MUST 仅在环境变量 `OKRON_REAL_CLI_TESTS=1` 时执行，缺省跳过；本机缺少对应可执行文件时 MUST 跳过并说明原因。测试 MUST 通过 `okron agent add --preset claude|codex` 注册（可使用真实二进制绝对路径）并通过 `okron agent test --exec --prompt <唯一提示词>` 执行真实 CLI 进程；不得读取或修改宿主用户登录态，不得访问外部模型 API 或产生付费调用，模型请求 MUST 指向本地 mock HTTP 服务。Claude 测试 MUST 使用 `--bare`、隔离 `HOME`/`CLAUDE_CONFIG_DIR` 与 `ANTHROPIC_BASE_URL` 指向本地 mock Anthropic Messages SSE 服务；Codex 测试 MUST 使用隔离 `CODEX_HOME` 配置 mock provider（`wire_api="responses"`、本地 `base_url`、dummy `env_key`）并指向本地 mock Responses SSE 服务。测试 MUST 断言：`okron agent test --exec` 的最终 summary `status=ok`、`exit=0`、采集到的 stdout 包含 mock 回复文本，且 mock 服务收到的请求路径正确并包含唯一提示词。`docs/providers.md` 的矩阵 MUST 如实记录 Claude/Codex 的验证方式与版本，以及缺少 `qodercli` 的环境阻塞。

#### Scenario: 默认测试套件不触发实机 CLI

- **WHEN** 未设置 `OKRON_REAL_CLI_TESTS=1` 运行测试
- **THEN** 实机 CLI 测试跳过，不启动 Claude/Codex 进程

#### Scenario: 显式开启后 Claude 与 Codex 端到端通过

- **WHEN** 设置 `OKRON_REAL_CLI_TESTS=1` 且本机存在 `claude` / `codex` 时运行 `real_cli_providers`
- **THEN** 测试以隔离配置和本地 mock API 真实执行两个 CLI
- **AND** summary 为 `status=ok`、`exit=0`、stdout 含 mock 回复，本地 mock 收到含提示词的请求
- **AND** 不读取宿主凭据且不产生外部网络或付费调用
