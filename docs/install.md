# 安装与服务管理

`v1.0.1`（自 `v1.0.0` 起），`okron` 为**零外部运行时依赖的 Rust 原生单二进制**——内置 ACP 运行时、MCP Hub（`stdio` + Streamable `http`）与 SQLite Webhook 队列，无需安装 Python、`pipx` 或 `mcp` SDK。

> 从 `0.x` Python 版或更早的 `okcron` / `okdokit` 升级：状态目录 `~/.okron`（以及回退目录 `~/.okcron`、`~/.okdokit`）下的 `agents/`、`mcp/`、`jobs/`、`gates/`、`secrets/`、`state/`、`runs/`、`webhook.sqlite3` 与 `OKRON_*` / `OKCRON_*` / `OKDO_*` 环境变量 **100% 原地兼容**，无需迁移任何 JSON 或数据库。若此前通过 `uv tool` 或 `pipx` 安装过旧版，先执行 `uv tool uninstall okron`（或 `pipx uninstall okron`），再安装 Rust 二进制即可。

## 源码编译与全局安装（推荐）

v1.0.1 支持 **macOS 与 Linux（systemd）**，需要 Rust 工具链（`rustc >= 1.88`；尚未支持 Windows）：

```bash
git clone https://github.com/ok-dok/okron.git
cd okron

# 编译 Release 单二进制、安装 okron（及 okcron 兼容软链）到 ~/.local/bin，并自动安装 Shell 补全
make install

okron --version
okron doctor
```

也可以从 GitHub Releases 下载对应平台的预编译压缩包（macOS arm64/x86_64、Linux x86_64），解压后把 `okron` 放入 `PATH`，再执行 `okron completions --install`。

如需自定义安装目录（例如 `/usr/local/bin`）：

```bash
PREFIX=/usr/local/bin make install
```

也可直接使用 Cargo 安装二进制后再部署补全：

```bash
cargo install --path .
okron completions --install
```

## Shell 命令自动补全（`okron completions`）

`make install` 会自动执行 `okron completions --install`。你也可以随时手动安装或导出 `zsh` / `bash` / `fish` 补全脚本：

```bash
# 自动识别当前 $SHELL 并写入标准补全目录
# - Zsh : 优先写入 /opt/homebrew/share/zsh/site-functions/_okron 或 /usr/local/share/zsh/site-functions/_okron，回退 ~/.zfunc/_okron
# - Bash: ~/.local/share/bash-completion/completions/okron
# - Fish: ~/.config/fish/completions/okron.fish
okron completions --install

# 显式指定目标 Shell 或自定义目录
okron completions --install --shell zsh
okron completions --install --shell bash --dir ~/.local/share/bash-completion/completions

# 仅输出补全脚本到 stdout（例如在 ~/.zshrc 中动态加载）
okron completions zsh
```

安装完成后，新开终端输入 `okron <TAB>`、`okron service <TAB>`、`okron agent add --preset <TAB>` 即可补全全部子命令与参数。

## 系统服务自启与生命周期管理（`okron service`）

`okron` 内置跨平台服务管理命令，在 **Linux** 上原生生成并调用 `systemd`（`okron-tick.service` + `okron-tick.timer` + `okron-webhook.service`，转义 `%`/`$`/`"`/`\`），在 **macOS** 上原生生成并调用 `launchd`（`com.okron.tick.plist` 使用 `StartCalendarInterval` `Second=0` 整分对齐 + `com.okron.webhook.plist`）：

```bash
# 1. 生成服务单元、注册开机/登录自启并立即启动
# 默认 --target auto：始终启用每分钟 tick 定时器；若已存在 webhook 密钥或 webhook 任务，自动一并启用 webhook 服务
okron service enable

# 2. 查看服务单元安装路径与当前活动状态
okron service status

# 3. 日常启停与重启
okron service start
okron service restart
okron service restart --target webhook   # 仅重启 Webhook 常驻服务
okron service stop

