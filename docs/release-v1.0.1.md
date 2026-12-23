# Release v1.0.1

`okron v1.0.1` 是 v1.0.0 之后的稳定性与能力增强版本，保持 **macOS 与 Linux（systemd）** 单二进制、零外部运行时依赖，以及 `~/.okron` 状态、JSON 定义、`webhook.sqlite3` 与环境变量兼容。

## 安装

- 源码安装：需要 Rust ≥ 1.88，执行 `make install`（同时安装 `okcron` 别名与 Shell 补全）。
- GitHub Releases：下载 `macOS arm64 / x86_64` 或 `Linux x86_64` 压缩包，解压后将 `okron` 放入 `PATH`，运行 `okron completions --install`。

## 主要更新

### 安全边界（P0）
- **本地凭据 Broker**：`okron broker serve` / `broker status` 与 `broker_socket` 配置；HTTP MCP 请求经 `0600` Unix socket 转发，由 Broker 注入 secrets/OAuth 并刷新令牌，客户端不接触原始凭据；支持白名单协议头、已配置 HTTP(S) 上游限制、单实例、32 并发、同 UID 校验与元数据审计；不可达 fail-closed。
- **门控执行沙箱**：`gate_sandbox=off|auto|sandbox-exec|bwrap` 与 `okron sandbox status`；门控脚本无法读取 `secrets/` 或改写任务/门控/MCP/配置，只允许写 `state/`、`locks/`、`run/`、`log.jsonl` 与临时目录；后端不可用时 fail-closed。

### 调度与可靠性
- Cron 任务级 `--timezone <IANA>`，完整处理 DST 春季前跳与秋季回拨；同分钟重复 tick 去重且兼容历史 `last_slot`。
- Cron 宏（`@hourly` 等）、`runs max_age_days` / `runs prune --max-age-days`、`notify_command` 重试与 `notify_failed` 告警、`rss-atom` 门控模板、`okron check --env`。

### Webhook 与 MCP
- Webhook 状态过滤（`events --status`）、死信批量重放（`retry --all-dead --limit`）、重试抖动（`webhook_retry_jitter_s`）、任务级令牌桶限流（`--webhook-rate-per-min`，`429 rate_limited`）、PR/MR changed-files API 回退（GitHub/GitLab，fail-closed）。
- MCP HTTP POST SSE 流中的 `sampling/createMessage` 采样应答（直连与 Broker 侧均支持）；HTTP MCP OAuth 元数据自动发现（`WWW-Authenticate` / path-aware protected resource metadata / 授权服务器元数据，1 小时缓存）。

### ACP 与 Provider 矩阵
- `okron agent test --exec --stream` 实时 stderr 进度行；支持 `image` / `audio` / `resource_link` / `resource` 占位符与安全 `attachments` 元数据（不保存/输出 base64 或 blob 原始数据）。
- 实机矩阵：OpenCode ACP、Hermes ACP、Claude Code、Codex CLI 均已端到端验证；`qodercli` 因本机未安装记录为环境阻塞。

### 可观测性与审计
- 新增 `okron audit summary`（按时间范围聚合 total/by_kind/告警码/门控/任务/调用/Hub 动作）与 `okron audit export` 过滤导出。
- `okron doctor` 增加 Broker、门控沙箱、带时区任务数及原有 OAuth/runs/服务/Provider 体检；`okron metrics` 增加沙箱/Broker gauges 与限流、changed-files、OAuth 发现、Broker HTTP、Sampling 计数。
- 采样应答与 OAuth 发现失败写结构化审计；`log.jsonl` 轮转与只读指标加载保持兼容。

## 升级说明

- 直接替换二进制即可，无需迁移状态目录；新增配置项均为可选，未启用时保持原行为。
- 建议生产环境启用 `broker_socket`（HTTP MCP 凭据外置）与 `gate_sandbox=auto`（门控进程文件边界），公网 Webhook 入口按 `docs/install.md` 置于 TLS 反向代理后。
- 安全模型仍是同 UID 策略边界；Broker 与门控沙箱降低暴露面但不替代独立 UID/容器隔离，详见 `SECURITY.md`。
