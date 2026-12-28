# okron

> 定时任务先过闸，再唤起 Agent。空跑不花 token。

`okron` 是一个与宿主无关的定时任务编排层：定时器只负责"到点"，门控脚本负责"该不该跑"，Agent 只在真正有活时被唤起。同一个任务可以交给 Claude Code、Codex、Hermes 或任意本地命令执行。

> 0.11.0 起产品名修正为 `okron`。`okcron` 命令别名，`OKCRON_*`、`OKDO_*` 环境变量，`~/.okcron`、`~/.okdokit` 状态目录继续兼容（`okdo` 可执行别名已移除，避免与同名工具冲突）；新安装用 `okron`、`OKRON_*`、`~/.okron`。从 0.10 迁移只需 `mv ~/.okcron ~/.okron`。

```
system cron ──每分钟──▶ okron tick
                          │
                          ├─ 到期？ ──否──▶ 退出（0 成本）
                          │
                          ├─ 门控 ──skip──▶ 退出（0 会话 / 0 token）
                          │
                          └─ 准入 ──▶ spawn worker（ACP / claude -p / codex exec …）
                                          └─ 复用 okron 管理的 MCP 定义
```

## 为什么

cron + Agent 的常见形态是"到点就起一整轮会话"：system prompt、工具 schema、记忆、技能全部重付一遍，一次冷启动就是几万 token。多数定时任务在多数时间点上其实没活可干。

把判定挪到会话创建**之前**，用本地脚本（毫秒级、0 token）回答"有活吗"，只有答案是"有"才付会话成本。

## 状态

- **架构**：Rust 单二进制（`v1.0.1`，零 Python / Node 运行时依赖，内置 MCP Hub、ACP JSON-RPC 运行时与 SQLite Webhook 队列）。
- **平台**：当前正式支持 **macOS 与 Linux（systemd）**；Windows 不在 v1.0 支持范围，后续版本另行评估。
- **规格与验证**：规格见 `openspec/specs/`（`openspec validate --all --strict`）；自动化测试见 `tests/*.rs`（`cargo test`，含本机真实 OpenCode ACP 与 Hermes ACP 端到端验收）。
- **开源仓库**：GitHub `https://github.com/ok-dok/okron`（Apache-2.0）；安全边界与漏洞报告见 [SECURITY.md](SECURITY.md)，Provider 兼容矩阵见 [docs/providers.md](docs/providers.md)，v1.0.1 发布说明见 [docs/release-v1.0.1.md](docs/release-v1.0.1.md)，v1.0.0 发布说明见 [docs/release-v1.0.0.md](docs/release-v1.0.0.md)。

## 快速开始

```bash
# 1. 编译安装到 ~/.local/bin 并自动安装当前 Shell 的 Tab 命令补全
make install

# 2. 初始化状态目录与环境体检
okron init && okron doctor

# 3. 注册执行者与 MCP server
okron agent add claude --preset claude
okron agent add coder --preset opencode-acp --mcp-hub gate
okron mcp add inbox --command /path/to/inbox-mcp   # 默认只读；需要写工具加 --read-write

# 4. 编写门控脚本：stdout 最后一行输出判定 JSON
mkdir -p ~/.okron/gates
cat > ~/.okron/gates/inbox-triage.sh <<'SH'
#!/bin/sh
echo '{"v":1,"decision":"skip","reason":"inbox empty"}'
SH
chmod +x ~/.okron/gates/inbox-triage.sh

# 5. 注册定时任务：每 30 分钟问一次"有新工单吗"
okron job add inbox-triage \
  --schedule "*/30 * * * *" \
  --gate inbox-triage \
  --agent coder \
  --prompt "处理新工单"

# 6. 一键注册系统后台自启服务（Linux systemd unit+timer / macOS launchd）并查看状态
okron service enable
okron service status
```

常用服务运维与补全命令：

```bash
okron service enable             # 注册开机/登录自启并立即启动（智能识别 tick 与 webhook）
okron service start              # 启动后台服务
okron service restart            # 重启后台服务（如更新配置后重启 webhook）
okron service stop               # 停止后台服务
okron service status             # 查看服务单元安装路径与当前运行态
okron service disable --remove   # 取消自启并移除 unit/timer/plist 文件
okron completions --install      # 自动识别 zsh/bash/fish 并安装 Tab 命令补全
```

### 运维配置、告警与可观测性

