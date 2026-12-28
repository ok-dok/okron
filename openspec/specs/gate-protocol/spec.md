# gate-protocol Specification

## Purpose
定义定时任务在唤起 Agent 之前必须通过的准入判定契约，使"没有活"的调度只付出一次本地脚本执行的成本，而不产生任何会话开销。
## Requirements
### Requirement: 判定结果以 stdout 最后一行为准

门控脚本 MUST 通过 stdout **最后一行非空文本**输出一个 JSON 对象作为判定结果，字段至少包含 `decision`，取值为 `run` 或 `skip`。系统 MUST NOT 接受旧版 `wakeAgent` 字段替代 `decision`，也 MUST NOT 将空输出隐式解释为 `skip`；缺少合法 `decision` 或 stdout 为空时一律按 `parse_error` 失败处理。其余输出（日志、进度）可以自由写到前面的行或 stderr。

#### Scenario: 跳过时输出 skip

- **WHEN** 门控脚本判断没有待处理数据
- **THEN** 最后一行输出 `{"v":1,"decision":"skip","reason":"inbox empty"}`
- **AND** 宿主不创建 Agent 会话

#### Scenario: 空输出或旧版 wakeAgent 判定失败

- **WHEN** 门控脚本以 0 退出但 stdout 为空或仅输出 `{"wakeAgent": false}`
- **THEN** 判定记为门控失败（`source=error`、`code=parse_error`），连续失败计数 +1

### Requirement: 判定字段类型错误按门控失败处理

系统 MUST 校验判定对象中的 `not_before`（epoch 数字）与 `max_consecutive_skips`（非负整数）。字段类型不符 MUST 视为门控失败：走失败策略、计入连续失败、可触发断路器；MUST NOT 抛异常越过状态机（否则状态不保存、断路器永远不开）。

#### Scenario: 时钟写成 ISO 字符串

- **WHEN** 门控输出 `{"decision":"skip","not_before":"2026-01-01T00:00:00"}`
- **THEN** 该次判定记为门控失败（`source=error`），连续失败计数 +1
- **AND** 达到阈值后断路器正常打开，而不是每个 tick 重复崩溃、永不暂停

### Requirement: 判定对象支持可选的上下文与调度提示

系统 MUST 接受判定对象中的可选字段：`context`（任意 JSON，作为任务提示词的补充材料）、`not_before`（epoch 秒，早于该时间不再复查）、`max_consecutive_skips`（本次覆盖跳过预算）、`reason`（人类可读原因）。

#### Scenario: 携带上下文准入

- **WHEN** 门控判定 `decision=run` 且 `context={"count":3,"ids":["a","b","c"]}`
- **THEN** 上下文以固定格式追加到任务提示词
- **AND** 上下文超过上限时按字符截断并注明截断

### Requirement: 退出码只表示门控自身健康

门控进程的退出码 MUST NOT 承载"跑/不跑"的语义，只能表示脚本是否正常完成。`0` 表示正常，非 `0`（含 `10`）一律表示门控故障（`crashed`）；判定一律从 `exit 0` 时的 stdout 最后一行解析。

#### Scenario: 非零退出码按门控故障处理

- **WHEN** 门控脚本以 `10`（空输出或带 JSON）退出
- **THEN** 系统将其视为门控失败（`code=crashed`），不得隐式视为 `skip`

### Requirement: 支持三种宿主输出协议

同一份门控逻辑 MUST 能以 `hermes`、`exit`、`json` 三种协议输出，供不同宿主消费：`hermes` 输出 `{"wakeAgent": false}` 表示跳过；`exit` 以退出码 `10` 且 stdout 为空表示跳过；`json` 原样输出判定对象。

#### Scenario: 跨宿主复用

- **WHEN** 同一门控以 `-p exit` 被调用且判定跳过
- **THEN** 进程退出码为 `10` 且 stdout 为空
- **AND** 以 `-p hermes` 调用时 stdout 为 `{"wakeAgent": false}`

### Requirement: 失败策略必须显式可选

