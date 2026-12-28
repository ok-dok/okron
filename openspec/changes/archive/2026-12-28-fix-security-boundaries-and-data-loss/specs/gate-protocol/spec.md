## MODIFIED Requirements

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