```bash
okron config show                                    # 查看 $OKRON_HOME/config.json（0600）
okron config set runs_keep 200                       # 每个任务自动保留最近 200 条 run record（0=关闭）
okron config set runs_max_age_days 30                # 同时删除超过 30 天的旧 run record（0=关闭）
okron config set alert_command 'cat >> ~/okron-alerts.jsonl'  # 统一告警钩子（JSON 行写入 stdin）
okron metrics                                        # Prometheus 指标（gates/jobs/webhook/OAuth/MCP/限流/Broker/Sampling/告警队列）
okron doctor                                         # 体检：Broker/门控沙箱/带时区任务、告警/OAuth、runs、服务单元、Webhook 与 Provider
okron doctor --probe                                 # 额外探测每个 MCP 上游（3s 超时）并输出工具/资源/prompt 数量
okron audit export --since 24h --kind alert          # 导出过滤后的审计日志（JSON Lines，含轮转文件）
okron audit export --code circuit_open --limit 50 --pretty
okron audit summary --since 24h                      # 聚合审计日志（kind/告警码/门控/任务/调用/Hub 动作）
okron broker serve                                   # 启动本地凭据 Broker（HTTP MCP 凭据/OAuth 注入）
okron config set broker_socket ~/.okron/run/broker.sock  # 让 Hub 经 Broker 转发 HTTP MCP 请求
okron broker status                                  # 探测 Broker 是否可达及版本
okron config set gate_sandbox auto                   # 可选：为门控启用 sandbox-exec(macOS)/bwrap(Linux) 沙箱
okron config set hook_sandbox auto                   # 可选：为 alert/notify/sampling 钩子启用沙箱
okron sandbox status                                 # 查看 gate_sandbox / hook_sandbox 配置与后端可用性
```

- 告警钩子接收 `kind=alert` 的 JSON 行（stdin）与 `OKRON_ALERT_CODE` 环境变量；断路器打开、任务失败、Webhook 失败、配置缺陷都会触发。钩子由有界后台队列异步执行（上限 64 条，单次超时 10s，失败不影响主流程），钩子内部再次调用 `okron` 通过 `OKRON_IN_ALERT_HOOK` 防止递归。
- 任务支持失败重试：`okron job add ... --max-retries 2 --retry-backoff 30`（仅对 `error`/`timeout` 重试，run record 记录 `attempts`）。
- `notify_command` 会通过 stdin 接收 run record JSON，并设置 `OKRON_JOB` / `OKRON_RUN_ID` / `OKRON_STATUS` / `OKRON_EXIT` 环境变量。

### 门控模板

```bash
okron gate init basic --name my-check        # 运行 CHECK_CMD，输出变化才放行
okron gate init git-changes --name repo-watch # REPO_DIR 在上次准入后有新提交才放行
okron gate init http-json --name site-watch   # CHECK_URL 的 JSON 响应变化才放行
okron gate init rss-atom --name feed-watch    # FEED_URL 的 RSS/Atom 条目变化才放行
okron check my-check
okron check feed-watch --env FEED_URL=file:///tmp/feed.xml  # 试跑时注入环境变量
```

调度支持 Cron 宏 `@hourly` / `@daily` / `@weekly` / `@monthly` / `@yearly`；Cron 任务可用 `--timezone <IANA>`（如 `Asia/Shanghai`、`America/New_York`、`UTC`）按指定时区求值，缺省跟随系统本地时区；DST 春季前跳不存在的时间不会触发，秋季回拨同一墙上时间两次出现按真实时间各触发一次（同分钟重复 tick 仍由 `last_slot` 去重），`--timezone` 仅适用于 cron 任务并在注册/定义加载时校验。`okron job add digest --schedule '0 9 * * 1-5' --timezone Asia/Shanghai --agent claude --prompt '早报'`。`notify_command` 失败会自动重试至多 3 次，全部失败记录 `notify_failed` 告警；`runs prune --max-age-days N` 可按文件年龄裁剪旧记录。

内置 harness preset，等价的原始命令如下：

| preset | 协议 | 实际执行 | 提示词投递 |
|---|---|---|---|
| `claude` | CLI | `claude -p "{{prompt}}"` | argv |
| `codex` | CLI | `codex exec "{{prompt}}"` | argv |
| `hermes` | CLI | `hermes chat -q "{{prompt}}"` | argv |
| `hermes-acp` | ACP | `hermes acp` | `session/prompt` |
| `opencode-acp` | ACP | `opencode acp` | `session/prompt` |
| `qoder-acp` | ACP | `qodercli --acp` | `session/prompt` |
| `echo` | CLI | `/bin/cat` | stdin（测试用） |

