# job-scheduling Specification

## Purpose
定义"什么时候该跑"以及任务如何把时间、准入与执行绑定在一起，使一台机器上的多个定时任务可以被统一注册、统一观测、互不干扰地调度。
## Requirements
### Requirement: 任务把时间、准入与执行绑定为一个可注册对象

任务 MUST 至少包含名字、调度表达式、提示词三要素，并可选择绑定门控与 harness。名字匹配 `^[a-z0-9][a-z0-9_-]{0,63}$`，同名注册 MUST 覆盖而不是复制。

#### Scenario: 注册一个带门控的任务

- **WHEN** 用户注册 `inbox`，调度 `*/30 * * * *`，门控 `inbox-triage`，harness `claude`
- **THEN** 任务可被列出，显示调度、门控、harness 与最近状态
- **AND** 缺少指标时以 `-` 显示，不臆造数据

#### Scenario: 缺少提示词

- **WHEN** 用户注册任务但未提供提示词
- **THEN** 注册被拒绝并提示需要 `--prompt`

### Requirement: 调度表达式支持 cron 与固定间隔

系统 MUST 支持五段 cron（分 时 日 月 周）与固定间隔两种表达式，按本机时区解释；解析失败 MUST 在注册时拒绝，而不是在运行时空转。固定间隔（`seconds >= 60`）判定到期时 MUST 允许 5 秒定时器抖动容差并妥善处理系统时钟回拨。`jobs/` 目录下的任务文件名（stem）MUST 与定义内 `name` 一致，不一致时 MUST 隔离并记录 `job_invalid`。手工 `okron job run` MUST NOT 覆盖定时 Cron 任务的 `last_slot`；带 `--force` 强行越过门控 `skip` 时 MUST NOT 增加门控连续跳过计数。

#### Scenario: cron 到期

- **WHEN** 任务调度为 `*/5 * * * *` 且当前时间为 15:05
- **THEN** 该任务在 15:05 这一分钟到期一次

#### Scenario: 固定间隔抖动容差

- **WHEN** 任务调度为 `every 1m` 且距上次运行已过 58 秒
- **THEN** `job_is_due` 判定为到期

#### Scenario: 手工触发不抑制定时槽位

- **WHEN** 定时 Cron 任务在 15:00 被用户手工执行 `okron job run`
- **THEN** 15:00 的 `last_slot` 不被覆盖，后续定时 `tick` 仍可按槽位判断

#### Scenario: 非法表达式

- **WHEN** 用户输入 `every 5 minutes`（不支持的语法）
- **THEN** 注册被拒绝，错误说明支持的两种形式

### Requirement: 同一时间槽只执行一次

调度器 MUST 记录每个任务最近执行的槽位；同一槽位重复触发（例如两分钟内被调用两次）MUST 跳过，不得重复执行。

#### Scenario: 重复触发去重

- **WHEN** 15:00 已执行过，15:00:30 再次触发
- **THEN** 第二次判定为已执行，直接返回
- **AND** 不产生新的 run record

### Requirement: 单任务单飞

同一任务 MUST 在执行期间持有独占锁，第二个调度周期发现锁未释放时 MUST 跳过本轮，并在审计日志记录 `locked`；锁在超过 stale 阈值后 MUST 可被回收。手工 `okron job run` 与调度周期共用同一把锁。

#### Scenario: 长任务跨过下一个周期

- **WHEN** 任务本轮仍在运行，下一分钟再次到期
- **THEN** 新一轮被跳过，记录 `locked`
- **AND** 本轮结束后下一周期可正常执行

### Requirement: 每次执行都留下可复核的记录

系统 MUST 为每次执行写一份 run record，包含运行标识、任务、harness、开始时间、门控判定、状态、退出码、耗时与输出尾部；状态取值至少包含 `ok`、`error`、`skipped`、`timeout`。

#### Scenario: 跳过也有记录

- **WHEN** 门控判定跳过
- **THEN** 生成状态为 `skipped` 的 run record
- **AND** 其中不包含 worker 输出，也不产生会话

#### Scenario: 输出被截断

- **WHEN** worker 输出超过上限
- **THEN** record 只保留尾部并标注截断
- **AND** 不因日志过大拖垮调度

### Requirement: 调度器本身无常驻状态

