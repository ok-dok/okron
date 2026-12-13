# 安装

三种方式，按使用场景选。核心要求只有一条：**`okron` 在 PATH 上，且能 import 到 `okron`**。

> 从 `0.10` 的 `okcron` 或更早的 `okdokit` 升级：`okcron` 命令、`OKCRON_*` / `OKDO_*` 环境变量、`~/.okcron` / `~/.okdokit` 目录都还能用（`okdo` 命令入口已移除，避免覆盖本机同名工具）；新安装用 `okron`、`OKRON_*`、`~/.okron`。迁移 0.10 状态目录只需 `mv ~/.okcron ~/.okron`，cron 里的 `okcron tick` 改成 `okron tick`。

## pipx（推荐，单机日常）

```bash
pipx install "okron[hub]"
okron --version
```

升级：

```bash
pipx upgrade okron
```

## uv / venv（开发或固定版本）

```bash
git clone git@codeup.aliyun.com:65f3c291694f425d2772acd1/okron.git
cd okron
uv venv .venv --python 3.13
source .venv/bin/activate
uv pip install -e ".[hub,dev]"
pytest -q
```

## 容器

镜像里装一次即可，注意状态目录要挂出来，否则重建即丢任务：

```dockerfile
FROM python:3.13-slim
RUN pip install --no-cache-dir "okron[hub]"
ENV OKRON_HOME=/data/okron
VOLUME /data/okron
ENTRYPOINT ["okron"]
```

```bash
docker run --rm -v okron:/data/okron okron doctor
```

容器里跑 `tick` 有两种方式：

- 宿主机 cron 调 `docker run --rm -v okron:/data/okron okron tick`；
- 容器内用 supervisor/cron 每分钟调一次。

不要用 `sleep 60 && okron tick` 的循环——崩了会留幽灵进程，违背"调度器无常驻状态"的约定。

## 依赖

| 装法 | 依赖 |
|---|---|
| `okron`（核心） | 无第三方依赖，纯标准库 |
| `okron[hub]` | `mcp>=1.10,<2`（只有 `mcp serve` / `call` 需要） |

不装 `[hub]` 时，`okron tick`、`run`、`job`、`agent`、`mcp add/list/export` 全部可用；只有 `mcp serve` 和 `call` 会报缺少 SDK。

## 首次配置

```bash
okron init                 # 建状态目录
okron agent add claude --preset claude
okron mcp add inbox --command /path/to/inbox-mcp   # 默认只读；需要写工具加 --read-write
okron job add inbox-triage --schedule "*/30 * * * *" \
  --gate inbox-triage --agent claude --prompt "处理新工单"
```

## 定时驱动

`okron` 不常驻，靠外部定时器每分钟跑一次 `okron tick`。`tick` 本身是幂等的：本轮没到期的任务直接跳过。

### macOS（launchd，推荐）

macOS 的 cron 受 TCC 限制，也不继承登录会话的环境（PATH、凭据、GUI 权限），所以用 launchd：

```bash
cat > ~/Library/LaunchAgents/com.okron.tick.plist <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.okron.tick</string>
  <key>ProgramArguments</key>
  <array>
    <string>/path/to/okron</string>
    <string>tick</string>
  </array>
  <key>StartInterval</key><integer>60</integer>
  <key>RunAtLoad</key><false/>
  <key>EnvironmentVariables</key>
  <dict><key>OKRON_HOME</key><string>/Users/you/.okron</string></dict>
  <key>StandardOutPath</key><string>/Users/you/.okron/tick.log</string>
  <key>StandardErrorPath</key><string>/Users/you/.okron/tick.err.log</string>
</dict>
</plist>
PLIST

launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.okron.tick.plist
launchctl print gui/$(id -u)/com.okron.tick | head -5   # 确认已加载
```

卸载：`launchctl bootout gui/$(id -u)/com.okron.tick && rm ~/Library/LaunchAgents/com.okron.tick.plist`。

注意 `ProgramArguments` 里必须写 `okron` 的**绝对路径**（launchd 不读 shell 的 PATH）；换了安装位置要同步改。

### Linux（cron）

```cron
* * * * *  /path/to/okron tick >> ~/.okron/tick.log 2>&1
```