### ACP 与 CLI

ACP 是一等协议：它有 `sessionId`、结构化 `session/update`、`session/cancel` 和
`session/request_permission`，适合需要会话、取消与权限控制的 Agent。CLI 保留为
兼容协议，适合任意本地命令和没有稳定 ACP adapter 的 Agent。

```bash
# Hermes 或 OpenCode 的 ACP 模式（推荐；可按需挂载本机 MCP Hub 只读或完整工具面）
okron agent add hermes-acp --preset hermes-acp --mcp-hub gate
okron agent add opencode-acp --preset opencode-acp --mcp-hub gate

# 先只看启动参数，再真实跑一次
okron agent test hermes-acp
okron agent test <acp-agent> --exec --stream --prompt "ping"  # ACP session/update 实时进度到 stderr；附件仅元数据
okron agent test hermes-acp --exec --prompt "回复 OK"

# 自动审批：只放行读类 + 白名单里的工具/命令
okron agent add coding --protocol acp --command qodercli --args=--acp \
  --permission-policy auto \
  --allow-tool apply_patch \
  --allow-command 'git *'

# 需要写文件但不想全放开时，也可以用 write + 白名单收窄写操作
okron agent add coding --protocol acp --command qodercli --args=--acp \
  --permission-policy write \
  --allow-command 'git *'

# 或使用 Provider 的模式（名字由 Provider 决定；Hermes 未支持时会回退默认模式）
okron agent add coding --protocol acp --command qodercli --args=--acp \
  --permission-mode bypassPermissions --permission-policy bypass
```

权限策略：

| 策略 | 允许 | 用途 |
|---|---|---|
| `read`（默认） | `read` / `search` / `think` / `fetch` | 只读巡检、摘要、监控 |
| `write` | 读 + `edit` / `delete` / `move` / `execute`；配置白名单后写类必须命中白名单 | 需要改文件、但想限定命令的编码任务 |
| `auto` | 读 + 白名单命中的工具/命令；自动审批，不询问 | 无人值守、但只允许已知安全操作 |
| `bypass` | 任何 allow 选项 | 明确信任 Provider 的自动化 |

白名单字段是 `permission_allow`，条目规则：

| 条目 | 匹配对象 | 示例 |
|---|---|---|
| `kind:<glob>` | `toolCall.kind` | `kind:execute` |
| `tool:<glob>` | 工具标题/名字 | `tool:apply_patch` |
| `command:<glob>` | 命令字段（`rawInput.command` 等） | `command:git *` |
| 裸条目 | kind 或工具标题/名字 | `apply_patch` |
| `*` | 全部 | 不建议 |

`auto` 的白名单为空时等同于只读；`write` 配置白名单后，未命中的写操作仍会
被拒绝。白名单支持 glob，例如 `command:git *`、`tool:*patch*`。命令字段优先
取 Provider 的 `rawInput.command` / `argv`，缺失时回退到工具标题中的命令部分。
需要完整前缀时用 `--permission-allow 'kind:execute'`（可重复）；`--allow-tool`
与 `--allow-command` 只是 `tool:` / `command:` 的简写。

`permission_mode` 是 Provider 的 `session/set_mode`，与客户端策略是两层：
`bypassPermissions` 可能让 Provider 不再发权限请求，因此只在明确需要时使用。
ACP 权限策略是**客户端策略边界，不是沙箱**；要强隔离仍需独立 UID 或容器。

策略生效的前提是 Provider 主动发起 `session/request_permission`。实测 Hermes ACP
执行 `terminal` 工具时不发权限请求（直接执行完成），此时客户端策略拦不住、也审计
不到；需要强约束时请同时配置 Provider 侧审批（`permission_mode`），或换用会询问的
Provider。

每次 ACP 执行都会在 run record 写入 `protocol`、`session_id`、`stop_reason` 与 `session_action`，
超时映射为 `status=timeout`、退出码 `124` 并回收整棵子进程树。`tick` 使用 ephemeral ACP：每次 run
启动并回收 Provider，不引入常驻调度器；`webhook serve` 则按任务复用常驻会话并在重启后按 `loadSession` 能力恢复。

## Webhook 事件触发

