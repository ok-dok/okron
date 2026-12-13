## Context

现有 Python 版（0.16.0）已完成门控、ACP 权限白名单、MCP Hub 与多源 Webhook 的全部规格，但运维侧仍需手工拼装 `systemd` / `launchd` 单元文件且依赖 Python/uv 环境。

## Goals / Non-Goals

提供零外部运行时依赖的单个 Rust 二进制，毫秒级冷启动，100% 保持 `$OKRON_HOME` 持久化格式与 CLI 参数兼容；补齐高质量 `-h` 帮助、安装即生效的命令补全与 `okron service` 自启生命周期管理。不改变门控 stdout JSON 协议、ACP 协议与 Webhook 验签契约。

## Decisions

- **工程与依赖**：采用 `clap` + `clap_complete` 构建 CLI 与补全，`tokio` + `axum` 承载并发与回环 Webhook，`reqwest` (`rustls-tls`) 支持 Streamable HTTP MCP 上游，`rusqlite` (`bundled`) 内嵌 SQLite，`libc` (`setsid`/`killpg`/`flock`) 实现单飞锁与进程组树杀。
- **帮助与补全**：顶层与各子命令均提供清晰的用途说明与 `EXAMPLES`；`okron completions <shell>` 输出脚本，`okron completions --install` 按 `$SHELL` 自动写入用户补全目录（Zsh `~/.zfunc/_okron` 并校验/提示 `fpath` 或写入 `~/.zsh/completions/_okron`，Bash `~/.local/share/bash-completion/completions/okron`，Fish `~/.config/fish/completions/okron.fish`）。
- **服务生命周期管理（`okron service`）**：
  - Linux 默认生成用户级 `~/.config/systemd/user/okron-tick.service`、`okron-tick.timer`（`OnCalendar=*:*:00` / `AccuracySec=1s`）和 `okron-webhook.service`（传 `--system` 时写 `/etc/systemd/system`），通过 `systemctl` 执行 `daemon-reload`、`enable`、`disable`、`start`、`stop`、`restart`、`status`。
  - macOS 默认生成 `~/Library/LaunchAgents/com.okron.tick.plist` 与 `com.okron.webhook.plist` 并调用 `launchctl`。
  - 支持 `--backend systemd|launchd` 与 `--dry-run` / `--unit-dir` 以便跨平台渲染预览与无副作用测试。
- **兼容对拍**：先保留并适配黑盒测试与本机真实 OpenCode v2.5.1 / Hermes v0.23.6 ACP 验收通过，再清理旧 Python 包源码并更新 Codeup Rust CI。

## Risks / Trade-offs

首次编译（含 `rusqlite` bundled SQLite 与 `reqwest`）耗时约 30~60 秒，编译产物为独立原生二进制，运行期无任何解释器开销。
