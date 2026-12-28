# Security Policy

## 支持的版本

当前 `v1.x` 支持 **macOS（12+）与 Linux（systemd 发行版）**。Windows 尚未支持。

## 安全模型与边界

`okron` 是运行在**当前用户权限下**的本地调度与门控工具，不是多租户沙箱，也不是远程执行平台。

- **同 UID 边界**：门控脚本、Agent 进程、MCP 上游与 `okron` 本身以同一个 OS 用户运行，可以读取该用户可读的全部文件（包括 `$OKRON_HOME/secrets/`）。`okron call` 与 ACP 权限策略是**策略与审计边界**，不是系统级隔离；不合作的门控脚本或 Agent 可以绕过。
- **ACP 权限白名单**：只在 Provider 主动发送 `session/request_permission` 时生效。不发送权限请求的内置工具（例如某些 Provider 的 terminal 实现）不会被拦截；需要更强约束时请同时使用 Provider 侧审批配置（`permission_mode`），或换用会询问的 Provider。
- **Webhook 服务**：只监听 `127.0.0.1`，使用 HMAC/Token 验签与 SQLite 持久去重；若需公网接入，请放在带 TLS、访问控制与限流的反向代理之后，不要把端口直接暴露到公网。
- **凭据存储**：建议使用 `/path` 或 `$OKRON_HOME/secrets/` 下的 `0600` 文件；`okron doctor` 会检查权限并提示。告警钩子命令 `alert_command` 会在本地以 `/bin/sh -c` 运行，仅配置可信命令。
- **凭据 Broker（可选）**：配置 `broker_socket` 后，Hub 与 `okron call` 的 HTTP 与 `stdio` MCP 请求均经 `0600` Unix socket 发给 Broker，由 Broker 注入 secrets/OAuth 并刷新令牌（`stdio_mcp` 按 `(spec, merged_secrets.env)` 指纹热轮转并在退出时回收子进程组，Broker 直连上游禁止自递归）；Hub/客户端不读取原始凭据，客户端传入的 `Authorization` 等非白名单头会被丢弃，Broker 只允许访问 `mcp` 注册表中已配置的启用上游，校验双向 `peer_uid` 与 32 路并发（`Drop` 守卫 + 5s 读取截止时间）。Broker 会对无写授权请求（缺少 `internal/broker.token` 与有效 `internal/grants/` 写授权凭证）强制单对象 JSON-RPC、只读方法白名单、自动补全 `tools/list` annotations 缓存与工具级只读拦截（断线重连后重检）。该机制**仍运行在当前 UID**：它降低凭据进入 Agent/Hub 请求与日志的暴露面，但同 UID 恶意进程在沙箱外仍可直接读取 `secrets/` 或 `internal/`；它不是跨 UID 隔离。需要更强边界时，应将 Broker 运行在独立 UID/容器并把 `broker_socket` 指向受控通道，同时限制 Agent/门控读写 `$OKRON_HOME`。
- **门控与钩子执行沙箱（可选）**：配置 `gate_sandbox=auto|sandbox-exec|bwrap`（或 `OKRON_GATE_SANDBOX`）后，门控脚本及其子进程（含 `okron call`）在系统沙箱内运行；配置 `hook_sandbox=auto|sandbox-exec|bwrap`（或 `OKRON_HOOK_SANDBOX`）后，`alert_command`、`notify_command`、`sampling_command` 也在同一边界内运行：拒绝 `$OKRON_HOME` 及关键路径为软链，无法读写 `$OKRON_HOME/secrets` 与引擎内部 `$OKRON_HOME/internal`（含门控水位、缺陷标记、写标记、内部锁、Broker 令牌与写授权），无法改写 `jobs/`、`gates/`、`mcp/`、`config.json`、`locks/`、`run/` 等目录（即使 `$OKRON_HOME` 位于 `/tmp` 下亦重新收紧只读），只能写 `state/`（`GATE_STATE`）、`log.jsonl`（及轮转副本）、临时目录与已存在的单个 `broker.sock`；macOS Seatbelt 收敛危险 `mach-lookup`，Linux `bwrap` 启用 `--unshare-pid --unshare-ipc --new-session`；网络与子进程仍允许。配置的后端不可用时对应进程 fail-closed 并记录 `sandbox.hook_failed`（门控为 sandbox error）。该沙箱只覆盖这些子进程，不限制 Agent、MCP 上游或 Broker 自身；且门控内若需通过 `okron call` 使用携带 secrets 的 HTTP 或 stdio MCP，应同时启用凭据 Broker（沙箱禁止直接读 secrets）；超限自动落盘在沙箱内写入 `state/call-artifacts/<job>/`，沙箱外写入 `runs/<job>/artifacts/`。默认两者均为 `off` 不启用。
- **系统服务**：`okron service` 生成的 `systemd` / `launchd` 单元以当前用户运行；`--system` 会写入系统级目录，需要管理员权限并自行承担权限范围变化。
- **Agent / MCP 供应链**：ACP Provider、MCP 上游与门控脚本均是你选择的本地或远程可执行程序，其行为与安全性由你自行评估；不要安装来源不可信的定义。

## 推荐加固

- 高安全场景请使用**独立 OS 用户/容器/VM** 运行 Agent 与门控；
- 限制 `$OKRON_HOME` 目录与密钥权限（`700` / `600`）；
- 仅在可信环境启用 `permission_policy=bypass`；
- Webhook 公网入口使用反向代理做 TLS、来源 IP 限制与速率限制；
- 定期升级 `okron` 与 ACP Provider / MCP 上游依赖。

## 报告漏洞

请不要在公开 Issue 中披露未修复的安全问题。优先通过 GitHub 仓库的 **Security → Report a vulnerability** 私密渠道提交，并附上复现步骤、影响范围与建议修复。
