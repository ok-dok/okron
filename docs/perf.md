# 性能基线

测于 2026-12-01，macOS 26.6 / Python 3.13.12 / mcp 1.30.0，本机。上游是 `tests/fixtures/fake_mcp.py`（FastMCP，每个 7 个工具）。

| 场景 | 实测 | 说明 |
|---|---|---|
| hub 冷启动（2 个上游，14 个工具） | 0.91 / 1.16 / 1.57 s | 含 Python 解释器启动、两次 stdio 握手、`tools/list` |
| `okcron call`（起进程 + 连接 + 1 次工具调用） | 0.68 / 0.75 / 0.93 s | 单次调用的全部开销 |
| 门控跳过路径 | < 50 ms | 只起一个门控子进程，无会话、无 token |

## 怎么测的

```python
# hub 冷启动
t0 = perf_counter()
async with stdio_client(okcron_serve) as (r, w):
    async with ClientSession(r, w) as s:
        await s.initialize(); await s.list_tools()
        print(perf_counter() - t0)

# 单次调用
subprocess.run([sys.executable, "-m", "okcron.cli", "call", "a", "search",
                "--args", '{"q":"x"}'])
```

三次取范围，不带预热。

## 这些数字意味着什么

- **空跑仍然接近免费**：跳过的成本是一个本地进程，与 `call` 的 0.7 秒不在一个量级，更与一次 Agent 冷启动（几万 token）不在一个量级。
- **门控里调 1–3 次 `okcron call` 是合理的**（约 1–3 秒）；如果某个门控需要 5 次以上，说明该合并成一次批量取数，或给上游加一个聚合工具——目前不做连接复用。
- **上游是并发连接的**（上限 `OKCRON_HUB_PARALLEL`，默认 8），一个坏上游只花一次「连接超时 + 关闭超时」，不再线性叠加。实测两个卡死上游的握手从 7.0s 降到 3.5s。代价是启动时最多同时起 8 个子进程。
- **hub 冷启动主要花在子进程上**，不是协议本身；换来的是一旦 Agent 退出，没有任何进程残留。

## 未测

- 远程 HTTP 上游的握手与网络往返（本期只支持本地与容器内）。
- 50+ 工具时的 `tools/list` 体积对 Agent 上下文的影响（见 design 的 Open Questions）。