除定时 `tick` 外，`okron` 提供仅绑定本机回环（`127.0.0.1`）的签名 Webhook 服务，事件先落 SQLite 持久去重，再经门控与任务锁串行投递：

```bash
# 1. 初始化全局或任务专属签名密钥（$OKRON_HOME/secrets/webhook[-<job>].key，0600）
okron webhook init
okron webhook init --job pr-review

# 2. 注册事件驱动任务（--webhook-source 支持 okron | github | gitlab | codeup）
okron job add pr-review \
  --schedule webhook \
  --webhook-source codeup \
  --after-agent replace \
  --gate pr-filter \
  --agent opencode-acp \
  --prompt "审查最新变更事件"

# 入队前按事件/动作/分支/路径/标签/评论过滤（均支持 glob；未命中返回 202 filtered 且不落库）
okron job add pr-review \
  --schedule webhook --webhook-source github --agent opencode-acp --prompt "审查 PR" \
  --filter-event pull_request --filter-action 'opened,synchronize' \
  --filter-branch main --filter-label 'needs-review'

# 也可叠加排除规则（任一命中即过滤）：--exclude-event/action/branch/path/label/comment
okron job add pr-review \
  --schedule webhook --webhook-source github --agent opencode-acp --prompt "审查 PR" \
  --exclude-branch 'release/*' --exclude-label 'skip-ci' --exclude-comment '/skip'

# 失败事件自动指数退避重试（默认最多重试 2 次、退避 30s；耗尽后进入 dead 死信）
okron job add pr-review \
  --schedule webhook --webhook-source github --agent opencode-acp --prompt "审查 PR" \
  --webhook-max-retries 2 --webhook-retry-backoff 30 --webhook-retry-jitter 10

# 任务级限流（每任务每分钟令牌桶，0=不限；超出返回 429 rate_limited + Retry-After: 1）
okron job add pr-review \
  --schedule webhook --webhook-source github --agent opencode-acp --prompt "审查 PR" \
  --webhook-rate-per-min 120

# PR/MR payload 不含变更文件列表时，经平台 API 拉取 changed files 再匹配 --filter-path/--exclude-path
okron job add pr-review \
  --schedule webhook --webhook-source github --agent opencode-acp --prompt "审查 PR" \
  --filter-path 'src/*.rs' --webhook-fetch-files \
  --webhook-api-token-env GITHUB_TOKEN --webhook-api-base https://api.github.com
# 默认 token 环境变量为 OKRON_WEBHOOK_API_TOKEN；base 默认 GitHub https://api.github.com、GitLab https://gitlab.com/api/v4
# 也可用环境变量 OKRON_WEBHOOK_API_BASE 设置默认 base（任务级 --webhook-api-base 优先）

# 3. 启动本机监听与调度器（默认 127.0.0.1:8787，4 workers）
okron webhook serve --port 8787 --workers 4

# 4. 查看最近投递状态（含 attempts / last_error / dead）、死信重放与手工裁剪
okron webhook events --job pr-review --limit 20
okron webhook events --job pr-review --status dead --limit 20
okron webhook retry <event_id> --job pr-review
okron webhook retry --all-dead --job pr-review --limit 50
okron webhook prune --keep 500
```

请求契约：`POST /webhook/<job>`，JSON 对象不超 32 KiB。默认 `okron` 源校验 `X-Okron-Id`、`X-Okron-Timestamp`（±300s）与 `X-Okron-Signature: sha256=<hex>`（对 `<timestamp>.<job>.<event_id>.<raw_body>` 计算 HMAC-SHA256）；`github` 源原生校验 `X-GitHub-Delivery` 与 `X-Hub-Signature-256`；`gitlab` / `codeup` 源原生校验 `X-Codeup-Token` / `X-Gitlab-Token` 与投递 ID 头，并自动透传 `X-*-Event` 事件类型。首次入队返回 `202 queued`，同 `(job, id)` 重投返回 `200 duplicate`（去重记录独立保存在 `webhook_dedupe` 表，不随终态事件裁剪而丢失），被过滤事件返回 `202 filtered`，超过任务级 `webhook_rate_per_min` 限额返回 `429 rate_limited`（`Retry-After: 1`，仅对验签通过且启用的任务计数）；执行失败（`error`/`timeout`）按任务配置自动退避重试，耗尽后进入 `dead` 死信状态并保留 payload、`attempts` 与 `last_error`，可用 `okron webhook retry` 手动重放。门控可通过 `OKRON_EVENT_FILE` 读取当前批次事件并决定 `run` 或 `skip`。路径过滤支持从 `commits[].added/modified/removed`、`files`、`changes` 及 `path/filename/new_path/old_path` 等常见字段提取。若 `github` / `gitlab` PR/MR payload 本身不含变更文件列表且任务启用了 `--webhook-fetch-files`，Webhook 服务会在匹配 `paths`/`exclude_paths` 前通过平台 API 拉取 changed files（GitHub `/repos/{owner}/{repo}/pulls/{number}/files` 分页最多 1000 条，GitLab `/projects/{project}/merge_requests/{iid}/changes`），token 从 `--webhook-api-token-env` 指定的环境变量读取（默认 `OKRON_WEBHOOK_API_TOKEN`），仅用于请求头且不写日志；API 失败、token 缺失或 GitHub 超过 1000 个文件时返回 `503 file_fetch_failed` 且拒绝入队（fail-closed），并记录 `webhook_file_fetch_failed` 告警。`codeup` / `okron` 源不支持该回退，可在门控脚本中补充过滤。