`tick` MUST 由外部定时器（系统 cron）周期性调用，执行完即退出；系统 MUST NOT 依赖常驻守护进程维持调度。

#### Scenario: 进程崩溃后可恢复

- **WHEN** 上一次 `tick` 被杀死
- **THEN** 下一次 `tick` 依据文件状态继续工作
- **AND** 不出现"幽灵调度器"继续触发任务

### Requirement: 到期任务并发执行

`tick` MUST 并发执行同一轮到期的多个任务，并发上限为 `OKRON_TICK_PARALLEL`（默认 4），避免单个长任务把其余到期任务推迟到下一分钟。并发 MUST NOT 破坏单任务单飞锁：同一任务被两次 `tick` 同时命中时只有一次执行。

#### Scenario: 长任务不阻塞其他任务

- **WHEN** 两个任务在同一分钟到期，各自的 worker 耗时 1 秒
- **THEN** 本轮 `tick` 的总耗时接近 1 秒而不是 2 秒

#### Scenario: 并发下的单飞

- **WHEN** 某个任务已持有锁时本轮到期
- **THEN** 该任务本轮被跳过，其余任务照常执行

### Requirement: 单个坏定义不得影响其他任务

`tick` MUST 逐任务校验持久化定义并隔离失败：调度表达式非法、缺字段、类型错误时只跳过该任务，写一条 `job_invalid` 告警（同一问题只告警一次，修好后再坏算新事件），其余任务照常调度；MUST NOT 让整轮 `tick` 退出。

#### Scenario: 手写的坏 cron

- **WHEN** `jobs/` 下有一份 `{"schedule":{"kind":"cron","expr":"nope"}}` 的定义
- **THEN** 该任务被跳过并记 `job_invalid` 告警
- **AND** 同一分钟的其它任务照常执行，`tick` 退出码为 0

### Requirement: 任务没起来也要留 run record

任务在 worker 启动前就失败（门控文件被删、agent 未注册、配置非法）时，系统 MUST 写一条 `status=error` 的 run record，并更新任务的 `last_status`，使 `okron job logs` 能看到这次失败；MUST NOT 只留一行日志。

#### Scenario: 门控文件缺失

- **WHEN** 某个任务引用的门控脚本不存在
- **THEN** 该任务本轮 `status=error`，run record 的 `stderr_tail` 说明原因
- **AND** 同一轮其他任务照常执行

### Requirement: run record MUST 记录执行协议与 ACP 会话元数据

每次执行 MUST 在 run record 中记录 `protocol`（`cli` 或 `acp`）。ACP 执行还 MUST 记录 `session_id` 与 `stop_reason`（Provider 返回时）；字段缺失时 MUST 写 `null`，不得伪造。

#### Scenario: ACP 任务成功

- **WHEN** 一个绑定 ACP agent 的任务通过门控并执行成功
- **THEN** run record 的 `protocol` 为 `acp`
- **AND** 包含本次 `session_id` 与 `stop_reason=end_turn`

#### Scenario: CLI 任务保持兼容

- **WHEN** 旧任务绑定 CLI agent 执行
- **THEN** run record 的 `protocol` 为 `cli`
- **AND** `session_id` 与 `stop_reason` 为 `null`

### Requirement: 定时任务的 ACP 执行 MUST 是 ephemeral 的

`tick` 触发的 ACP 执行 MUST 在每次 run 中启动并关闭 Provider，不得依赖常驻调度器；后续 webhook `serve` 的 resident 会话不属于本条约束。

#### Scenario: tick 退出后无 Provider

- **WHEN** 一次 ACP run 完成或超时
- **THEN** `tick` 退出时该 Provider 子进程已被回收
- **AND** 下一次 run 重新完成 `initialize` 与 `session/new`

### Requirement: 任务失败重试与退避

任务 MUST 支持统一的 `max_retries`（0..10，定时/手工任务默认 0，Webhook 任务默认 2）、`retry_backoff_s`（0..3600，默认 30）与 `retry_jitter_s`（0..3600，默认 0），CLI 参数为 `--max-retries`、`--retry-backoff`、`--retry-jitter`，并 MUST 移除独立 `--webhook-max-retries`、`--webhook-retry-backoff`、`--webhook-retry-jitter` 参数（仅在读取既有磁盘 JSON 时兼容旧字段）。定时或手工执行遇 `error`/`timeout` 时 MUST 在进程内按退避与抖动重试并记录 `attempts`；Webhook 事件分发 MUST 交由队列统一退避重试，不得在进程内再次 sleep 重试。

