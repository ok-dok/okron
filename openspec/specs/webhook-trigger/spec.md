# webhook-trigger Specification

## Purpose
为 okron 提供仅监听本机回环的签名事件接入、SQLite 持久去重队列与任务级串行调度（排队、合并、ACP 取消替换），使外部事件可在复用门控与任务锁的前提下安全唤起 Agent。
## Requirements
### Requirement: 验签并持久接收事件

系统 MUST 仅对已启用的 Webhook 任务接收签名和时间窗有效、大小受限的 JSON 对象。系统 MUST 在确认前持久入队，并按任务和事件 ID 去重。

#### Scenario: 同一事件重试

- **WHEN** 发送方两次提交同一任务和事件 ID 的有效请求
- **THEN** 首次返回 202，重复返回 200，队列内只有一条记录

#### Scenario: 无效请求

- **WHEN** 签名错误、时间超窗或请求过大
- **THEN** 拒绝请求且不入队

### Requirement: 可控的事件调度

Webhook MUST 复用门控、单任务锁和运行记录，支持 FIFO、合并待处理事件和取消当前 ACP 轮次后替换。定时 tick MUST 跳过 Webhook 任务。SQLite 队列 MUST 启用 WAL 模式。正常停机中断在途轮次（`interrupted`）时 MUST 通过 `release()` 将事件退回 `queued` 并保留 `payload`（同时回退 `attempts`）；崩溃恢复 `recover()` MUST 将残留 `running` 标记为 `interrupted` 且保留 `payload` 供人工重放。`Dispatcher` MUST 仅对 ACP Agent 分配常驻 `AcpRunner`；`replace` 策略在积压超过单批上限时 MUST 标记旧积压为 `replaced` 并以当批最大 `seq` 作为水位线。HTTP 接收器 MUST 剥离 query string 后匹配路由并支持最多 128 个请求头。

#### Scenario: 停机中断保留在途事件

- **WHEN** `webhook serve` 收到 `SIGTERM` 打断正在执行的 ACP 事件
- **THEN** 该事件退回 `queued` 且 `payload` 完整保留，重启后自动完成执行

#### Scenario: 运行中收到新事件

- **WHEN** replace 任务正在执行，下一条事件到达
- **THEN** 取消旧轮次并等待结束后再发起新轮次，可用时复用同一会话

#### Scenario: 门控拒绝

- **WHEN** 门控对已领取批次返回 skip
- **THEN** 记录事件 ID 和跳过状态，未创建 Agent 会话

### Requirement: 按任务隔离的多源 Webhook 验签

Webhook 任务 MUST 支持显式声明 `webhook_source`（`okron`、`github`、`gitlab`、`codeup`，缺省为 `okron`），服务端 MUST 仅按该任务声明的协议验签，不得跨协议回退。密钥 MUST 优先读取权限为 `0600` 的任务专属密钥 `secrets/webhook-<job>.key`，未配置时回退全局 `secrets/webhook.key`。

#### Scenario: GitHub 签名投递与去重

- **WHEN** 任务配置 `webhook_source=github` 且请求携带有效 `X-GitHub-Delivery` 与 `X-Hub-Signature-256`
- **THEN** 首次入队返回 202，并在携带 `X-GitHub-Event` 时将事件类型随事件元数据传递给门控与执行器
- **AND** 同一 `X-GitHub-Delivery` 重试返回 200 且不重复入队

#### Scenario: 协议不匹配或跨任务密钥隔离

- **WHEN** 向 `webhook_source=okron` 的任务发送 GitHub/Codeup 头，或使用任务 A 的专属密钥向任务 B 投递
- **THEN** 请求被拒绝（400 或 401）且不入队

### Requirement: 终态事件裁剪与运维体检

系统 MUST 支持按任务裁剪已处于终态的 Webhook 事件记录，保留活跃（`queued`、`running`）、`dead` 死信以及仍保留 `payload` 的 `interrupted` 事件不受影响，并在运行过程中限制单任务普通终态历史无界增长。`okron doctor` MUST 报告 Webhook 密钥、服务运行态与队列积压概况。

#### Scenario: 裁剪终态记录并保留待处理事件与死信

- **WHEN** 队列中同时存在多条已完成记录、`queued` 记录与 `dead` 死信记录，管理员执行 `okron webhook prune --keep 0`
- **THEN** 仅删除普通终态记录
- **AND** `queued` 与 `dead` 记录完整保留

### Requirement: 入队前事件过滤

Webhook 任务 MUST 支持按事件名、动作、分支、路径、标签与评论内容过滤事件；未命中过滤规则的事件 MUST 返回 `202 {"status":"filtered"}` 且 MUST NOT 入队或唤醒 Agent。

