# agent-harness Specification

## Purpose
把"谁来执行这次任务"抽象成可插拔的 Agent 运行时注册表，使同一个任务既能交给 Claude Code，也能交给 Codex、Hermes 或任意本地命令，而不必改调度逻辑。

## Requirements

### Requirement: 通过名字注册可执行的 harness

系统 MUST 支持以 kebab-case 名字注册、查询、移除 Agent harness。名字必须匹配 `^[a-z0-9][a-z0-9_-]{0,63}$`，重复注册 MUST 覆盖同名定义而不是产生副本。

#### Scenario: 注册并列出

- **WHEN** 用户注册名为 `claude` 的 harness
- **THEN** `agent list` 能看到该条目及其命令摘要
- **AND** 任务可以通过 `--agent claude` 引用它

#### Scenario: 非法名字被拒绝

- **WHEN** 用户尝试注册名字 `Claude Code!`
- **THEN** 系统拒绝并给出名字规则

### Requirement: 命令模板支持占位符展开

harness 的命令与参数 MUST 支持占位符 `{{prompt}}`、`{{job}}`、`{{run_id}}`、`{{mcp_config}}`、`{{gate_context}}`，展开结果作为最终 argv；未提供的占位符 MUST 展开为空字符串而不是保留原文。

#### Scenario: 参数中注入提示词

- **WHEN** harness 参数为 `["exec","--full-auto","{{prompt}}"]`
- **THEN** 实际执行的 argv 中，第三项是展开后的完整提示词
- **AND** 提示词中的引号与换行不会被 shell 解释

### Requirement: 提示词可按 argv 或 stdin 投递

harness MUST 声明提示词投递方式：`argv`（默认，作为模板参数）或 `stdin`（写入子进程标准输入）。两种方式下提示词都不得经过 shell 解析。

#### Scenario: 长提示词走 stdin

- **WHEN** harness 声明 `prompt_mode=stdin` 且提示词包含换行
- **THEN** 子进程从 stdin 读到完整提示词
- **AND** 命令行参数中不出现提示词内容

### Requirement: 执行必须受超时与进程树回收约束

每次执行 MUST 受超时约束（任务级优先，其次 harness 级，默认 1800 秒）；超时后 MUST 终止整个进程组，并把记录状态标记为 `timeout`。

#### Scenario: 子进程派生孙进程

- **WHEN** worker 超时且已派生子进程
- **THEN** 进程组被整体终止，不留下孤儿进程
- **AND** run record 的 `status` 为 `timeout`

### Requirement: 缺失或损坏的 harness 必须显式失败

任务引用的 harness 不存在时，执行 MUST 立即失败并把原因写入 run record，不得静默跳过或回退到其他 harness。

#### Scenario: 引用未注册的 harness

- **WHEN** 任务声明 `agent=ghost` 而 `ghost` 未注册
- **THEN** 该次运行 `status=error`，错误说明 harness 不存在
- **AND** 不产生任何子进程