#### Scenario: 首次失败后重试成功

- **WHEN** 定时任务配置 `max_retries=2`、`retry_backoff_s=0`，执行器第一次返回 error 第二次返回 ok
- **THEN** 最终 run record 状态为 `ok` 且 `attempts=2`

#### Scenario: 拒绝旧的 Webhook 专属重试参数

- **WHEN** 用户执行 `okron job add` 并传入 `--webhook-max-retries`、`--webhook-retry-backoff` 或 `--webhook-retry-jitter`
- **THEN** 命令因未知参数失败

### Requirement: 运行记录自动裁剪

当配置 `runs_keep`（默认 200，0 表示关闭，环境变量 `OKRON_RUNS_KEEP` 可覆盖）大于 0 时，`tick` 与 Webhook 分发完成后 MUST 按任务保留最新 `runs_keep` 条记录并删除更旧记录。`okron runs prune`（及自动裁剪）MUST 同时回收 `runs/<job>/artifacts/` 与 `state/call-artifacts/<job>/` 中的受控 `okron call` 产物文件并在结果中报告 `artifacts_removed`，且不得把产物计入 `okron job logs` 的运行记录列表。

#### Scenario: tick 后自动裁剪

- **WHEN** `runs_keep=2` 且某任务已有 4 条运行记录后执行 `tick`
- **THEN** 该任务 `runs/<job>/` 下仅保留最新 2 条 JSON

#### Scenario: 清理 call 产物不影响运行记录

- **WHEN** 任务存在 `runs/<job>/artifacts/*.json` 与 `state/call-artifacts/<job>/*.json` 并执行 `okron runs prune --keep 1 --max-age-days 0`
- **THEN** 超出保留策略的产物被删除且返回结果包含 `artifacts_removed`
- **AND** `okron job logs <job>` 仅返回真实运行记录

### Requirement: Cron 宏

调度表达式 MUST 支持 `@hourly`、`@daily`、`@midnight`、`@weekly`、`@monthly`、`@yearly`、`@annually` 宏并等价展开为 5 段 Cron。

#### Scenario: 注册 @daily 任务

- **WHEN** 用户执行 `okron job add daily --schedule @daily --prompt hi`
- **THEN** 任务注册成功且在每天 00:00 到期

### Requirement: 按年龄裁剪运行记录

新增配置 `runs_max_age_days`（0..3650，默认 0 关闭，`OKRON_RUNS_MAX_AGE_DAYS` 可覆盖）与 `runs prune --max-age-days N`；裁剪 MUST 删除 mtime 早于阈值的 run record，即使其仍在 `runs_keep` 保留数量内。

#### Scenario: 删除过期记录

- **WHEN** 任务有一条 2020 年 mtime 的记录和一条新记录，配置 `runs_max_age_days=1` 后执行裁剪
- **THEN** 旧记录被删除，新记录保留

### Requirement: 通知重试

`notify_command` 失败 MUST 最多重试 3 次并记录 `kind=notify action=retry` 审计行；全部失败 MUST 触发 `notify_failed` 告警。

#### Scenario: 首次失败重试成功

- **WHEN** 通知命令首次退出非零、第二次成功
- **THEN** 任务执行记录正常写入通知文件，日志包含一次 notify retry

### Requirement: Webhook 限流任务配置

任务定义 MUST 支持 `webhook_rate_per_min` 整数字段（0..=60000，默认 0），且仅允许用于 `schedule=webhook` 任务；非法（非整数、越界）或用于非 webhook 任务 MUST 在 `job add` 与定义校验时拒绝。CLI MUST 提供 `--webhook-rate-per-min <N>` 并持久化到任务定义。

#### Scenario: 拒绝非法限流配置

- **WHEN** 用户传入 `--webhook-rate-per-min 60001`、负数或用于 `every 5m` 任务
- **THEN** `job add` 失败并返回非零退出码

#### Scenario: 持久化合法限流配置

- **WHEN** 用户为 webhook 任务传入 `--webhook-rate-per-min 120`
- **THEN** 任务定义保存 `webhook_rate_per_min: 120` 且任务不被定义校验标记为损坏

### Requirement: Cron 任务时区与 DST 调度