#### Scenario: 分支不匹配被过滤

- **WHEN** 任务配置仅接受 `main` 分支，收到 `refs/heads/dev` 的 push 事件
- **THEN** 服务端返回 `202 {"status":"filtered"}`，队列与任务执行记录均不新增

### Requirement: 失败死信与人工重放

Webhook 事件耗尽重试进入终态 `dead`（或任务定义瞬时缺失/损坏记为 `invalid` 死信）时 MUST 保留原始 payload、累计 `attempts` 与 `last_error`，并 MUST 触发 `webhook_failed` 告警；`okron webhook retry <id> [--job <name>]` MUST 支持重放带 `payload` 的 `dead` 与 `interrupted` 事件。

#### Scenario: 失败事件重放与告警

- **WHEN** 某事件执行失败耗尽重试进入 `dead` 状态
- **THEN** 系统发射 `webhook_failed` 告警并递增 `okron_webhook_failures_total`
- **AND** 用户执行 `okron webhook retry` 后该事件重新变为 `queued`，payload 保持可用

### Requirement: 回环健康与指标端点

Webhook HTTP 服务 MUST 在 127.0.0.1 提供 `GET /healthz` JSON 与 `GET /metrics` Prometheus 文本端点，反映队列计数与服务状态。

#### Scenario: 健康检查

- **WHEN** 客户端请求 `GET /healthz`
- **THEN** 返回 200 JSON，包含 `ok`、`queued`、`running`、`terminal` 字段

### Requirement: 独立去重表

Webhook 队列 MUST 使用独立 `webhook_dedupe` 表保存 `(job, id)` 去重记录；终态事件裁剪 MUST NOT 删除去重记录，旧 `(job, id)` 在裁剪后重投 MUST 返回 duplicate 而非重新入队。

#### Scenario: 裁剪后重放仍被拒绝

- **WHEN** 某事件已执行并因 `webhook prune --keep 0` 被删除，随后同一 `(job, id)` 再次入队
- **THEN** 入队返回 false（duplicate），队列不新增事件

### Requirement: 失败事件自动退避重试

Webhook 任务 MUST 支持 `webhook_max_retries`（0..10，默认 2）与 `webhook_retry_backoff_s`（0..3600，默认 30）；事件执行 `error`/`timeout` 且尝试次数未超过上限时 MUST 按指数退避设置 `next_retry_at` 并重新入队，耗尽后 MUST 进入 `dead` 且保留 payload/attempts/last_error。

#### Scenario: 自动重试后成功

- **WHEN** 任务配置 `webhook_max_retries=2`、`webhook_retry_backoff_s=0`，首次执行失败第二次成功
- **THEN** 事件最终 status 为 `ok` 且 attempts=2，无需人工 retry

### Requirement: 路径过滤字段提取

`--filter-path` MUST 从 payload 常见的 `commits[].added/modified/removed`、`files`、`changes` 及 `path/filename/new_path/old_path` 字段递归提取路径并做 glob 匹配。

#### Scenario: 嵌套变更路径命中

- **WHEN** payload 在 `commits[].modified` 中包含 `src/lib.rs` 且过滤规则为 `src/*.rs`
- **THEN** 事件匹配过滤规则

### Requirement: Webhook 排除过滤

Webhook 过滤 MUST 支持 `exclude_events`、`exclude_actions`、`exclude_branches`、`exclude_paths`、`exclude_labels`、`exclude_comment_contains` 六类排除规则，并 MUST 提供对应 CLI `--exclude-*` 参数；任一排除规则命中 MUST 在入队前过滤事件。

#### Scenario: 排除标签与评论关键字

- **WHEN** 过滤规则包含 `exclude_labels=["needs-review"]` 或 `exclude_comment_contains=["please review"]` 且事件命中排除条件
- **THEN** 事件被过滤返回 `202 filtered`，不入队也不唤醒 Agent

### Requirement: 死信批量重放与状态过滤

`okron webhook events` MUST 支持 `--status <status>` 精确过滤；`okron webhook retry` MUST 支持 `--all-dead [--job <name>] [--limit N]` 按 seq 顺序批量将 dead 事件重新入队（1..10000，默认 100），且 MUST 拒绝同时传入 event_id 与 `--all-dead`。

#### Scenario: 批量重放死信

- **WHEN** 队列存在 3 条 dead 事件，用户执行 `okron webhook retry --all-dead --limit 1`
- **THEN** 仅 seq 最早的 1 条重新变为 queued，其余 2 条保持 dead

### Requirement: 重试随机抖动

