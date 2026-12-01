# okdokit — 外部 Agent 的统一编排层（GATE/1）

> 目标：把"cron 定点触发 → 无脑跑一轮 Agent"改成"cron 定点触发 → **$0 准入判定** → 有活才唤起 worker"。
> 它管三件事：**何时跑**（schedule）、**该不该跑**（gate）、**谁来跑**（agent harness）；顺带统一 MCP 定义。

## 0. 适用范围：与宿主无关

协议和 runner 不绑定任何一家 Agent。全部 ABI 就是三种输出协议（`-p/--protocol`）：

- `-p hermes`：末行 JSON `{"wakeAgent": bool}`（Hermes 原生 wake gate）
- `-p exit`：退出码 `0` = 跑，`10` = 跳（OpenClaw cron-hook、shell wrapper 通用）
- `-p json`：原始判定对象，给别的编排器/测试用

宿主适配只写一次，门控脚本跨宿主复用：

| 宿主 | 触发怎么接 | 协议 | 说明 |
|---|---|---|---|
| Hermes | `hermes cron create ... --script okdokit/run-x.sh` | `hermes` | 原生槽位，门控先于会话 |
| Claude Code | 外层 wrapper 包住 `claude -p`，或交给 `okdo job` | `exit` | 原生调度器没有门控 |
| Codex CLI | 外层 wrapper 包住 `codex exec`，或交给 `okdo job` | `exit` | 同上 |
| OpenClaw | cron-hook 插件 gate 模式 | `exit` | 0/10 约定一致 |
| GitHub Actions | job 第一步跑门控 | `exit` | 10 要显式转成 `exit 0`（跳过） |
| K8s CronJob | initContainer | `exit` | 非 0 即不启动主容器 |
| n8n / Dify | Code 节点调 CLI | `json` | 用 `decision` 字段分支 |

```bash
# 要么只拿门控，自己启动 Agent
if okdo run inbox-triage -p exit; then
    timeout -k 60 45m claude -p "处理新工单" < /dev/null
fi

# 要么把触发也交给 okdo（推荐）
okdo job add inbox-triage --schedule "*/30 * * * *" \
    --gate inbox-triage --agent claude --prompt "处理新工单"
```

## 0.1 编排层：agents / mcp / jobs

```
              ┌──────────────── okdokit ────────────────┐
system cron ──▶ okdo tick                                 │
              │   ├─ jobs/<name>.json   schedule + prompt │
              │   ├─ gate (GATE/1, $0)  → run | skip      │
              │   ├─ agents/<name>.json 怎么启动 worker    │
              │   └─ mcp/<name>.json    server 定义        │
              └───────────────┬──────────────────────────┘
                              │ 准入后 spawn
              ┌───────────────┼───────────────┐
              ▼               ▼               ▼
          claude -p        codex exec      hermes chat -q
              └─────── 共享 okdo 导出的 MCP 配置 ───────┘
```

状态目录 `~/.okdokit/`（`--home` 或 `OKDO_HOME` 可改）：

| 目录 | 内容 |
|---|---|
| `agents/` | Agent harness 模板：command / args / 提示词投递方式 / MCP 目标 |
| `mcp/` | MCP server 定义：stdio 或 http，含 `read_only` 标记 |
| `jobs/` | 定时任务：schedule + gate + agent + prompt |
| `generated/` | 由 `mcp export` 生成的各宿主配置 |
| `state/` | 每个门控的水位线、连续跳过计数 |
| `runs/` | 每次运行的记录（门控判定 + worker 输出尾部） |
| `log.jsonl` | 统一事件流：gate / run / agent / mcp |

**为什么不让 okdokit 常驻**：`okdo tick` 由系统 cron 每分钟调一次，跑完就退出。调度器崩了不会留下幽灵进程，也不会和系统 cron 抢生命周期。代价是分钟级精度（cron 本来就是分钟级）。

## 1. 为什么值得做

空跑的成本不是那句提示词，而是**会话冷启动**：system prompt + 工具 schema + memory + skills + 历史检索，通常几万 token 起。一个每小时跑一次、90% 时间没事可做的任务，一天烧掉的是一整天上下文预算，而不是 24 条短提示。

所以门控必须发生在**会话创建之前**。任何"在提示词第一句让模型先检查一下"的方案都只是省了探索，没省冷启动。

## 2. 社区现状（2026-12 扫描）

