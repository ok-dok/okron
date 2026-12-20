# Agent Provider 兼容矩阵

`okron` 通过两种协议驱动 Agent：**ACP**（推荐，支持会话复用、取消与权限请求）和 **CLI**（兼容任意本地命令）。当前发布（v1.0.0）仅支持 **macOS 与 Linux**。

## 内置预设与验证状态

| 预设 | 协议 | 启动命令 | 验证状态 | 说明 |
|---|---|---|---|---|
| `opencode-acp` | ACP | `opencode acp` | ✅ 实机端到端已验证（OpenCode v2.5.1） | 权限请求、`--mcp-hub gate` 只读工具、`session/cancel`、`session/load` 均已通过本机真实进程测试 |
| `hermes-acp` | ACP | `hermes acp` | ✅ 实机端到端已验证（Hermes v1.0.4+1498.ge84079c，commit `e84079c`） | 通过 `tool_search` / `tool_call` 桥接 MCP Hub；会话复用、取消替换与跨进程 `session/load` 已通过。宿主自身仍有 5s editor MCP `connect_timeout`，okron 已通过即时 `initialize` 缓解握手超时 |
| `qoder-acp` | ACP | `qodercli --acp` | ⚠️ 环境阻塞：本机未安装 `qodercli`，尚未实机验证 | 安装并登录后可按同一测试方式补充矩阵 |
| `claude` | CLI | `claude -p "{{prompt}}"` | ✅ 实机 CLI 端到端已验证（Claude Code v2.1.352，本地 mock Anthropic API） | 通过 `okron agent add --preset claude` 注册（测试附加 `--bare --model mock-model`）并执行 `okron agent test --exec`；隔离 `HOME`/`CLAUDE_CONFIG_DIR` 与 `ANTHROPIC_BASE_URL`，验证 argv 提示词投递、stdout 采集与进程退出。CLI 模式不经过 `session/request_permission`，权限边界由 CLI 自身负责；测试不读取宿主登录态、不发起付费调用 |
| `codex` | CLI | `codex exec "{{prompt}}"` | ✅ 实机 CLI 端到端已验证（Codex CLI v0.179.0，本地 mock Responses API） | 通过 `okron agent add --preset codex` 注册并执行 `okron agent test --exec`；使用临时 `CODEX_HOME` 配置 mock provider（`wire_api="responses"`）与本地 `base_url`，验证 argv 提示词投递与 stdout 采集；不读取宿主配置、不发起付费调用 |
| `hermes` | CLI | `hermes chat -q "{{prompt}}"` | ⚠️ 仅内置预设，未纳入真实环境 E2E | 本轮仅验证 `hermes acp` 真实链路；CLI 模式权限边界由 CLI 自身负责 |
| `echo` | CLI | `/bin/cat` | ✅ 自动化测试夹具 | 测试用 |

> 实机测试说明：
> - ACP：`tests/real_acp_providers.rs` 在本机存在 `opencode` / `hermes` 二进制时会真实运行（模型端点使用本地 mock HTTP 服务），精简 CI 容器中自动跳过；当前 CI 矩阵覆盖 Linux 与 macOS 的基础测试。
> - 实机 CLI：`tests/real_cli_providers.rs` 覆盖 `claude` 与 `codex`，默认跳过；执行 `OKRON_REAL_CLI_TESTS=1 cargo test --test real_cli_providers -- --nocapture` 时，若本机存在对应二进制则用隔离配置 + 本地 mock API 真实拉起 CLI 并验证 `okron agent test --exec`。测试不读取或修改宿主登录态，不产生外部付费调用。
> - `qodercli` 当前未安装，待环境具备后再补充实机矩阵。

## 接入自定义 Provider

- **ACP**：`okron agent add <name> --protocol acp --command <cmd> --args ... --permission-policy read|write|auto|bypass [--permission-allow ...] [--mcp-hub gate|agent]`。启动参数、`cwd`、`env` 支持 `{{job}}` / `{{run_id}}` / `{{gate_context}}` 单遍模板展开。
- **CLI**：`okron agent add <name> --command <cmd> --args ... [--prompt-mode argv|stdin]`。提示词放入 argv 或 stdin，不经过 shell 解释。旧式 `mcp_target` / `generated/` 导出已移除，CLI Agent 需通过 MCP Hub 或自身配置接入工具。
- **HTTP/stdio MCP**：`okron mcp add <name> --command ... --args ...` 或 `--url ...`，可选 `--connect-timeout` / `--call-timeout` 按上游覆盖 Hub 超时；默认只读，写工具需 `--read-write`。

## 已知兼容性边界

- ACP 客户端当前仅实现文本 prompt、工具权限审批、会话取消与 `session/load`；不向 Provider 暴露客户端文件系统（`fs.readTextFile=false`）与终端代理（`terminal=false`）。
- ACP 运行结果默认在轮次结束后汇总；`okron agent test --exec --stream` 可把 `session/update` 精简进度行实时输出到 stderr，附件以元数据写入 `attachments`（不保存原始 base64/blob）。
- 不发送 `session/request_permission` 的 Provider 无法被客户端白名单拦截，需依赖 Provider 自身审批模式或系统级隔离，详见 [SECURITY.md](../SECURITY.md)。
- 平台：macOS / Linux（systemd）已支持；Windows 计划在后续版本评估。