Webhook 服务同时提供回环观测端点：`GET /healthz`（JSON：`ok`/`queued`/`running`/`terminal`）与 `GET /metrics`（Prometheus 文本指标）。服务仅绑定 `127.0.0.1`；公网接入请置于 TLS 反向代理之后。

门控脚本只做一件事：把判定写到 stdout 最后一行。

```python
# ~/.okron/gates/inbox-triage.py
print('{"v":1,"decision":"skip","reason":"inbox empty"}')   # 或 decision=run + context
```

## 门控怎么写

一个门控就是一个可执行脚本（`.py` / `.sh` 都行），退出码只表示它自己有没有坏，决定写在 stdout 最后一行：

```python
#!/usr/bin/env python3
import json, os, time
from pathlib import Path

inbox = Path(os.environ["INBOX_DIR"])
since = float(os.environ.get("GATE_LAST_ADMIT_TS") or 0)   # 已扣除重叠窗口
fresh = [p.name for p in inbox.iterdir() if p.is_file() and p.stat().st_mtime > since]

if not fresh:
    print(json.dumps({"v": 1, "decision": "skip", "reason": "inbox: nothing new"}))
else:
    print(json.dumps({
        "v": 1, "decision": "run",
        "reason": f"{len(fresh)} new file(s)",
        "context": {"new_files": fresh, "checked_at": time.time()},
    }))
```

`context` 会以 `## Gate Context` 段落追加到任务提示词后面，worker 不用再去查一遍。

**三种输出协议**（`okron run <gate> -p <protocol>`）：

| 协议 | 准入 | 跳过 | 谁用 |
|---|---|---|---|
| `hermes` | `{"wakeAgent": true}` | `{"wakeAgent": false}` | Hermes cron、OpenClaw |
| `exit` | 退出码 0 | 退出码 10，stdout 为空 | 只认退出码的调度器 |
| `json` | 原样输出判定对象 | 同左 | 自己写的调度器 |

**失败策略**（`OKRON_ON_ERROR`）：

| 问题 | 策略 | 适用 |
|---|---|---|
| 有活吗？ | `open`（默认） | 漏跑比多跑贵时 |
| 能不能安全执行？ | `closed` | 多跑一次会写脏数据时 |

连续跳过达到 `OKRON_MAX_SKIPS`（默认 6）会强制准入一次，避免"门控坏了却永远不跑"。

## 把 MCP 接给 Agent

Agent 只需要一个条目，就能用上所有已登记的上游：

```json
{"mcpServers": {"okron": {"command": "okron", "args": ["mcp", "serve"]}}}
```

工具名是 `server__tool`（双下划线命名空间）。`--profile gate` 只暴露**只读工具**：优先看工具自带的 `annotations.readOnlyHint`，没标注就按名字里的动词判断（`write_*` / `delete_*` / `send_*` …），拿不准一律当写工具藏起来。`okron mcp add` 支持 `--connect-timeout` / `--call-timeout` 按上游覆盖超时；Hub 启动时立即响应 `initialize`，上游连接与发现放到后台，`tools/list` / `tools/call` 首次按需等待，避免慢启动上游拖垮客户端握手。

门控取数走 CLI，不需要 MCP 客户端，也不需要自己管 token：