结论先说：**没有成熟插件**。相关实现最高 18 star，绝大多数 0 star 的实验品；但**协议已经收敛**，且两个宿主已把它做进内核。

| 项目 / 产品 | 形态 | 判定协议 | 失败策略 | 备注 |
|---|---|---|---|---|
| `scottgl9/openclaw-cron-hook` | OpenClaw 插件 | 退出码 `0`=跑 / `10`=跳 | 默认 fail-closed，可 `failOpen` | gate + task 双模式，per-rule env/cwd/timeout，in-flight 锁 |
| `superlowburn/hermes-jev-cron-gate` | Hermes 插件 | 复用原生 `{"wakeAgent": false}` | fail-open | 用便宜模型回答"现在跑有意义吗"，带 `max_consecutive_skips`、`log.jsonl` |
| `kartikey54/agent-ops-sample` | Claude Code 脚手架 | `state.json` + `{"triggers": []}` | 无 | 纯 stdlib，zero-token gate 的最小样例 |
| `elliottstorms/shell-fieldkit` | shell 库 | 无（preflight 只做断言） | fail-closed | lock/timeout/preflight/report，全是"无人值守失败"的坑 |
| LibreFang | 内核 | `pre_check_script` → 末行 `{"wakeAgent": false}` | 超时/异常 → 唤醒 | 另有 `pre_script` 负责取数注入，两者可共存 |
| meka | 内核 | `gate: {check, when: changed\|succeeded\|regex\|json-pointer}` | 声明式 | 把"变了才跑"做成谓词 |
| `@mono-agent/cron-adapter` | 库 | `preflight` argv → `{"run": false}` / `{"run": true, "input": "..."}` | fail-open + 超时 | 错误按稳定 error code 记录，不落原始输出 |
| Claude Code | 无 | — | — | 原生 cron 无"run only if"字段；社区靠外层 wrapper 兜 |
| Airflow / Temporal / GHA | 通用编排 | `ShortCircuitOperator` / schedule skip / `if:` | 成熟 | 思路同源，但不是 agent 场景 |

**判断**：这是"概念已收敛、实现很碎"的典型阶段。值得做的不是再造一个插件，而是**定一个协议 + 一层薄 runner**，让门控逻辑可复用、可观测、可单测。

## 2.5 Claude Code 的处理方式（对照）

Claude Code 有三个原生调度器（云 / 桌面 / `/loop`），**全都"到点就建一个全新会话"**，没有 run-only-if 字段。更关键的是它的 hook 体系补不上这个洞：

- `SessionStart` **不能阻断**——官方文档写明 exit 2 只把 stderr 给用户看，会话照常开始；
- `UserPromptSubmit` 能 `decision: "block"`，但此时会话已建、系统提示和 CLAUDE.md 已加载，冷启动的钱已经花了；
- `PreToolUse` 只能拦单次工具调用。

所以 hook 是"门内"控制，不是"门口"准入。唯一有门口的是自己用 cron / launchd / systemd / GitHub Actions 调 `claude -p`——社区标准做法就是外层 shell 指纹门控：**state 只在成功 run 后写**、`timeout` + `< /dev/null`、记录每次 skip。

官方 issue 也承认这个缺口：`#74547` 一个 CronCreate 任务空跑烧掉约 $500（已关闭）；`#96635`「便宜的检查发现没事就跳过这一轮」仍 open；`#99400`「用命令代替会话、只在失败时唤醒」仍 open——后两条正是本协议的方向。

可借鉴的四点：

1. **反向触发**（#99400 思路）：脚本成功 = 0 token，只有失败才叫 agent。比正向门控更彻底，Hermes 可用 `no_agent` + 失败唤醒实现。
2. **连续阻断上限**：Stop hook 连续阻断 8 次后被强制放行——"预算"是这类系统的必需件，不是可选项。
3. **出口协议要管两端**：准入（run/skip）+ 完成（`--output-format json` 的 `subtype` / `is_error` / `permission_denials` / `total_cost_usd`）。GATE/1 目前只覆盖前半段。
4. **失败语义必须显式**：官方文档明确"exit 1 不阻断""脚本路径写错（127）会静默禁用策略门"——和我们把 `on_error` 做成配置项是同一个教训。

## 3. 参考实现：Hermes 0.23.4（本机实测）

本机代码里已经有三块积木，不需要改内核：