Cron 任务 MUST 支持可选 `timezone` 字段（CLI `--timezone <IANA>`），值为合法 IANA 时区名称（最长 128 字符），任务定义与 `job add` MUST 拒绝非法名称以及用于非 cron（interval/webhook）任务的时区配置；未配置时 MUST 保持系统本地时区行为。到期判断 MUST 将当前时间转换为任务时区后再匹配 Cron 的分钟/小时/日/月/星期字段：春季前跳不存在的时间 MUST NOT 匹配；秋季回拨同一墙上时间出现两次时两次 MUST 均匹配。`last_slot` MUST 按任务时区墙上分钟计算并兼容历史格式；当 `last_slot` 相同且距 `last_run_at` 小于 120 秒时 MUST 跳过重复 tick，但秋季回拨相隔约一小时的第二次同一墙上分钟 MUST 允许再次触发。`save_run_state` MUST 使用与到期判断一致的任务时区槽位。

#### Scenario: 指定时区按当地 Cron 时间触发

- **WHEN** 任务配置 `schedule="0 9 * * *"` 与 `--timezone Asia/Shanghai`
- **THEN** UTC 00:59（当地 08:59）不触发，UTC 01:00（当地 09:00）触发，同一当地分钟再次 tick 不重复触发

#### Scenario: 春季前跳跳过不存在时间

- **WHEN** 任务为 `30 2 * * *`、`timezone=America/New_York`，在 2026-03-08 DST 前跳日
- **THEN** 当地 02:30 不存在，该日不触发；次日当地 02:30 正常触发

#### Scenario: 秋季回拨同一墙上时间触发两次

- **WHEN** 任务为 `30 1 * * *`、`timezone=America/New_York`，在 2026-11-01 回拨日
- **THEN** 05:30 UTC（EDT 01:30）与 06:30 UTC（EST 01:30）均触发，同分钟 30 秒后的重复 tick 被去重

#### Scenario: 拒绝非法时区

- **WHEN** 用户传入未知 IANA 名称，或为 interval/webhook 任务指定 `--timezone`
- **THEN** `job add` 失败；加载包含非法时区的 cron 定义时 MUST 标记问题并跳过执行

### Requirement: 任务级 MCP 按需挂载与唤醒前准入预检

任务定义（`JobDef`）与 `okron job add` MUST 支持可选 `--mcp <s1,s2>`（逗号分隔或重复传入）与 `--require-mcp <s1>` 字段，校验服务器名称匹配 `mcp::name_re()`、不含 `__`、已注册且 `enabled=true`，且当同时配置 `mcp` 时 `require_mcp` 每一项 MUST 属于 `mcp` 子集。配置 `require_mcp` 的任务在门控返回 `run` 后、唤醒 Agent 前 MUST 执行必需上游连通与凭据预检；任一必需上游不可用时 MUST fail-closed 阻断唤醒，直接写入 `status="error"`、`attempts=0` 与 `mcp_preflight` 字段的 run record，并触发 `mcp_required_unavailable` 告警。对 ACP 任务，系统 MUST 将 `mcp` 与 `require_mcp` 透传至 `mcp serve --servers / --require` 且仅按作用域内上游计算 `mcp_digest`；对 CLI 任务，系统 MUST 注入 `OKRON_MCP_SERVERS`（配置了 `mcp` 时）。

#### Scenario: 必需上游不可用时阻断唤醒

- **WHEN** 任务配置 `--mcp core,opt --require-mcp core` 且 `core` 不可连接或凭据缺失，门控返回 `run`
- **THEN** 系统不唤醒 Agent，生成 `status="error"`、`attempts=0` 且包含 `mcp_preflight` 失败明细的 run record
- **AND** 日志记录 `kind=alert, code="mcp_required_unavailable"`

#### Scenario: 非法或越界作用域在注册时拒绝

- **WHEN** 用户执行 `okron job add` 传入未注册/禁用服务器，或 `--mcp a --require-mcp b`
- **THEN** 命令拒绝注册并返回非零退出码

#### Scenario: ACP 按作用域计算指纹与挂载上游

- **WHEN** 任务仅配置 `--mcp alpha` 并绑定启用 `mcp_hub` 的 ACP Agent
- **THEN** 启动 Hub 时携带 `--servers alpha`，且修改无关上游 `beta` 不会导致该任务常驻会话重建

