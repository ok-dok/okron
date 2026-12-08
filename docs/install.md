# 安装

三种方式，按使用场景选。核心要求只有一条：**`okdo` 在 PATH 上，且能 import 到 `okdokit`**。

## pipx（推荐，单机日常）

```bash
pipx install "okdokit[hub]"
okdo --version
```

升级：

```bash
pipx upgrade okdokit
```

## uv / venv（开发或固定版本）

```bash
git clone git@codeup.aliyun.com:65f3c291694f425d2772acd1/okdokit.git
cd okdokit
uv venv .venv --python 3.13
source .venv/bin/activate
uv pip install -e ".[hub,dev]"
pytest -q
```

## 容器

镜像里装一次即可，注意状态目录要挂出来，否则重建即丢任务：

```dockerfile
FROM python:3.13-slim
RUN pip install --no-cache-dir "okdokit[hub]"
ENV OKDO_HOME=/data/okdokit
VOLUME /data/okdokit
ENTRYPOINT ["okdo"]
```

```bash
docker run --rm -v okdo:/data/okdokit okdokit doctor
```

容器里跑 `tick` 有两种方式：

- 宿主机 cron 调 `docker run --rm -v okdo:/data/okdokit okdokit tick`；
- 容器内用 supervisor/cron 每分钟调一次。

不要用 `sleep 60 && okdo tick` 的循环——崩了会留幽灵进程，违背"调度器无常驻状态"的约定。

## 依赖

| 装法 | 依赖 |
|---|---|
| `okdokit`（核心） | 无第三方依赖，纯标准库 |
| `okdokit[hub]` | `mcp>=1.0,<2`（只有 `mcp serve` / `call` 需要） |

不装 `[hub]` 时，`okdo tick`、`run`、`job`、`agent`、`mcp add/list/export` 全部可用；只有 `mcp serve` 和 `call` 会报缺少 SDK。

## 首次配置

```bash
okdo init                 # 建状态目录
okdo agent add claude --preset claude
okdo mcp add inbox --command /path/to/inbox-mcp   # 默认只读；需要写工具加 --read-write
okdo job add inbox-triage --schedule "*/30 * * * *" \
  --gate inbox-triage --agent claude --prompt "处理新工单"
```

## 定时驱动

`okdo` 不常驻，靠外部定时器每分钟跑一次 `okdo tick`。`tick` 本身是幂等的：本轮没到期的任务直接跳过。

### macOS（launchd，推荐）

macOS 的 cron 受 TCC 限制，也不继承登录会话的环境（PATH、凭据、GUI 权限），所以用 launchd：

```bash
cat > ~/Library/LaunchAgents/com.okdokit.tick.plist <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.okdokit.tick</string>
  <key>ProgramArguments</key>
  <array>
    <string>/path/to/okdo</string>
    <string>tick</string>
  </array>
  <key>StartInterval</key><integer>60</integer>
  <key>RunAtLoad</key><false/>
  <key>EnvironmentVariables</key>
  <dict><key>OKDO_HOME</key><string>/Users/you/.okdokit</string></dict>
  <key>StandardOutPath</key><string>/Users/you/.okdokit/tick.log</string>
  <key>StandardErrorPath</key><string>/Users/you/.okdokit/tick.err.log</string>
</dict>
</plist>
PLIST

launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.okdokit.tick.plist
launchctl print gui/$(id -u)/com.okdokit.tick | head -5   # 确认已加载
```

卸载：`launchctl bootout gui/$(id -u)/com.okdokit.tick && rm ~/Library/LaunchAgents/com.okdokit.tick.plist`。

注意 `ProgramArguments` 里必须写 `okdo` 的**绝对路径**（launchd 不读 shell 的 PATH）；换了安装位置要同步改。

### Linux（cron）

```cron
* * * * *  /path/to/okdo tick >> ~/.okdokit/tick.log 2>&1
```

`tick` 每分钟最多跑一轮，单任务单飞锁保证不会重叠执行。macOS 上如果装了 cron 但 `tick.log` 一直不更新，多半是 TCC 拦了 `/usr/sbin/cron`——给它「完全磁盘访问权限」，或改用上面的 launchd。

## 凭据

连接凭据放在 `$OKDO_HOME/secrets/<server>.json`，权限 0600（权限过宽会在 `log.jsonl` 里记一条 `secrets_permissions` 告警）。

推荐结构，stdio 与 http 都能读懂：

```json
{
  "env": {"INBOX_TOKEN": "..."},
  "headers": {"Authorization": "Bearer ..."}
}
```

扁平写法仍然可用，按传输类型解释：stdio 全部当环境变量，http 全部当请求头。嵌套值会被跳过并记日志，不会把 `str(dict)` 塞进环境变量。`env`/`headers` 写成了非对象（字符串、数组）同样只跳过并记 `secrets_bad_shape`，不会让连接崩掉。

凭据只由 okdokit 进程读取，不进入门控脚本的 env/argv，也不会被 `mcp export` 导出。

⚠️ 边界：门控脚本会继承调用它的进程（你的 shell / cron）的**全部**环境变量。okdokit 只保证 secrets 文件不被注入门控；如果你在 shell 里 `export` 了 token，门控读得到。不要给 cron 配全局凭据，也不要把长期 token 放在 `~/.zshenv`。

`notify_command` 由 `/bin/sh -c` 执行（run record 从 stdin 传入），只应填你自己写的命令，不要拼接外部输入。

## 迁移：`sse` 传输已移除

HTTP+SSE 在 2025-03-26 被规范弃用，`okdokit` 只支持 `stdio` 和 `http`。旧的 `$OKDO_HOME/mcp/*.json` 里如果还留着 `"transport": "sse"`，`okdo call` 和 `okdo mcp export` 会直接拒绝并提示重加，不会静默按 http 连接。迁移方式：

```bash
okdo mcp remove old
okdo mcp add old --url https://example.com/mcp    # 默认 --transport http
```

## 目录

```
$OKDO_HOME/            # 默认 ~/.okdokit
├── agents/            # harness 定义
├── mcp/               # 上游 server 定义（不含凭据）
├── jobs/              # 任务定义
├── state/             # 门控状态（水位线、跳过计数）
├── runs/              # 每次执行的 run record
├── locks/             # 单飞锁
├── generated/         # mcp export 的产物（弃用中）
├── secrets/           # hub 持有的凭据，0600
├── gates/             # 项目自己的门控脚本
└── log.jsonl          # 审计日志（门控判定、运行、调用）
```