| 能力 | 位置 | 语义 |
|---|---|---|
| `script` + wake gate | `cron/scheduler_prompt.py:21` `_parse_wake_gate` | 末行 JSON `{"wakeAgent": false}` → 跳过，不建会话、不投递 |
| 门控先于会话 | `cron/scheduler.py:2221-2245` | 脚本在 `_build_job_prompt` 之前跑，skip 时连 state.db 都不初始化 |
| `monitor_script/url` | `cron/monitor.py` | 对输出做 sha256，未变则静默；变了把 diff 注入 |
| `no_agent` | `cron/scheduler.py:1468+` | 脚本即任务，完全不过模型 |

缺口也清楚：只有一个 `{"wakeAgent": bool}` 位、没有 reason/指标/失败策略/跳过预算/干跑模式，且 cron 不传 job id 给脚本（所以每个门控要一个一行 shim）。

## 4. GATE/1 协议

门控脚本的标准输出 = 自由文本上下文（给模型看）+ **最后一行 JSON**（给调度器看）。

```json
{"v": 1,
 "decision": "run" | "skip",
 "reason": "3 new tickets",
 "context": {"new_files": ["a.txt"]},
 "not_before": 1796000000,
 "max_consecutive_skips": 6}
```

规则：

1. **决定不放在退出码里**。退出码只表示"门控自己有没有坏"（0 正常 / 非 0 故障）。决定放 JSON，才能穿过 wrapper、pipe、以及各平台互相冲突的退出码约定。
2. `reason` 只进日志，**不进提示词**——避免模型被判定理由带跑。
3. `context` 只在 `run` 时注入，且是门控已经取好的数据。模型不再重复调一次 API，既省钱又降幻觉。
4. `not_before` 支持退避：到点前连脚本都不执行。
5. 兼容层：JSON 解析失败时，依次尝试 `exit 10`（OpenClaw 约定）→ 空输出视为"无活" → 否则走失败策略。

## 5. 失败策略与三个反模式

- **fail-open vs fail-closed 要按语义选**：问"有活吗"的门控，坏了应该唤醒（否则永远静默）；问"能不能安全执行"的门控，坏了应该跳过。默认 open，可用 `OKDO_ON_ERROR=closed` 改。
- **跳过预算**：连续 N 次（默认 6）说"没有"后强制跑一次。一个永远说"没事"的门控，和一个坏掉的门控，行为完全一样——预算是唯一能区分它们的机制。
- **状态只在准入后推进**：runner 维护 `last_admit_at`，并把 `GATE_LAST_ADMIT_TS` 传给门控；默认再往前减 300s 重叠窗口。宁可重复处理一次，也不要因为上次跑到一半崩了而永久丢数据。
- **反模式**：用 LLM 门控去省 LLM 调用。只有当"跳过率 × 单次成本 > 门控成本"时才成立，且必须放在 L1 之后。

分层：

```
L0 水位线（文件 mtime / 游标 / flag）        微秒级，覆盖 80%
L1 确定性检查（SQL count / HTTP 状态 / 命令）  百毫秒级
L2 便宜模型分类（"现在跑有意义吗"）           仅模糊判断，必须 fail-open + 预算
```

## 6. 用法

### 门控

```bash
okdo check inbox-triage          # 干跑：不改状态、不写日志
okdo run inbox-triage -p exit    # 0=有活 10=没活；-p hermes 给 Hermes
okdo status                      # 跳过率 / 错误数 / 平均耗时
okdo commit inbox-triage --cursor 12345   # 手动提交水位线
```

### Agent Harness

```bash
# 内置 preset；也可以用 --command/--args 自定义任意 CLI Agent
okdo agent add claude --preset claude
okdo agent add codex  --preset codex
okdo agent add ds     --command /opt/bin/ds --args run --args '{{prompt}}' --timeout 900

okdo agent list                  # 已注册的 harness
okdo agent test claude           # 只打印展开后的 argv，不真跑
okdo agent remove claude
```

占位符：`{{prompt}}` `{{job}}` `{{run_id}}` `{{mcp_config}}` `{{gate_context}}`。
提示词投递方式两种：`argv`（拼进命令行）或 `stdin`（写进标准输入）。

### MCP 定义

```bash
okdo mcp add dingtalk --transport http --url https://mcp.example.com/mcp --header 'Authorization: Bearer xxx'
okdo mcp add local-fs --command npx --args -y --args @modelcontextprotocol/server-filesystem --args /data

okdo mcp list
okdo mcp export --target claude            # mcpServers JSON
okdo mcp export --target codex             # [mcp_servers.*] TOML
okdo mcp export --target hermes --write    # 写到 generated/，供 {{mcp_config}} 使用
```

