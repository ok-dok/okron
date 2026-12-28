# 门控编写指南

门控是一个**可执行脚本**：Python、Shell、Go 编译出来的二进制都行。它只回答一个问题——现在有活吗？

## 契约

| 项 | 规则 |
|---|---|
| 判定 | stdout **最后一行非空文本**必须是 JSON，含 `decision: run\|skip`（空输出或旧版 `wakeAgent` 一律按 `parse_error` 失败处理） |
| 退出码 | 只表示脚本自身健康：`0` 正常，非 `0`（含 `10`）一律按 `crashed` 故障处理。**不要用退出码表达"跳过"** |
| 超时 | 默认 20 秒（`OKRON_TIMEOUT`），超时按失败策略处理 |
| 输出 | stdout 上限 8 KiB（`OKRON_MAX_OUTPUT`），超出截断；`okron call` 按 UTF-8 字节限制（`--max-output` / `OKRON_CALL_MAX_OUTPUT`），支持 `--output <path>`（0600、拒绝软链）及超限自动落盘（`runs/<job>/artifacts/` 或沙箱内 `state/call-artifacts/<job>/`，`OKRON_CALL_SPILL=0` 关闭），并由 `okron runs prune` 自动回收 |
| 状态 | 只有 `run` 才会推进水位线；`skip` 不推进 |

### 判定对象

```json
{
  "v": 1,
  "decision": "run",
  "reason": "3 new tickets",
  "context": {"ids": ["a", "b", "c"]},
  "not_before": 1796100000,
  "max_consecutive_skips": 10
}
```

- `context`：任意 JSON，会以 `## Gate Context` 追加到任务提示词，worker 不用再查一遍
- `not_before`：epoch 秒。在这之前不再执行脚本，直接跳过（省一次进程）
- `max_consecutive_skips`：本次覆盖跳过预算

### 内置模板

`okron gate init <template> [--name <gate>] [--force]` 可生成可直接运行的门控脚本到 `$OKRON_HOME/gates/<name>.py`：

| 模板 | 所需环境变量 | 行为 |
|---|---|---|
| `basic` | `CHECK_CMD`（可选 `CHECK_REASON`） | 运行命令，stdout 摘要变化时 `run`，否则 `skip` |
| `git-changes` | `REPO_DIR` | 仓库在上次准入后有新提交时 `run` |
| `github-pr-files` | `OKRON_EVENT_FILE`、`GITHUB_TOKEN`（可选 `GITHUB_TOKEN_ENV`、`GITHUB_API_BASE`、`FILTER_PATHS`、`EXCLUDE_PATHS`） | 读取 Webhook PR 批次拉取 changed files（最多 1000 条）并按路径 glob 过滤 |
| `http-json` | `CHECK_URL` | HTTP JSON 响应内容变化时 `run` |
| `rss-atom` | `FEED_URL`（HTTP/HTTPS/本地路径） | RSS/Atom 条目集合变化时 `run` |

`okron check <gate> --env K=V` 可在试跑时注入额外环境变量（可重复传入），便于离线调试模板与门控脚本。

## 门控拿到的环境变量

| 变量 | 含义 |
|---|---|
| `GATE_NAME` | 门控名 |
| `GATE_STATE` | 状态目录，可放自己的小状态文件 |
| `GATE_NOW` | 当前 epoch |
| `GATE_LAST_ADMIT_TS` | 上次准入时间，**已扣除重叠窗口**（默认 300 秒） |
| `GATE_LAST_ADMIT` | 同上，ISO 格式 |
| `GATE_CURSOR` / `OKRON_CURSOR` | 当前门控水位游标（可通过 `okron commit <gate> --cursor ...` 推进） |
| `OKRON_JOB` | 当前触发门控的任务名（单独 `okron run` 时为空） |
| `OKRON_RUN_ID` | 本次运行 ID，供 `okron call` 审计关联 |
| `OKRON_EVENT_FILE` | Webhook 触发时的 `0600` 临时 JSON 文件路径，内容为本次领取的 `[{"id": "...", "payload": {...}}]` 数组 |

## 三种协议

同一份逻辑可以输出给不同宿主，`okron run <gate> -p <protocol>`：

| 协议 | 准入 | 跳过 |
|---|---|---|
| `hermes` | `{"wakeAgent": true}` | `{"wakeAgent": false}` |
| `exit` | 退出码 0 | 退出码 10，stdout 为空 |
| `json` | 原样输出判定对象 | 同左 |

