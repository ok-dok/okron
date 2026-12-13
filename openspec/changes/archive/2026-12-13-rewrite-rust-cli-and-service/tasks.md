## 1. Rust 底座、CLI 帮助、补全与服务管理

- [x] 1.1 初始化 Cargo 工程（`1.0.0`），实现 `core`（状态目录、兼容环境变量、原子写、文件锁、cron 解析、日志轮转与告警去重）。
- [x] 1.2 实现清晰详细的 `okron -h` / `--help` 文案、`okron completions`（含 `--install`）及 `okron service`（`enable`/`disable`/`start`/`stop`/`restart`/`status`，支持 `systemd` 与 `launchd`）。

## 2. 门控、Harness、ACP 运行时与调度

- [x] 2.1 实现 `gate`、`permissions`、`agents`（含全部内置预设）及 `acp`（stdio JSON-RPC、进程组树杀、权限审批、常驻复用与 `session/load`）。
- [x] 2.2 实现 `jobs`（`tick` 并发调度、单飞锁、`runs prune`）与 `init` / `doctor` / `status` / `commit`。

## 3. 内置 MCP Hub / `call` 与多源 Webhook

- [x] 3.1 实现单二进制内置 `mcp` 注册表、`mcp serve`（stdio + Streamable HTTP 上游聚合）与 `okron call`（工具级只读与双重写授权审计）。
- [x] 3.2 实现 `webhook init / serve / events / prune`（SQLite 去重与自动裁剪、`okron`/`github`/`gitlab`/`codeup` 多源验签、任务级密钥与 ACP `replace` 取消替换）。

## 4. 全量验收、全局部署与发布收口

- [x] 4.1 完成 Rust 单元与集成测试及本机真实 OpenCode ACP v2.5.1、Hermes ACP v0.23.6 全链路验收。
- [x] 4.2 清理旧 Python 包源码，更新 `Makefile`、`codeup-flow.yml`、文档与 OpenSpec 归档，安装 Rust 二进制与命令补全至本机全局并提交推送。