`--read-only` 是默认值：门控只该拿到只读 server。worker 需要写能力时显式加 `--read-write`，
并在导出时用 `--read-only` 只给门控侧生成。

### 定时任务

```bash
okdo job add inbox-triage --schedule "*/30 * * * *" \
    --gate inbox-triage --agent claude --prompt "处理新工单" --timeout 1800

okdo job list
okdo job run inbox-triage --force   # 手动跑一次（--force 无视门控结论）
okdo job logs inbox-triage
okdo job pause inbox-triage
okdo job remove inbox-triage
```

`--schedule` 支持 5 段 cron 和 `every 30m` / `every 2h`。

### 调度器

```bash
okdo tick            # 处理所有到期任务；系统 cron 每分钟调一次
okdo init            # 建状态目录
okdo doctor          # 路径、版本、各类对象数量
```

```cron
* * * * *  /Users/meisheng/.hermes/scripts/okdokit/okdo.py tick >> ~/.okdokit/tick.log 2>&1
```

### 接进 Hermes cron（可选）

Hermes 自带调度与投递，可以把 okdo 只当门控用：

```bash
hermes cron create "every 30m" \
  "处理 ~/.hermes/cache/scratch/okdokit-inbox 里的新工单，逐条给出处置建议" \
  --script okdokit/run-demo-inbox.sh \
  --name "inbox-triage"
```

`script` 必须是 `$HERMES_HOME/scripts/` 内的文件；越界路径会被 `_resolve_script_path` 拒绝（已实测）。

## 6.5 门控怎么用 MCP（鉴权复用）

前提：门控脚本由任务编写方提供，通常要调 MCP 取数才能判定。**结论：不要让门控脚本持有凭据，把"取数"和"判定"拆开。**

| 形态 | 谁持有鉴权 | 适用 | 代价 |
|---|---|---|---|
| 宿主预取（`needs` 声明） | 宿主，复用已有 session/token | 默认，覆盖大多数 | 调度器要支持该字段 |
| 中继 CLI（`okdo call`，规划中） | 同一 profile 的 token 目录 | 条件分支、多步查询 | 每次冷启动一个 MCP session |
| 常驻 broker（`okdo serve`，规划中） | broker 独占刷新 | 高频、并发、需要 elicitation | 多一个进程 |

### 为什么不要通用 mcp2cli 包装

1. **stdio 的 env 是刻意洗过的**。`tools/mcp_tool_config._build_safe_env` 会把业务凭据从子进程环境里剥掉，只在 server 的 `env` 里交给它。通用 CLI 要么拿不到 key，要么你得把 key 复制进门控进程——而门控脚本是半可信代码，等于把长期凭据发给每个任务作者。
2. **OAuth token 只能有一个刷新者**。Hermes 把 token 存在 `HERMES_HOME/mcp-tokens/<server>.json`，并用 `acquire_refresh_fence` 串行化刷新。第二个进程自己刷新会和宿主抢 refresh token 轮换，一方必被踢。
3. **每次调用一个新进程 = 一次 MCP 握手**（initialize + tools/list），几百毫秒起步。门控的卖点是便宜，一个三步查询就把它变成秒级。
4. **信任/审批/熔断都在宿主的调用链里**（`mcp_tool_handlers` 的 trust gate、`_check_circuit_breaker`）。绕过它等于把策略层拆了。

### 落地顺序

1. 能用 shell / HTTP 一句话拿到的，别走 MCP——门控里最贵的不是 token，是失败模式。
2. 必须走 MCP 时，用声明式预取：job 里写 `needs`，宿主调完把结果以 JSON 交给门控（stdin 或 `$OKDO_INPUT`），门控只做判定：

   ```yaml
   needs:
     - {server: dingtalk, tool: search_user, args: {keyword: 月德}, as: approver}
   ```

3. 逃生口 `okdo call server.tool --json`：**import 宿主的实现，不要重写**——stdio 走 `_build_safe_env`，http 走 `HermesTokenStorage` + `acquire_refresh_fence`；只读工具白名单（`_tool_is_read_only`），非白名单拒绝；非交互模式下 `trust=ask` 直接 fail-closed，不允许绕过。
4. 高频或需要 elicitation 时上 `okdo serve`：127.0.0.1 / unix socket，按 job 发 30s capability token，调用进审计日志。