```bash
okron call inbox list_new --args '{"limit":10}'
# {"ok":true,"result":{"content":[{"type":"text","text":"..."}]}}
```

默认只读，而且是**工具级**的：只要工具看起来是写（`annotations.readOnlyHint` 没给 true，名字又是 `write_*`/`create_*`/`send_*` 这类动词），就必须同时满足两件事才能调用——任务用 `okron job add --allow-write` 声明过，调用时再带 `--allow-write`。缺一个就是 `write_not_allowed` 或 `task_not_allowed`，退出码 2。

写调用会记进 run record 的 `writes` 字段，事后能查到哪一次运行真的动了数据。

**MCP 能力**：除 `tools/list` / `tools/call` 外，Hub 还按上游能力代理 `resources/list`、`resources/templates/list`、`resources/read`（保留原始 URI，重复 URI 取首个上游）、`prompts/list`、`prompts/get`（prompt 名按 `<server>__<prompt>` 命名空间）；上游进程异常退出时 hub 会自动重连并重试一次。若上游发起 `sampling/createMessage`，Hub 会调用本地 `sampling_command`（`okron config set sampling_command ...` 或 `OKRON_HUB_SAMPLING_COMMAND`）以 JSON stdin/stdout 应答，未配置时返回明确错误。stdio 上游可直接在双向 JSON-RPC 流中发起请求；HTTP 上游支持在 POST 响应的 `text/event-stream` 流中发起 `sampling/createMessage`——Hub 同步读取 SSE 事件、调用本地命令并通过独立 POST 回传 JSON-RPC 应答后继续等待最终工具响应；启用凭据 Broker 时由 Broker 在上游侧完成同样的 SSE 采样应答（客户端只收到最终结果）。协议环境不提供独立 GET SSE 监听流（Streamable HTTP 的可选服务端推送通道），HTTP 上游主动请求需在工具调用对应的 POST SSE 响应内发出。

**OAuth 2.0**：HTTP 上游可用 `okron mcp add ... --oauth-token-url ... --oauth-client-id ... [--oauth-scopes ...] [--oauth-issuer ... --oauth-authorization-url ...]` 声明；再执行 `okron mcp oauth <name> [--client-secret ... | --refresh-token ... | --no-browser]` 获取令牌。支持 `client_credentials`、`refresh_token` 自动续期与 PKCE 授权码浏览器流程，令牌缓存保存为 `$OKRON_HOME/secrets/<name>.oauth.json`（0600），也支持 `--issuer` 元数据发现。非回环 OAuth 端点强制使用 `https://`（仅本机回环 `127.0.0.1`/`localhost`/`::1` 允许 `http://`），拒绝跨源私网/回环 SSRF 并校验 RFC 9728 `resource` / RFC 8414 `issuer`。若只提供 `--url` 与 `--oauth-client-id`（省略 token_url/issuer），`okron mcp oauth` 会自动探测：先 GET MCP 端点解析 `WWW-Authenticate: Bearer resource_metadata="..."`，否则尝试 `/.well-known/oauth-protected-resource<path>` 与 `/.well-known/oauth-protected-resource`，再读取 `authorization_servers` 的授权服务器元数据（`/.well-known/oauth-authorization-server` / `openid-configuration`）；发现结果在进程内缓存 1 小时并写 `kind=oauth action=discovered` 审计，刷新时优先复用缓存的 `token_url` 而不会重新探测。

**凭据 Broker（HTTP MCP）**：可运行 `okron broker serve`（默认 `$OKRON_HOME/run/broker.sock`，0600，双向校验当前 UID，并发上限 32，同一 `$OKRON_HOME` 只允许一个实例），再执行 `okron config set broker_socket ~/.okron/run/broker.sock` 启用。启用后 Hub 的所有 HTTP MCP 请求经 Unix socket 交给 Broker 转发，由 Broker 读取 `secrets/<server>.json` 或 OAuth 缓存并注入 `Authorization`/自定义头、自动刷新过期令牌；无写授权令牌的请求仅允许只读发现与只读工具调用。可用 `okron broker status` 探测；Broker 不可达时 HTTP 上游会明确失败（fail-closed），`okron config unset broker_socket` 可回退为 Hub 直接连接。Broker 仅在审计日志记录 `kind=broker, action=http_mcp, server, ok` 元数据，不记录请求体或凭据。