`tick` 每分钟最多跑一轮，单任务单飞锁保证不会重叠执行。macOS 上如果装了 cron 但 `tick.log` 一直不更新，多半是 TCC 拦了 `/usr/sbin/cron`——给它「完全磁盘访问权限」，或改用上面的 launchd。

## Webhook 常驻服务（可选）

启用 `--schedule webhook` 任务时，`okron webhook serve` 仅绑定 `127.0.0.1`，由本机反向代理或隧道转发请求。可用 launchd（macOS）或 systemd（Linux）托管：

### macOS（launchd）

```xml
<!-- ~/Library/LaunchAgents/com.okron.webhook.plist -->
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.okron.webhook</string>
  <key>ProgramArguments</key>
  <array>
    <string>/path/to/okron</string>
    <string>webhook</string>
    <string>serve</string>
    <string>--port</string><string>8787</string>
  </array>
  <key>KeepAlive</key><true/>
  <key>RunAtLoad</key><true/>
  <key>StandardOutPath</key><string>/Users/you/.okron/webhook.log</string>
  <key>StandardErrorPath</key><string>/Users/you/.okron/webhook.err.log</string>
</dict>
</plist>
```

### Linux（systemd user unit）

```ini
# ~/.config/systemd/user/okron-webhook.service
[Unit]
Description=okron loopback webhook dispatcher

[Service]
ExecStart=/path/to/okron webhook serve --port 8787 --workers 4
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
```

运行状况可通过 `okron doctor`（查看服务运行态、密钥有效性与队列积压）和 `okron webhook prune --keep 500` 维护。

## 凭据

连接凭据放在 `$OKRON_HOME/secrets/<server>.json`，权限 0600（权限过宽会在 `log.jsonl` 里记一条 `secrets_permissions` 告警）。

推荐结构，stdio 与 http 都能读懂：

```json
{
  "env": {"INBOX_TOKEN": "..."},
  "headers": {"Authorization": "Bearer ..."}
}
```

扁平写法仍然可用，按传输类型解释：stdio 全部当环境变量，http 全部当请求头。嵌套值会被跳过并记日志，不会把 `str(dict)` 塞进环境变量。`env`/`headers` 写成了非对象（字符串、数组）同样只跳过并记 `secrets_bad_shape`，不会让连接崩掉。

凭据只由 okron 进程读取，不进入门控脚本的 env/argv，也不会被 `mcp export` 导出。

⚠️ 边界：门控脚本会继承调用它的进程（你的 shell / cron）的**全部**环境变量。okron 只保证 secrets 文件不被注入门控；如果你在 shell 里 `export` 了 token，门控读得到。不要给 cron 配全局凭据，也不要把长期 token 放在 `~/.zshenv`。

`notify_command` 由 `/bin/sh -c` 执行（run record 从 stdin 传入），只应填你自己写的命令，不要拼接外部输入。

## 迁移：`sse` 传输已移除

HTTP+SSE 在 2025-03-26 被规范弃用，`okron` 只支持 `stdio` 和 `http`。旧的 `$OKRON_HOME/mcp/*.json` 里如果还留着 `"transport": "sse"`，`okron call` 和 `okron mcp export` 会直接拒绝并提示重加，不会静默按 http 连接。迁移方式：

```bash
okron mcp remove old
okron mcp add old --url https://example.com/mcp    # 默认 --transport http
```

## 目录

```
$OKRON_HOME/            # 默认 ~/.okron
├── agents/            # harness 定义
├── mcp/               # 上游 server 定义（不含凭据）
├── jobs/              # 任务定义（cron / interval / webhook）
├── state/             # 门控状态（水位线、跳过计数）与 state/webhook/<job>.json 会话检查点
├── runs/              # 每次执行的 run record
├── locks/             # 单飞锁与 webhook.serve 实例锁
├── generated/         # mcp export 的产物（弃用中）
├── secrets/           # hub 持有的凭据与 webhook.key，0600
├── gates/             # 项目自己的门控脚本
├── webhook.sqlite3    # Webhook 事件持久队列（启用 webhook 时创建，0600）
└── log.jsonl          # 审计日志（门控判定、运行、调用）
```