门控超时、崩溃、输出不可解析时，系统 MUST 按 `on_error` 策略处理：`open`（视为有活，继续执行）为默认，适用于"问有没有活"；`closed`（视为无活，跳过并告警）适用于"问能不能安全执行"。

#### Scenario: 门控崩溃时默认放行

- **WHEN** 门控脚本因未捕获异常退出且 `on_error=open`
- **THEN** 判定为 `run`，原因标记为门控故障
- **AND** 审计日志记录 `crashed`

#### Scenario: 安全场景失败即拒绝

- **WHEN** 门控崩溃且 `on_error=closed`
- **THEN** 判定为 `skip`，并记录失败原因
- **AND** 连续失败达到预算时触发告警而不是静默

### Requirement: 跳过预算防止"门控坏了却永远不跑"

系统 MUST 维护每个门控的连续跳过计数；当计数达到 `max_consecutive_skips`（默认 6）时，下一次调度强制判定为 `run`，并在原因中注明是预算触发。

#### Scenario: 连续跳过触发强制运行

- **WHEN** 同一门控连续 6 次判定跳过
- **THEN** 第 7 次判定为 `run`，原因包含预算说明
- **AND** 计数在任一 `run` 后归零

### Requirement: 水位线只在准入后推进

门控状态（水位线、计数、最后准入时间）MUST 只在判定为 `run` 时推进，并向过去留出重叠窗口（默认 300 秒）；判定为 `skip` 时不得推进水位线。

#### Scenario: 崩溃不丢窗口

- **WHEN** 任务准入后 worker 执行失败
- **THEN** 水位线不因失败回退，重叠窗口覆盖可能遗漏的数据
- **AND** 下一次调度可以重复消费重叠窗口内的数据

#### Scenario: 干跑不污染状态

- **WHEN** 以 `check` 方式运行门控
- **THEN** 不写状态、不写日志、不推进水位线
- **AND** 输出与真实判定一致以便对比

### Requirement: 连续失败后打开断路器

门控进程连续失败（崩溃、超时、输出不可解析）达到 `OKRON_MAX_ERRORS`（默认 3）次时，系统 MUST 停止按失败策略唤起床，改为暂停该门控并在 `OKRON_ERROR_BACKOFF`（默认 300 秒）后重试；每次重试仍失败时退避时间按指数增长（上限 16 倍）。暂停 MUST 产生一条 `circuit_open` 告警审计行，且**同一轮故障事件只告警一次**（连续失败计数归零后再次打开才算新事件；`source=gate` 与 `source=budget` 恢复执行时 MUST 同样将 `consecutive_errors` 清零并移除 `last_error`）；`opened` 判定 MUST 基于跃迁（`prev_errors < limit && errors >= limit`）；`okron status` MUST 显式列出处于打开状态的断路器。

#### Scenario: 连续失败后暂停

- **WHEN** 门控连续第 3 次崩溃且 `OKRON_ON_ERROR=open`
- **THEN** 该次判定为 `skip` 且 `source=circuit`，不再唤醒 Agent
- **AND** 写入 `{"kind":"alert","code":"circuit_open"}` 审计行

#### Scenario: 冷却期内不重复执行

- **WHEN** 断路器已打开且冷却时间未到
- **THEN** 直接返回 `skip`（`source=backoff`），不执行门控脚本

#### Scenario: 门控恢复或跳过预算耗尽后自动闭合

- **WHEN** 冷却结束且门控本次执行成功（`source=gate` 或 `source=budget`）
- **THEN** 连续失败计数归零并移除 `last_error`，恢复按正常判定结果处理

### Requirement: 门控脚本可选系统沙箱

