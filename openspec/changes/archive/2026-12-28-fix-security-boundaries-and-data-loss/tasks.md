# Tasks: fix-security-boundaries-and-data-loss (v1.0.2)

## 1. OpenSpec 规范与设计
- [x] 1.1 创建并严格校验 `openspec/changes/fix-security-boundaries-and-data-loss`

## 2. 沙箱、`$OKRON_HOME/internal/` 与锁/日志安全
- [x] 2.1 在 `src/core.rs` 归一化 `home()`、强制 `0700` 目录权限、建立 `internal/.sentinel`、迁移内部锁/缺陷/写标记到 `internal/`、改用直接 `log.jsonl` `flock` + `O_NOFOLLOW`、`is_locked` 改只读 `LOCK_SH` + `acquire_lock` 短重试，并增强 `parse_iso_local`
- [x] 2.2 更新 `src/gate.rs`、`src/metrics.rs`、`src/cli.rs`、`src/webhook.rs` 使用 `internal/gates/`、`internal/webhook/`、`internal/defects/`（带旧 `state/` 兼容回退）
- [x] 2.3 加固 `src/sandbox.rs`（软链拒绝、`/tmp` 下 `$OKRON_HOME` 重锁、移除 `locks/` 与 `run/` 目录可写、单文件 `broker.sock`、`mach-lookup` 收敛、`bwrap` PID/IPC/session 与轮转日志、修复 `sandbox status` 顶层 `ok`）与 `src/hub.rs` 采样沙箱失败审计

## 3. Broker 与 `okron call` 写保护闭环
- [x] 3.1 在 `src/broker.rs` 实现 `broker.token`、`write_grant` 验证、`peer_uid` 客户端校验、`ActiveConnGuard`、`5s` 读超时、禁用服务拒绝与非授权调用方方法/只读工具限制
- [x] 3.2 在 `src/jobs.rs`、`src/call.rs`、`src/hub.rs` 接入 `OKRON_IN_GATE`、临时 `OKRON_WRITE_GRANT`、`internal/.sentinel` 沙箱检测与 `BrokerRole`

## 4. ACP 权限策略与常驻指纹
- [x] 4.1 加固 `src/permissions.rs`（`has_unsafe_shell_syntax`、`command+args`、禁 `title` 回退、无 `kind` 收紧）
- [x] 4.2 修复 `src/acp.rs`（`choose_allow_option_for_policy` 禁非 `bypass` 的 `allow_always`、静态常驻指纹与 MCP 摘要、失败清理检查点与取消后 `Turn` 注销）

## 5. MCP 只读判定、Hub 与 OAuth 安全
- [x] 5.1 修复 `src/mcp.rs` 的 `tool_is_read_only`（`destructiveHint` 优先、保留 `__`、`camelCase` 切词、扩充写词、默认保守归写）
- [x] 5.2 修复 `src/hub.rs`（告警走 `emit_alert`、重连后重检 `cat.blocked`、`resources/read` 按 `resourceTemplates` 前缀匹配）
- [x] 5.3 修复 `src/oauth.rs`（非回环 HTTPS、SSRF 防护、RFC 9728/8414 校验、刷新锁定缓存 `token_url`、`getrandom`/`redirect_uri`/`open_browser` 校验、回调阻塞模式与非回调路径容错）

## 6. Webhook 丢数据、调度、门控、服务、CLI 与 CI
- [x] 6.1 修复 `src/webhook_queue.rs`、`src/webhook.rs`、`src/webhook_http.rs`（WAL、优雅停机 `release`、保留 `payload`、`prune` 保护 `dead`、`webhook_failed` 告警、仅 ACP 分配 runner、`replace` 积压水位、query 剥离与 128 header）
- [x] 6.2 修复 `src/core.rs`、`src/jobs.rs`、`src/gate.rs`、`src/service.rs`、`src/cli.rs`（`every Nm` 抖动容差、`stem == name`、手工 `job run` 不污染 `last_slot`、断路器 `budget` 清零与 `opened`、`GATE_DRY_RUN=1` 干跑、`service.rs` 转义/`StartCalendarInterval`/生命周期、`--filter-*` 逗号分隔、帮助文案修正）
- [x] 6.3 更新 `.github/workflows/ci.yml`、`.github/workflows/release.yml`、`codeup-flow.yml` 测试与 OpenSpec 校验门禁

## 7. 测试、文档、归档与交付
- [x] 7.1 更新既有测试并新增 `tests/stage0_security_and_data_loss.rs` 覆盖全部 P0 修复
- [x] 7.2 升级版本至 `1.0.2`，更新 `CHANGELOG.md`、`SECURITY.md`、`README.md`、`docs/acp.md`、`docs/install.md`、`docs/roadmap.md`
- [x] 7.3 运行 `make check` 与 `OKRON_REAL_CLI_TESTS=1 cargo test --test real_cli_providers`，确认无残留进程
- [x] 7.4 归档 OpenSpec 变更、`make install` 更新全局 `okron`、提交并推送到 `origin` 与 `github`