# 4. 取消开机自启（加 --remove 同时删除生成的 unit/timer/plist 文件）
okron service disable
okron service disable --remove
```

进阶选项：

- `--target auto|all|tick|webhook`：精确指定管理组件（例如尚未建任务但想提前拉起双方：`okron service enable --target all`）。
- `--user`（默认）/ `--system`：Linux 默认写入 `~/.config/systemd/user/` 并调用 `systemctl --user`；服务器全局部署可传 `--system` 写入 `/etc/systemd/system/`。
- `--port <PORT>` / `--workers <N>`：定制生成的 `okron-webhook.service` 监听端口（默认 `8787`）与并发工作线程数（默认 `4`）。
- `--dry-run`：仅预览将写入的单元内容和将执行的 `systemctl` / `launchctl` 命令，不改动宿主机（支持跨平台预览，如在 macOS 上执行 `okron service enable --backend systemd --dry-run`）。

## 容器部署

多阶段构建后镜像内仅需单个静态/原生二进制：

```dockerfile
FROM rust:1.88-bookworm AS builder
WORKDIR /src
COPY . .
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/okron /usr/local/bin/okron
ENV OKRON_HOME=/data/okron
VOLUME /data/okron
ENTRYPOINT ["okron"]
```

## 凭据与安全边界

连接凭据放在 `$OKRON_HOME/secrets/<server>.json`，Webhook 签名密钥放在 `$OKRON_HOME/secrets/webhook[-<job>].key`，权限均为 `0600`（权限过宽会在 `log.jsonl` 记录告警并在 `okron doctor` 中提示）。

```json
{
  "env": {"INBOX_TOKEN": "..."},
  "headers": {"Authorization": "Bearer ..."}
}
```

- 凭据仅由 `okron` 进程读取，不注入门控脚本的 `env`/`argv`，也不会被 `tools/list` 暴露。
- `notify_command` 与 `config alert_command` 由 `/bin/sh -c` 执行（JSON 从 stdin 传入），只应填写受信任的本地命令，切勿拼接外部不受控输入。
- 完整安全模型（同 UID 策略边界、Webhook 回环部署建议）见 [SECURITY.md](../SECURITY.md)。

### 反向代理与限流模板

内置限流按任务维度生效：`okron job add ... --webhook-rate-per-min 120`（`webhook_rate_per_min`，0..60000，默认 0 不限）。令牌桶容量与每分钟补充量均为该值，验签失败/未启用任务不消耗配额，超限返回 `429 {"status":"rate_limited"}` 与 `Retry-After: 1` 并写 `webhook.rate_limited` 审计。

公网入口仍建议置于 TLS 反向代理之后，下面的 Nginx 模板按来源 IP 做外围限流并限制请求体大小，转发时保留原始签名头：

```nginx
# /etc/nginx/conf.d/okron-hook.conf
limit_req_zone $binary_remote_addr zone=okron_hook:10m rate=60r/m;