系统 MUST 支持配置 `gate_sandbox=off|auto|sandbox-exec|bwrap`（默认 `off`，环境变量 `OKRON_GATE_SANDBOX` 可覆盖）。当配置为非 `off` 时，每次门控脚本执行 MUST 在对应系统沙箱内运行：macOS 使用 `sandbox-exec`，Linux 使用 `bwrap`。沙箱 MUST 拒绝 `$OKRON_HOME` 及其关键子目录/日志文件为软链（fail-closed）；MUST 禁止门控读写 `$OKRON_HOME/secrets` 与引擎内部 `$OKRON_HOME/internal`（含门控水位、缺陷记录、写标记、内部锁与 Broker 令牌）；MUST 禁止门控改写 `$OKRON_HOME` 下的定义、配置以及 `locks/`、`run/` 目录本身（即使 `$OKRON_HOME` 位于 `/tmp` 或 `$TMPDIR` 下亦 MUST 重新收紧为只读）；MUST 仅允许写 `state/`（`GATE_STATE`）、`log.jsonl`（及轮转副本）、临时目录，以及已存在时的单个 `broker.sock` socket 文件。macOS Seatbelt MUST 收敛危险 `mach-lookup`（如 `launchd`、`launchservicesd`、`SecurityServer`、`securityd.xpc`、`com.apple.lsd.*`）；Linux `bwrap` MUST 启用 `--unshare-pid --unshare-ipc --new-session`。网络与子进程 MUST 保持可用，门控协议与 `GATE_*` 环境变量 MUST 不变。配置值非法或所需后端不可用时，门控执行 MUST fail-closed（返回明确沙箱错误且 MUST NOT 执行脚本）。

#### Scenario: 沙箱阻止读取 secrets/internal 与改写定义

- **WHEN** `gate_sandbox=auto` 且后端可用时执行门控脚本（即使 `OKRON_HOME` 位于 `/tmp` 下）
- **THEN** 脚本读取 `$OKRON_HOME/secrets/*` 与 `$OKRON_HOME/internal/*` 均失败且内容不出现在输出中
- **AND** 脚本写入 `$OKRON_HOME/jobs/*`、`config.json`、`locks/`、`run/` 均失败
- **AND** 脚本仍可写入 `GATE_STATE` 指向的 `$OKRON_HOME/state`

#### Scenario: 沙箱拒绝软链组件

- **WHEN** `$OKRON_HOME/state` 被替换为软链且启用 `gate_sandbox=auto`
- **THEN** 门控执行 fail-closed 返回沙箱错误且不执行脚本

#### Scenario: 沙箱内允许 okron call 与内置模板

- **WHEN** `gate_sandbox=auto` 且后端可用时运行内置 `basic` 模板或调用 `okron call` 的门控
- **THEN** 子进程与网络可用，`okron call` 能正常写审计日志并返回工具结果

#### Scenario: 后端不可用时失败关闭

- **WHEN** 配置了不可用的沙箱后端执行门控
- **THEN** 门控返回 `sandbox error` 且脚本不产生任何副作用

### Requirement: GitHub PR 变更文件门控模板

`okron gate init github-pr-files [--name <gate>]` MUST 生成遵循 `GATE/1` 协议的门控脚本，读取 `OKRON_EVENT_FILE` 中的事件 JSON 数组，校验仓库名与 PR 编号后分页调用 `{GITHUB_API_BASE}/repos/{owner}/{repo}/pulls/{number}/files?per_page=100&page=N`（默认 `https://api.github.com`，最多 10 页 / 1000 条），从 `GITHUB_TOKEN_ENV`（默认 `GITHUB_TOKEN`）读取令牌并放入请求头（缺失或超过 1000 文件时非零失败）。脚本 MUST 收集 `filename` 与 `previous_filename` 并按逗号分隔的 `FILTER_PATHS` / `EXCLUDE_PATHS` glob 匹配，命中返回 `run`（`context` 携带匹配文件列表），否则返回 `skip`。

#### Scenario: GitHub PR 模板按变更文件门控

- **WHEN** 用户执行 `okron gate init github-pr-files --name pr-files` 并向其传入包含 PR 元数据的 `OKRON_EVENT_FILE`、`GITHUB_API_BASE`、`GITHUB_TOKEN` 与 `FILTER_PATHS=src/*.rs`
- **THEN** 变更包含 `src/lib.rs` 时输出 `run` 及匹配文件列表；仅含 `docs/only.md` 时输出 `skip`；缺失 token 时以非零码退出