任务 MUST 支持 `webhook_retry_jitter_s`（0..3600，默认 0）；失败重试延迟 MUST 为 `backoff_s * 2^(attempts-1) + random(0..jitter_s)`，事件记录 MUST 暴露 `next_retry_at`。

#### Scenario: 抖动范围

- **WHEN** 事件失败且策略为 `backoff_s=0, jitter_s=30`
- **THEN** 事件被重新排队，`next_retry_at` 落在当前时间到当前时间 +30s 之间

### Requirement: PR/MR 变更文件 API 回退与路径过滤

当 Webhook 任务 `webhook_source` 为 `github` 或 `gitlab`、任务配置 `webhook_fetch_files=true`、过滤规则包含非空 `paths` 或 `exclude_paths`，且事件 payload 未提取到任何路径时，系统 MUST 在路径过滤前通过平台 API 拉取 changed files，并将返回路径（含重命名旧路径）与 payload 路径合并后执行 glob 过滤。GitHub MUST 调用 `GET {base}/repos/{owner}/{repo}/pulls/{number}/files?per_page=100&page=N` 并最多分页 10 页（1000 条），达到上限仍有更多文件时 MUST 报错；GitLab MUST 调用 `GET {base}/projects/{project}/merge_requests/{iid}/changes`。API base 优先级为任务 `webhook_api_base` > 环境变量 `OKRON_WEBHOOK_API_BASE` > 平台默认值；token MUST 仅从 `webhook_api_token_env` 指定（缺省 `OKRON_WEBHOOK_API_TOKEN`）的环境变量读取并放入请求头，且 MUST NOT 写入日志或审计。API 失败、token 缺失、响应畸形或过大时，系统 MUST 返回 `503 file_fetch_failed`、不得入队，并记录 `files_fetch_failed` 审计与 `webhook_file_fetch_failed` 告警；成功时记录 `files_fetched` 元数据审计。

#### Scenario: GitHub PR 缺少文件列表时按 API 过滤

- **WHEN** GitHub `pull_request` payload 不含文件且任务过滤 `paths=["src/*.rs"]` 并启用 `webhook_fetch_files`
- **THEN** 服务端携带 `Authorization: Bearer <token>` 请求 GitHub files API
- **AND** API 返回包含 `src/lib.rs` 时事件返回 `202 queued`；只返回 `docs/only.md` 时返回 `202 filtered` 且不入队

#### Scenario: GitLab MR 经 changes API 过滤

- **WHEN** GitLab merge request payload 不含文件且过滤 `paths=["api/*.rs"]` 并启用 `webhook_fetch_files`
- **THEN** 服务端携带 `PRIVATE-TOKEN` 请求项目 changes API
- **AND** 返回的 `new_path` / `old_path` 命中时事件入队

#### Scenario: API 失败时 fail-closed

- **WHEN** changed-files API 返回非 2xx、token 缺失或响应畸形
- **THEN** 请求返回 `503 file_fetch_failed`
- **AND** 事件不得入队，并记录失败审计与告警

### Requirement: Webhook 任务级速率限制

Webhook 服务 MUST 为配置了正整数 `webhook_rate_per_min` 的任务维护独立的内存令牌桶：容量等于 `webhook_rate_per_min`，补充速率为每分钟 `webhook_rate_per_min` 个令牌。仅当请求通过任务路径校验、签名/token 验签且任务处于启用状态后，服务 MUST 尝试扣减 1 个令牌；验签失败、任务未启用或路径/方法非法的请求 MUST NOT 消耗配额。令牌不足时服务 MUST 返回 `429`、`Content-Type: application/json`、`Retry-After: 1` 与 `{"status":"rate_limited"}`，MUST NOT 入队或调用 changed-files API，并 MUST 写入 `kind=webhook, action=rate_limited, job` 审计日志。`webhook_rate_per_min` 缺省或为 0 时 MUST 不限流。

#### Scenario: 超出限额返回 429 且不入队

- **WHEN** 任务配置 `webhook_rate_per_min=2`，在配额未补充的窗口内发送 3 个验签通过的合法请求
- **THEN** 前两个请求返回 `202 queued` 入队
- **AND** 第三个请求返回 `429 rate_limited` 且不产生事件记录
- **AND** 审计日志记录 `rate_limited`

#### Scenario: 未通过验签不消耗配额

- **WHEN** 向配置限额的任务发送多个错误签名请求后再发送合法请求
- **THEN** 错误签名请求返回 `401`
- **AND** 随后的合法请求仍可使用完整配额

#### Scenario: 超时补充令牌

- **WHEN** 令牌耗尽后经过足够时间使令牌桶按速率补充至少 1 个令牌
- **THEN** 下一次合法请求可再次通过限流