server {
    listen 443 ssl;
    server_name hook.example.com;
    ssl_certificate     /etc/letsencrypt/live/hook.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/hook.example.com/privkey.pem;

    location /webhook/ {
        limit_req zone=okron_hook burst=20 nodelay;
        limit_req_status 429;
        client_max_body_size 32k;
        proxy_pass http://127.0.0.1:8787;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        # 默认透传 X-Okron-* / X-GitHub-* / X-Gitlab-* / X-Codeup-* 请求头，切勿改写或剥离签名头
        proxy_read_timeout 15s;
    }
}
```

Caddy 2 简版（自动 TLS + 请求体限制）：

```caddyfile
hook.example.com {
    handle /webhook/* {
        request_body {
            max_size 32KB
        }
        reverse_proxy 127.0.0.1:8787
    }
    respond 404
}
```

- 反向代理只应转发到 `127.0.0.1:8787`，不要直接暴露 Webhook 端口到公网。
- 若代理与 okron 不在同一主机，请通过防火墙/内网与代理鉴权限制来源；内置 HMAC/Token 验签仍然是最终校验。
- 任务级 `webhook_rate_per_min` 与代理层 `limit_req` 可叠加：前者防单任务被刷爆队列，后者防来源泛洪与连接耗尽。

## 运维配置与观测

`$OKRON_HOME/config.json`（0600）保存运维配置，可用 `okron config show|set|unset` 管理：

- `runs_keep`：每个任务自动保留的 run record 数量（默认 200，0 表示关闭；环境变量 `OKRON_RUNS_KEEP` 可覆盖）。
- `runs_max_age_days`：按文件年龄自动删除超过 N 天的 run record（默认 0 关闭；环境变量 `OKRON_RUNS_MAX_AGE_DAYS` 可覆盖）。
- `alert_command`：统一告警钩子命令（环境变量 `OKRON_ALERT_COMMAND` 可覆盖），接收 `log.jsonl` 中 `kind=alert` 的 JSON 行与 `OKRON_ALERT_CODE`，由有界后台队列异步执行。
- `sampling_command`：MCP Hub 应答上游 `sampling/createMessage` 请求的本地命令（环境变量 `OKRON_HUB_SAMPLING_COMMAND` 可覆盖），JSON 从 stdin 输入并从 stdout 返回结果；支持 stdio 上游以及 HTTP 上游在 POST SSE 响应流内发起的采样请求（启用凭据 Broker 时由 Broker 处理 SSE 采样并代发应答）。
- `broker_socket`：本地凭据 Broker 的 Unix socket 路径（环境变量 `OKRON_BROKER_SOCKET` 可覆盖；默认 socket 路径 `$OKRON_HOME/run/broker.sock`）。设置后 Hub 将 HTTP MCP 请求经 Broker 转发，由 Broker 注入 secrets/OAuth 并刷新令牌；未设置时回退为 Hub 直接读取凭据。
- `gate_sandbox`：门控执行沙箱模式：`off`（默认）| `auto` | `sandbox-exec` | `bwrap`（环境变量 `OKRON_GATE_SANDBOX` 可覆盖）。启用后拒绝软链组件，无法读写 `secrets/` 与引擎内部 `internal/`，无法改写定义、配置、`locks/`、`run/`，仅允许写 `state/`（`GATE_STATE`）、`log.jsonl`（及轮转副本）、临时目录与已存在的单个 `broker.sock`；后端不可用时 fail-closed。
- `hook_sandbox`：钩子命令沙箱模式：`off`（默认）| `auto` | `sandbox-exec` | `bwrap`（环境变量 `OKRON_HOOK_SANDBOX` 可覆盖）。作用于 `alert_command`、`notify_command`、`sampling_command`，边界与 `gate_sandbox` 相同；后端不可用时 fail-closed 并记录 `sandbox.hook_failed` 审计。启用后 alert/notify 命令不能写 `$HOME` 其它路径，需写到 `$OKRON_HOME/state/` 或临时目录。

```bash
okron config set alert_command 'curl -fsS -X POST http://127.0.0.1:9000/hook --data-binary @-'
okron metrics    # Prometheus 文本指标（含 OAuth/MCP/alert 计数器）
okron doctor     # 配置、告警、OAuth 缓存、runs、服务单元与 Provider 体检
okron doctor --probe  # 额外探测每个 MCP 上游连通性
okron audit export --since 24h --kind alert  # 导出过滤后的审计日志（JSON Lines）
okron audit summary --since 24h              # 聚合审计日志统计（JSON）
okron broker serve                           # 启动凭据 Broker（默认 $OKRON_HOME/run/broker.sock，0600）
okron broker status                          # 探测 Broker（--socket 可覆盖路径）
okron config set broker_socket ~/.okron/run/broker.sock  # 启用 Hub HTTP MCP 经 Broker 转发
okron config set gate_sandbox auto           # 启用门控沙箱（macOS sandbox-exec / Linux bwrap）
okron config set hook_sandbox auto           # 启用 alert/notify/sampling 钩子沙箱
okron sandbox status                         # 查看 gate/hook 沙箱配置、后端与可用性
```

## 状态目录结构

```
$OKRON_HOME/            # 默认 ~/.okron
├── agents/            # Agent 执行器定义
├── mcp/               # 上游 MCP server 定义（不含敏感凭据）
├── jobs/              # 任务定义（cron / interval / webhook）
├── state/             # 门控状态（水位线、跳过计数、断路器）与 state/webhook/<job>.json 会话检查点
├── runs/              # 每次执行的 run record 快照
├── locks/             # 任务级单飞锁与 webhook.serve 单实例锁
├── secrets/           # MCP 凭据、<server>.oauth.json 令牌缓存与 webhook[-<job>].key（严格 0600）
├── gates/             # 本地门控脚本（可用 `okron gate init` 生成模板）
├── config.json        # 运维配置（alert_command / runs_keep，0600）
├── webhook.sqlite3    # Webhook 事件持久化去重队列（0600）
└── log.jsonl          # 结构化审计日志（满 5 MiB 自动轮转）
```
