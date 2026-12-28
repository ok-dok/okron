# 性能基线（Rust Release `v1.1.0-alpha`）

测于 2026-12-29，macOS 26.3.1（arm64，`target/release/okron`），本机实测。

- **单二进制体积**：`9.09 MiB`（`9,526,576` bytes，零 Python / Node 运行时依赖，内置 ACP 运行时、MCP Hub 与 SQLite Webhook 队列）。
- **测试上游**：临时目录内零依赖 Python stdio MCP 桩（每个暴露 7 个 `get_item_*` 工具，共 14 个工具）。

| 场景 | 实测耗时（min / median / max） | 峰值 RSS（median） | 对比旧版 Python（0.1.0） | 说明 |
|---|---:|---:|---|---|
| `okron --version` 冷启动 | 4.2 / **4.5** / 6.7 ms | 8.16 MiB | — | 单二进制启动开销（5 次） |
| `okron check noop`（skip 门控） | 28.2 / **30.4** / 395.9 ms | 8.91 MiB | < 50 ms | 只起一个 shell 门控子进程，无会话、无 Token（5 次；首次含系统缓存预热） |
| `okron tick`（10 个到期 skip 任务） | 208.3 / **215.2** / 215.5 ms | 11.03 MiB | — | `OKRON_TICK_PARALLEL=4` 并发执行 10 个门控，全部 skip（3 次） |
| `okron mcp serve` 冷握手（2 上游 / 14 工具） | 48.0 / **50.2** / 423.5 ms | 14.86 MiB | 910 / 1160 / 1570 ms | 并发初始化两个 stdio 上游、`initialize` + `tools/list`（3 次；中位约快 **23×**） |
| `okron call` 单次只读工具调用 | 32.8 / **33.5** / 34.5 ms | 14.80 MiB | 680 / 750 / 930 ms | 起进程 + 连接上游 + 1 次 `tools/call` + 审计落盘（3 次；中位约快 **22×**） |
| `okron metrics`（500 行日志 / 10 任务 / 1 门控） | 5.4 / **5.9** / 6.7 ms | 8.97 MiB | — | 单遍流式 `BufReader` 扫描 + `internal/metrics_retired.json` 叠加（5 次） |

> 注：以上 `check_skip` 与 `hub_cold_2up` 的 `max` 值来自冷页缓存首跑；热态稳定在 `~30 ms` 与 `~50 ms`。

## 复现方式

先构建 Release 二进制：

```bash
cargo build --release
ls -lh target/release/okron
```

在隔离的 `OKRON_HOME` 下使用 `/usr/bin/time -l`（Linux 可改用 `/usr/bin/time -v`）测量耗时与峰值 RSS：

```bash
# 1. 冷启动与指标抓取
/usr/bin/time -l target/release/okron --version
/usr/bin/time -l target/release/okron metrics >/dev/null

# 2. 门控 skip 路径与 10 任务并发 tick
/usr/bin/time -l target/release/okron check noop
/usr/bin/time -l target/release/okron tick --now 2026-12-29T01:00:00

# 3. MCP Hub 冷握手（2 个 stdio 上游）与单次只读调用
printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"bench","version":"1"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
  | /usr/bin/time -l target/release/okron mcp serve --profile gate >/dev/null
/usr/bin/time -l target/release/okron call up1 get_item_0 --args '{}' >/dev/null
```

## 这些数字意味着什么

- **空跑接近零成本**：单次门控 skip 中位约 `30 ms`、峰值内存 `< 9 MiB`；即使每分钟有 10 个到期任务同时巡检，并发总耗时也仅 `~215 ms`。
- **单次 `okron call` 已足够轻量**：中位 `33.5 ms`（旧版 Python 为 `~750 ms`），在门控脚本里串行做 2–5 次只读工具探测也只需百毫秒量级，无需为短生命周期门控维护常驻连接池。
- **并发上游连接与流式指标**：Hub 并发初始化上限由 `OKRON_HUB_PARALLEL`（默认 8）控制；`okron metrics` 单遍流式扫描 `log.jsonl` 与轮转备份，不会随历史规模叠加 15× 重复读盘或 OOM。
- **待测项**：远程公网 HTTP MCP 上游的网络 RTT、启用 `gate_sandbox=auto`（`sandbox-exec` / `bwrap`）后的额外启动开销，以及 50+ 上游工具时的上下文 schema 膨胀（阶段 2 将通过任务级 `--mcp` 按需挂载从源头收敛）。
