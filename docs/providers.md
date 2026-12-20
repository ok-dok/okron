# Agent Provider 兼容矩阵

`okron` 通过两种协议驱动 Agent：**ACP**（推荐，支持会话复用、取消与权限请求）和 **CLI**（兼容任意本地命令）。当前发布（v1.0.0）仅支持 **macOS 与 Linux**。

## 内置预设与验证状态

| 预设 | 协议 | 启动命令 | 验证状态 | 说明 |
|---|---|---|---|---|
| `opencode-acp` | ACP | `opencode acp` | ✅ 实机端到端已验证（OpenCode v2.5.1） | 权限请求、`--mcp-hub gate` 只读工具、`session/cancel`、`session/load` 均已通过本机真实进程测试 |
| `hermes-acp` | ACP | `hermes acp` | ✅ 实机端到端已验证（Hermes v1.0.5，commit `e84079c`） | 通过 `tool_search` / `tool_call` 桥接 MCP Hub；会话复用、取消替换与跨进程 `session/load` 已通过。宿主自身仍有 5s editor MCP `connect_timeout`，okron 已通过即时 `initialize` 缓解握手超时 |
| `qoder-acp` | ACP | `qodercli --acp` | ⚠️ 仅内置预设，尚未实机验证 | 欢迎提交兼容性反馈 |
| `claude` | CLI | `claude -p "{{prompt}}"` | ⚠️ 仅内置预设，未纳入真实环境 E2E | CLI 模式不经过 `session/request_permission`；权限边界由 CLI 自身负责 |
| `codex` | CLI | `codex exec "{{prompt}}"` | ⚠️ 仅内置预设，未纳入真实环境 E2E | 同上 |
| `hermes` | CLI | `hermes chat -q "{{prompt}}"` | ⚠️ 仅内置预设，未纳入真实环境 E2E | 同上 |
| `echo` | CLI | `/bin/cat` | ✅ 自动化测试夹具 | 测试用 |

> 实机 ACP 测试位于 `tests/real_acp_providers.rs`：本机存在 `opencode` / `hermes` 二进制时会真实运行，精简 CI 容器中自动跳过；当前 CI 矩阵覆盖 Linux 与 macOS 的基础测试。

## 接入自定义 Provider

- **ACP**：`okron agent add <name> --protocol acp --command <cmd> --args ... --permission-policy read|write|auto|bypass [--permission-allow ...] [--mcp-hub gate|agent]`。启动参数、`cwd`、`env` 支持 `{{job}}` / `{{run_id}}` / `{{gate_context}}` 单遍模板展开。
- **CLI**：`okron agent add <name> --command <cmd> --args ... [--prompt-mode argv|stdin]`。提示词放入 argv 或 stdin，不经过 shell 解释。旧式 `mcp_target` / `generated/` 导出已移除，CLI Agent 需通过 MCP Hub 或自身配置接入工具。
- **HTTP/stdio MCP**：`okron mcp add <name> --command ... --args ...` 或 `--url ...`，可选 `--connect-timeout` / `--call-timeout` 按上游覆盖 Hub 超时；默认只读，写工具需 `--read-write`。

## 已知兼容性边界

- ACP 客户端当前仅实现文本 prompt、工具权限审批、会话取消与 `session/load`；不向 Provider 暴露客户端文件系统（`fs.readTextFile=false`）与终端代理（`terminal=false`）。
- ACP 运行结果默认在轮次结束后汇总；`okron agent test --exec --stream` 可把 `session/update` 精简进度行实时输出到 stderr，附件以元数据写入 `attachments`（不保存原始 base64/blob）。
- 不发送 `session/request_permission` 的 Provider 无法被客户端白名单拦截，需依赖 Provider 自身审批模式或系统级隔离，详见 [SECURITY.md](../SECURITY.md)。
- 平台：macOS / Linux（systemd）已支持；Windows 计划在后续版本评估。