**门控与钩子沙箱（可选）**：`okron config set gate_sandbox auto`（环境变量 `OKRON_GATE_SANDBOX`）为每次 `okron check` / `tick` / Webhook 唤醒的门控脚本包裹系统沙箱；`okron config set hook_sandbox auto`（环境变量 `OKRON_HOOK_SANDBOX`）为 `alert_command`、`notify_command` 与 `sampling_command` 包裹同一套沙箱（值均为 `off` 默认 / `auto` / `sandbox-exec` / `bwrap`）：macOS 使用 `/usr/bin/sandbox-exec`（收敛危险 `mach-lookup`），Linux 使用 `bwrap`（启用 `--unshare-pid --unshare-ipc --new-session`）。启用后拒绝软链组件，即使 `$OKRON_HOME` 位于 `/tmp` 下也仅允许写 `$OKRON_HOME/state`（`GATE_STATE`）、`log.jsonl`（及轮转副本）、临时目录与已存在的单个 `broker.sock`，无法读写 `$OKRON_HOME/secrets` 与引擎内部 `$OKRON_HOME/internal`，也无法改写 `jobs/`、`gates/`、`mcp/`、`config.json`、`locks/`、`run/`；网络与子进程仍允许。所配置后端不可用时对应进程直接失败（fail-closed），不会悄悄无沙箱执行；钩子失败会记录 `sandbox.hook_failed` 审计（notify 重试耗尽后仍触发 `notify_failed`）。注意启用 `hook_sandbox` 后 alert/notify 脚本不能直接写 `$HOME` 其它路径（例如 `cat >> ~/okron-alerts.jsonl` 会被拒绝，请改为写入 `$OKRON_HOME/state/` 或临时目录）。门控内仍可调用 `okron call`；若该调用需要 HTTP MCP 凭据，请同时启用上面的凭据 Broker（stdio 上游的 secrets 在沙箱内不可读）。用 `okron sandbox status` 查看 gate 与 hook 的解析结果（任一作用域非法时退出非零）。

**隔离边界**：`okron call`、ACP 白名单、凭据 Broker 与门控沙箱保证凭据**不进入**门控/Agent 的环境变量、命令行参数、Hub 请求与日志，并限制门控文件访问与写入，让每次调用可审计——但 Broker 与沙箱仍以当前 UID 运行，Agent 本身与同 UID 恶意进程没有系统级隔离；要强隔离需独立 UID、容器或 VM，详见 [SECURITY.md](SECURITY.md)。

## 设计要点

- **判定先于会话**：门控在 Agent 会话创建前执行，跳过的成本是一次本地进程。
- **协议不绑宿主**：同一门控可输出 `hermes` / `exit` / `json` 三种协议。
- **无常驻调度器**：`okron tick` 由系统 cron 驱动，跑完即退，崩了不留幽灵进程。
- **本地优先**：MCP Hub 默认通过 stdio 与客户端交互（也支持连接 Streamable HTTP 上游）；Webhook 服务只监听本机回环；告警与指标均可本地消费。
- **失败策略语义化**：问"有活吗"默认 fail-open；问"能不能安全执行"显式用 fail-closed。
- **断路器**：门控连续失败 `OKRON_MAX_ERRORS`（默认 3）次后自动暂停并退避，`okron status` 会列出打开的断路器——坏掉的门控不会永远每 tick 唤醒 Agent。
- **调度并发与重试**：到期任务并发执行（`OKRON_TICK_PARALLEL`，默认 4）；任务支持 `--max-retries` 与 `--retry-backoff` 瞬时失败重试；`runs_keep` 自动裁剪历史记录。
- **凭据与日志**：`secrets/<server>.json` 支持 `{"env":…,"headers":…}`，扁平写法按传输类型解释；`log.jsonl` 满 5 MiB 轮转，保留 3 份；`okron metrics` / `doctor` 提供本地可观测性。

## 文档

- 演进路线图：`docs/roadmap.md`
- 规格与决策：`openspec/`
- ACP 接入与权限：`docs/acp.md`
- Provider 兼容矩阵：`docs/providers.md`
- 安全边界：`SECURITY.md`
- 门控编写指南：`docs/gate-authoring.md`
- 安装与目录结构：`docs/install.md`
- v1.0.1 发布说明：`docs/release-v1.0.1.md`
- v1.0.0 发布说明：`docs/release-v1.0.0.md`
- 评审记录：`docs/reviews/`

## License

Apache-2.0，见 [LICENSE](LICENSE)。