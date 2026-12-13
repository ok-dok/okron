## Why

Python 实现依赖宿主机解释器版本、虚拟环境路径和可选 `[hub]` 依赖，在 `systemd` / `launchd` / `cron` 定时唤醒下存在环境漂移与百毫秒级启动开销；同时 CLI `-h` 帮助过于简略、缺少安装后开箱即用的命令补全以及内置的 `systemd` / `launchd` 服务生命周期管理命令。

## What Changes

- 将 `okron` 重写为单二进制 Rust 实现（`v1.0.0`），内置门控编排、Agent Harness、ACP 客户端、MCP Hub（stdio + Streamable HTTP）、`okron call` 与多源 Webhook 服务，100% 兼容现有 `$OKRON_HOME` 目录与文件协议。
- 重写 `okron -h` / `--help` 全命令帮助文案，清晰说明产品定位、工作原理、分组命令与典型示例。
- 新增 `okron completions [bash|zsh|fish] [--install]`，并在安装流程中自动部署 Shell 命令补全。
- 新增 `okron service enable | disable | start | stop | restart | status`，原生管理 Linux `systemd`（`okron-tick.timer` + `okron-tick.service` + `okron-webhook.service`）与 macOS `launchd` 服务自启与运行态。

## Capabilities

### New Capabilities

- `cli-and-service`：清晰的 CLI 帮助说明、Shell 命令补全安装与 `systemd` / `launchd` 服务生命周期管理。

### Modified Capabilities

- `mcp-hub`：内嵌于单二进制，不再依赖外部 Python MCP SDK。
- `acp-runtime`：ACP 会话注入的本机 MCP Hub 直接指向当前 `okron` 二进制。

## Impact

替换为 Cargo Rust 工程并升级为 `1.0.0`；完全保留 `~/.okron/`（及旧环境变量/目录回退）的所有 JSON 定义、`webhook.sqlite3`、门控脚本协议与 Webhook 签名契约。