**实现细节**：Hermes 的 `.py` cron 脚本跑在项目的 dependency venv 上（`_posix_cron_script_argv` → `project_python`），所以 `okdo call` 必须用 `.py` shim 才能 import 到 Hermes 的 MCP 栈；`.sh` shim 没有这条路径。

**安全基线**：把门控当 CI job 对待——不给长期凭据、只读优先、短 TTL、每次调用可审计。

## 6.6 跨 Agent 的凭据归属：别复用鉴权，收敛鉴权

"门控复用 Agent 已有的鉴权"在单宿主成立，跨宿主不成立——每家的 token 存储都不一样，而且都在变：

| 宿主 | MCP 配置 | OAuth 凭据存哪 |
|---|---|---|
| Hermes | `~/.hermes/config.yaml` `mcp_servers` | `~/.hermes/mcp-tokens/<server>.json`，带刷新栅栏 |
| Claude Code | `~/.claude.json`、项目 `.mcp.json` | macOS Keychain `Claude Code-credentials`，键是 `server\|sha256({type,url,headers})[:16]` |
| Codex CLI | `~/.codex/config.toml` `[mcp_servers.*]` | `mcp_oauth_credentials_store = auto\|file\|keyring` |
| Cursor / VS Code | `mcp.json` | 客户端自己的 secret storage |

写四个 token 适配器，等于给自己维护四个私有格式，任何一次客户端升级都可能失效。

**正确方向是反过来：让 Agent 复用你的凭据持有者。** 起一个本地 MCP hub，凭据只配一次；Agent 通过 MCP 面连它，门控通过 CLI/HTTP 面调它。这样"鉴权复用"变成"单一凭据源"，与宿主数量无关。

现成的 hub（不必自己造）：

| 项目 | star | 形态 |
|---|---|---|
| `open-webui/mcpo` | 4.4k | MCP → OpenAPI，门控直接 HTTP 调 |
| `agentgateway/agentgateway` | 6.5k | Agent 代理 + MCP，带策略 |
| `sparfenyuk/mcp-proxy` | 2.8k | stdio ↔ Streamable HTTP 桥 |
| `samanhappy/mcphub` | 2.8k | 自托管网关 + 控制面 |
| `metatool-ai/metamcp` | 2.8k | 聚合 / 编排 / 中间件 |
| `docker/mcp-gateway` | 1.7k | 容器化网关 + CLI |

两条落地路径：

1. **静态 token 类**（多数企业内部 MCP）：不需要 hub。规划中的 `okdo call` 读各家的 `mcpServers` 配置（`.mcp.json` / `config.toml` / `config.yaml`）导入 server 定义，spawn 时注入它自己的 env。**只读配置，不读 token**——配置里本来就是 API key，读它不增加暴露面。
2. **OAuth 类**（SaaS MCP）：必须 hub。让 hub 持有登录态并负责刷新，Agent 侧只留一个条目（`command: okdo, args: [mcp]`），门控侧调 CLI。刷新者唯一，不会互相踢。

安全边界：hub 用 stdio，不监听端口；凭据文件 0600、仅当前用户可读；按 profile 分工具面（`gate` 只读 / `agent` 全量）；门控拿的是短时 capability token，不是长期凭据。

**mcp2cli 的定位要修正**：它适合做"配置 → CLI"的翻译层（跨宿主导入 `mcpServers` 定义），不适合当"鉴权层"（持有/刷新 token）。前者是它擅长的，后者一定会和宿主打架。

## 7. 现状与下一步

**已实现（v0.2）**

- GATE/1 门控引擎 + 三种输出协议（`-p hermes|exit|json`）
- Agent harness 注册表：任意 CLI Agent，占位符展开、argv/stdin 两种投递、超时树杀
- MCP 定义注册表：stdio / http / sse，三格式导出（claude / codex / hermes）
- 任务注册表 + `tick` 调度：5 段 cron 与 `every Nm`、同槽去重、每任务文件锁、run record、`notify_command` 钩子

**未实现（按优先级）**

1. `okdo mcp serve`：本地 MCP hub（**仅 stdio**，一个条目给所有 Agent；门控走 `okdo call`），凭据只配一次；
2. `okdo call`：门控内调 MCP，只读白名单 + 短时 capability token + 审计；
3. `needs` 预取：job 声明依赖，准入前由宿主取数，门控只做判定；
4. 结果交付：把 run 输出推到 IM / webhook，现在只有 `notify_command` 这个原始钩子；
5. 多机：文件锁换成 DB 租约，支持同一份 jobs 在多台机器上跑。