写门控时只管 `decision`，协议转换交给 `okron run`。

## Python 模板

```python
#!/usr/bin/env python3
import json, os
from pathlib import Path

since = float(os.environ.get("GATE_LAST_ADMIT_TS") or 0)
inbox = Path(os.environ["INBOX_DIR"])

def emit(**kw):
    print(json.dumps({"v": 1, **kw}))

if not inbox.is_dir():
    emit(decision="skip", reason=f"no inbox at {inbox}")
    raise SystemExit(0)

fresh = sorted(p.name for p in inbox.iterdir()
               if p.is_file() and p.stat().st_mtime > since)

if not fresh:
    emit(decision="skip", reason="nothing new")
else:
    emit(decision="run", reason=f"{len(fresh)} new", context={"files": fresh[:20]})
```

## Shell 模板

```sh
#!/bin/sh
n=$(ls -1 "${INBOX_DIR}" 2>/dev/null | wc -l | tr -d ' ')
if [ "$n" -eq 0 ]; then
  echo '{"decision":"skip","reason":"inbox empty"}'
else
  echo "{\"decision\":\"run\",\"reason\":\"$n files\",\"context\":{\"count\":$n}}"
fi
```

Shell 模板不需要 `set -e`：脚本出错时退出码非 0，okron 会按失败策略处理。

## 门控能不能写

默认不能。`okron call` 按**工具**判断，不按 server：

1. 工具自带 `annotations.readOnlyHint: true` → 只读，直接放行。
2. 没有标注 → 看名字：`write_*`、`create_*`、`update_*`、`delete_*`、`send_*`、`run_*` … 一律当写工具。
3. 当写工具处理时，必须同时有任务级 `allow_write` 与调用级 `--allow-write`：

```bash
okron job add triage --schedule "*/10 * * * *" --gate triage-gate \
  --agent claude --prompt "处理工单" --allow-write      # 任务级授权

# 门控脚本里
okron call tickets close_ticket --args '{"id":"T-1"}' --allow-write   # 调用级授权
```

缺任何一个都会被拒绝（退出码 2，错误码 `task_not_allowed` / `write_not_allowed`）。写调用会落到 run record 的 `writes`，也能在 `log.jsonl` 里按 `run_id` 关联。

标注优先：上游给了 `readOnlyHint` 就听它的，名字启发式只在没有标注时兜底。误判成写只会让你多打一个 flag，反过来则会静默放行写操作。

## 调试

```bash
# 干跑：不写状态、不写日志、不推进水位线
okron check inbox-triage

# 真跑一次，看它给宿主的输出
okron run inbox-triage -p json

# 看历史准入/跳过比例
okron status

# 手工把水位线推到现在（例如刚清空过 inbox）
okron commit inbox-triage --admit
```

## 常见错误

| 症状 | 原因 |
|---|---|
| 永远走 `run` | 最后一行的 JSON 少 `decision`，或判定写在了 stderr |
| 永远 `skip` | 输出的 JSON 前面有别的行以 `{` 开头但整体不是对象（只取最后一行，不会误读，但看起来像） |
| 门控坏了却还在跑 | `OKRON_ON_ERROR=open`（默认）；安全场景设 `closed` |
| 门控坏了却永远不跑 | 看 `okron status` 的 skip 率和 `consecutive_skips`；预算默认 6 次会强制准入一次 |
| 连续报错后突然不跑了 | 断路器打开了：连续 `OKRON_MAX_ERRORS` 次失败会暂停门控并退避（默认 300s 起，指数增长）。`okron status` 会打印 `⚠ circuit open` 和重试时间；修好脚本后用 `okron commit <gate> --admit` 立即恢复——它会同时清掉 `not_before` 和连续失败计数。告警每次故障事件只发一条，重试再失败不会刷屏 |
| 重复处理同一条数据 | 水位线按准入时间推进，重叠窗口 300 秒；幂等处理或调小 `OKRON_OVERLAP` |
| `source=error` 且原因是 `invalid verdict` | `not_before` 写成 ISO 字符串、`max_consecutive_skips` 写成字符串/负数。类型错误按门控失败处理（会计入断路器），改成 epoch 数字/非负整数即可 |
| 任务列表里某个任务突然不跑 | 看日志里的 `job_invalid`：定义文件被手改坏（坏 cron、缺字段、类型错）时只跳过该任务并告警一次，修好后自动恢复 |