## MODIFIED Requirements

### Requirement: 判定结果以 stdout 最后一行为准

门控脚本 MUST 通过 stdout **最后一行非空文本**输出一个 JSON 对象作为判定结果，字段至少包含 `decision`，取值为 `run` 或 `skip`。系统 MUST NOT 接受旧版 `wakeAgent` 字段替代 `decision`，也 MUST NOT 将空输出隐式解释为 `skip`；缺少合法 `decision` 或 stdout 为空时一律按 `parse_error` 失败处理。其余输出（日志、进度）可以自由写到前面的行或 stderr。

#### Scenario: 跳过时输出 skip

- **WHEN** 门控脚本判断没有待处理数据
- **THEN** 最后一行输出 `{"v":1,"decision":"skip","reason":"inbox empty"}`
- **AND** 宿主不创建 Agent 会话

#### Scenario: 空输出或旧版 wakeAgent 判定失败

- **WHEN** 门控脚本以 0 退出但 stdout 为空或仅输出 `{"wakeAgent": false}`
- **THEN** 判定记为门控失败（`source=error`、`code=parse_error`），连续失败计数 +1

### Requirement: 退出码只表示门控自身健康

门控进程的退出码 MUST NOT 承载"跑/不跑"的语义，只能表示脚本是否正常完成。`0` 表示正常，非 `0`（含 `10`）一律表示门控故障（`crashed`）；判定一律从 `exit 0` 时的 stdout 最后一行解析。

#### Scenario: 非零退出码按门控故障处理

- **WHEN** 门控脚本以 `10`（空输出或带 JSON）退出
- **THEN** 系统将其视为门控失败（`code=crashed`），不得隐式视为 `skip`

## ADDED Requirements

### Requirement: GitHub PR 变更文件门控模板

`okron gate init github-pr-files [--name <gate>]` MUST 生成遵循 `GATE/1` 协议的门控脚本，读取 `OKRON_EVENT_FILE` 中的事件 JSON 数组，校验仓库名与 PR 编号后分页调用 `{GITHUB_API_BASE}/repos/{owner}/{repo}/pulls/{number}/files?per_page=100&page=N`（默认 `https://api.github.com`，最多 10 页 / 1000 条），从 `GITHUB_TOKEN_ENV`（默认 `GITHUB_TOKEN`）读取令牌并放入请求头（缺失或超过 1000 文件时非零失败）。脚本 MUST 收集 `filename` 与 `previous_filename` 并按逗号分隔的 `FILTER_PATHS` / `EXCLUDE_PATHS` glob 匹配，命中返回 `run`（`context` 携带匹配文件列表），否则返回 `skip`。

#### Scenario: GitHub PR 模板按变更文件门控

- **WHEN** 用户执行 `okron gate init github-pr-files --name pr-files` 并向其传入包含 PR 元数据的 `OKRON_EVENT_FILE`、`GITHUB_API_BASE`、`GITHUB_TOKEN` 与 `FILTER_PATHS=src/*.rs`
- **THEN** 变更包含 `src/lib.rs` 时输出 `run` 及匹配文件列表；仅含 `docs/only.md` 时输出 `skip`；缺失 token 时以非零码退出