**设计边界**：okdokit 只做"准入 + 编排 + 定义管理"，不做 Agent 运行时，也不持有长期凭据。

## 8. 落地检查清单

- [ ] 门控 < 20s，无交互，不依赖登录态（登录失效要能在 1s 内报错，而不是花整轮去发现）
- [ ] 同一门控并发安全（in-flight 锁；cron 重入时不要双跑）
- [ ] 输出有上限（默认 8KB），否则一次脏数据能把提示词撑爆
- [ ] 日志有 reason / 耗时 / 错误码——没有这些，坏门控是隐形的
- [ ] 有 `check` 干跑，且干跑不污染水位线
- [ ] 误跳代价 > 重跑代价时，宁可选 fail-open + 重叠窗口
- [ ] worker 超时小于 job 锁的 stale 时间，否则下一轮会双跑
- [ ] `tick` 的退出码不要用来判断任务结果——结果在 run record 里

## 9. 传输选择：为什么 Agent 面默认 stdio

MCP 规范的原话是 **"Clients SHOULD support stdio whenever possible"**。stdio 是唯一"所有客户端都保证支持"的传输，也是唯一没有监听端口的传输。

| 维度 | stdio | Streamable HTTP | HTTP+SSE |
|---|---|---|---|
| 规范状态 | 标准 | 标准，但语义仍在改（2026-07 修订移除了 GET 流和协议级会话） | 2025-03 起 deprecated，新实现 SHOULD NOT 采用 |
| 谁启动 server | Agent 拉起子进程 | 独立进程 / 服务 | 同 HTTP |
| 网络暴露 | 无 | 必须校验 `Origin`（防 DNS rebinding）、只绑 127.0.0.1、加鉴权 | 同 HTTP |
| 客户端支持 | 全部 | 多数，但每家配置字段不同 | 只有旧客户端 |
| 多客户端共享 | 否（N 个 Agent = N 个进程） | 是 | 是 |
| 跨机器 | 否 | 是 | 是 |

选 stdio 的三个理由：

1. **兼容性**：它是规范里 SHOULD 级的基线。HTTP 传输两年内改了两版语义，跟着它做默认面等于给自己埋升级债。
2. **攻击面**：hub 持有凭据，而没有监听端口就没有 DNS rebinding、Origin 伪造、端口冲突和防火墙例外。本地单用户工具，少一个网络面就是少一整类漏洞。
3. **生命周期**：stdio server 由 Agent 拉起、随会话结束，不需要守护进程、端口分配和 supervisor。

代价也要认：N 个 Agent 会拉起 N 个 hub 进程，缓存不共享；OAuth 刷新必须靠文件锁而不是内存单例；不能跨机器。**这些代价在当前场景下可以接受**——使用方就是本机和容器内的 Agent，不需要共享会话，也不需要跨主机。

所以 `serve` 只做一面：

```
okdo mcp serve --stdio     # 唯一形态：所有 Agent 共用一个配置条目
```

**决定：不做 HTTP 监听面。** 不引入 `Origin` 校验、端口绑定、capability token 这一整套；少一个网络面就少一整类漏洞。重新评估的触发条件只有一个：出现"Agent 不在本机、也不在同一容器"的部署。

**凭据只配一次与传输无关**——传输只决定"hub 怎么被拉起来"。

门控面则是 CLI 优先（`okdo call`），不是 MCP：门控是短命子进程，为一次查询付 initialize + `tools/list` 的握手成本不划算。

## 10. 决策记录

- **ADR-001 传输只用 stdio**：使用方是本地与容器内 Agent，不引入 HTTP 监听面。重评触发：出现跨主机部署。
- **ADR-002 不做常驻调度器**：`okdo tick` 由系统 cron 驱动，跑完即退；崩溃不留幽灵进程。
- **ADR-003 凭据不进门控**：okdokit 只存"怎么连"，token 归宿主或 hub；门控只读、短 TTL。
- **ADR-004 门控决定不进退出码**：退出码只表示门控自身故障；决定放 JSON，兼容各宿主互相冲突的约定。
- **ADR-005 状态只在准入后推进**：带重叠窗口，宁可重复处理，也不因崩溃丢窗口。