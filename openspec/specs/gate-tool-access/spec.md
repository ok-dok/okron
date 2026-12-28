# gate-tool-access Specification

## Purpose
让门控脚本在不接触长期凭据的前提下复用 Agent 已有的 MCP 能力取数，使"门控判定"和"Agent 执行"共享同一套数据源与鉴权。
## Requirements
### Requirement: call 以一次性命令返回结构化结果

系统 MUST 提供 `okron call <server> <tool> [--args JSON]`，在 stdout 输出一个 JSON 对象，包含 `ok`、`result` 或 `error`；退出码 `0` 表示调用成功，非 `0` 表示失败。

#### Scenario: 成功取数

- **WHEN** 门控执行 `okron call inbox list_new --args '{"limit":10}'`
- **THEN** stdout 为 `{"ok":true,"result":...}`
- **AND** 退出码为 `0`

#### Scenario: 上游返回错误

- **WHEN** 上游工具返回业务错误
- **THEN** stdout 为 `{"ok":false,"error":{...}}` 且退出码非 `0`
- **AND** stderr 保留人类可读的诊断信息

### Requirement: 默认只读，写操作必须显式开启

`call` MUST 只允许调用 `read_only` 工具；调用写工具必须同时满足：任务级声明 `allow_write=true` 与本次调用显式传入 `--allow-write`。任一条件不满足 MUST 拒绝。任务执行门控时系统 MUST 注入 `OKRON_IN_GATE=1`，且仅对 `allow_write=true` 任务在 `$OKRON_HOME/internal/grants/` 签发一次性 `OKRON_WRITE_GRANT`（执行结束即删）；在沙箱内（`$OKRON_HOME/internal/.sentinel` 不可见）或存在 `OKRON_IN_GATE` 时，通过 `env -u OKRON_JOB` 移除任务名 MUST NOT 绕过写限制，MUST 凭有效的 `OKRON_WRITE_GRANT` 方可放行（沙箱内启用 Broker 时由 Broker 侧权威校验）。

#### Scenario: 未声明的写调用被拒绝

- **WHEN** 门控尝试调用写工具且任务未声明 `allow_write`（即使执行 `env -u OKRON_JOB`）
- **THEN** 调用被拒绝，退出码非 `0`
- **AND** 审计日志记录一次拒绝

#### Scenario: 显式开启后放行

- **WHEN** 任务声明 `allow_write=true` 且调用带 `--allow-write`（含沙箱内通过 `OKRON_WRITE_GRANT` 经 Broker 调用）
- **THEN** 写工具被实际执行
- **AND** run record 标记该次运行包含写操作

### Requirement: 凭据不进入门控进程的环境与参数

`okron call` MUST 在自己的进程内从权限为 `0600` 的凭据存储或本机 Broker 读取所需凭据与转发请求，门控脚本本身 MUST NOT 需要通过环境变量、命令行参数或配置文件持有凭据。任何成功或失败输出 MUST NOT 回显凭据。Broker 在接纳无写授权请求（无有效 `broker.token` 且无有效 `write_grant`）时 MUST 仅放行只读发现/读取方法，并按服务器 `read_only` 与工具级只读判定拦截写工具调用。

#### Scenario: 门控环境里没有凭据

- **WHEN** 门控脚本执行 `okron call` 并在自己的环境里不含任何 token 变量
- **THEN** 调用仍然成功，因为凭据由 `okron call` 或 Broker 自行读取
- **AND** 门控进程的 argv 与 env 中不出现凭据

#### Scenario: 直连 broker.sock 尝试写操作被拒绝

- **WHEN** 沙箱内门控绕过 `okron call` 直连 `broker.sock` 发送写工具 `tools/call` 且未携带有效写授权令牌
- **THEN** Broker 拒绝该请求且不转发至上游

#### Scenario: 失败路径不回显凭据

- **WHEN** 上游返回 401
- **THEN** 输出只包含错误码与诊断信息
- **AND** stdout、stderr、审计日志中都不出现凭据片段

### Requirement: 隔离边界必须如实说明

同一用户下运行的进程可以读取同一份 `0600` 文件，因此本能力提供的是**策略与审计边界**，不是强隔离。系统 MUST NOT 声称门控被沙箱隔离；强隔离（独立 UID、常驻 broker、capability token）必须作为后续独立能力提出。

#### Scenario: 文档与错误信息不夸大保证

- **WHEN** 用户查看 `okron call --help` 或相关文档
- **THEN** 明确写出门控是半可信代码、隔离依赖同一用户边界
- **AND** 不出现"沙箱""不可读取"之类表述

### Requirement: 每次调用都要可审计

系统 MUST 为每次 `call` 记录一行审计：时间、server、工具、耗时、成功与否、token 标识（不含明文）、调用方任务名（若存在）。

#### Scenario: 审计可追溯

- **WHEN** 某次任务运行调用了 3 次工具
- **THEN** 审计日志中存在 3 条对应记录
- **AND** 可通过 run_id 关联到该次运行

### Requirement: 调用受超时与输出上限约束

单次 `call` MUST 受超时（默认 20 秒）与输出上限（默认 8 KiB）约束；超时 MUST 终止调用并返回可识别的错误码，输出超限 MUST 截断并标注。

#### Scenario: 上游卡住

- **WHEN** 上游工具 20 秒未返回
- **THEN** 调用以超时错误结束，退出码非 `0`
- **AND** 门控进程不被挂死

