# Design

## Context

v0.2 原型是 5 个模块、约 1300 行的单目录脚本，行为已在真机上验收：门控判定、跨宿主协议、harness 展开、MCP 导出、`tick` 调度与去重都跑通过。它的问题不是"能不能跑"，而是三件事：

1. 没有测试网，任何改动都靠手测；
2. MCP 只到"导出配置"，凭据仍归各宿主；
3. 入口是仓库里的脚本，不能装、不能版本化。

约束沿用已确认的决定：使用方是本地与容器内的 Agent；不引入常驻守护进程；不监听端口；只依赖 Python 与少量库；已有 `~/.okdokit/` 注册表必须原地可读。动机见 `proposal.md`，行为契约见 `specs/`。

## Goals / Non-Goals

**Goals:**

- 把原型迁成可安装包（`src/` 布局、`pyproject.toml`、console script `okdo`），**行为不变**，并由 characterization tests 锁住。
- 新增 stdio hub：一个条目接入全部上游，工具名命名空间化，按 profile 裁剪工具面，单上游故障隔离。
- 新增 `okdo call`：门控以一次性命令取数，默认只读，全程审计，凭据不进入门控的环境与参数。
- 建立 pytest 回归网，覆盖协议判定、调度去重、hub 路由与凭据路径。

**Non-Goals:**

- HTTP 监听面、远程 hub、跨主机调度（ADR-001 已否决）。
- 强隔离：独立 UID、常驻 broker、capability token。同一用户下 `0600` 文件本就可读，做 token 只是安全剧场。
- 结果交付（IM / webhook）、可视化面板、多机租约。
- 改变门控协议或状态语义——`gate-protocol` 是对既有行为的固化，不是重设计。

## Decisions

### D1. 包结构按"协议 / 执行 / 入口"三分，而不是按功能堆文件

```
src/okdokit/
  core.py     路径、状态、日志、锁、cron 解析
  gate.py     GATE/1 判定与三种协议输出
  agents.py   harness 注册表与 spawn
  mcp.py      server 定义注册表与导出
  hub.py      stdio 聚合代理（server 端 + client 端）
  call.py     门控侧一次性调用
  jobs.py     任务注册表与 tick
  cli.py      argparse 与子命令
```

分界标准是"能不能在没有子进程的情况下单测"：`gate`/`core`/`jobs` 纯逻辑，`agents`/`hub`/`call` 碰进程与 IO。原型的单文件入口保留为 `prototype/`，只读参考，不参与打包。

*替代方案*：继续单文件，用 `if __name__` 分支。否决——1300 行已经无法在不启动子进程的情况下测任何东西。

### D2. MCP 协议用官方 SDK，但隔离在一个模块后面

hub 同时扮演两个角色：对 Agent 是 server，对上游是 client。自己手写 JSON-RPC 要处理初始化协商、能力声明、通知、取消、进度，任何一处偏差都会表现成"某个客户端连不上"。因此 `hub.py` 内部依赖官方 `mcp` Python SDK，其余模块只依赖 `hub` 暴露的四个函数（`list_tools` / `call_tool` / `serve_stdio` / `connect`）。

*替代方案*：手写 JSON-RPC。否决——协议演进成本高于依赖成本。
*风险控制*：SDK 只出现在 `hub.py` 的 import 区；升级 SDK 只需回归 `tests/test_hub_*.py`。

### D3. 工具名用 `server__tool` 双下划线命名空间

单下划线会与工具名自身的下划线混淆（`inbox_list_new` 无法判断归属），双下划线是事实标准。注册时校验 server 名不含 `__`，工具名原样保留。

*替代方案*：扁平暴露 + 冲突时报错。否决——两个上游都叫 `search` 是常态，报错等于不可用。

### D4. 凭据放在 `secrets/`，由需要它的进程自己读，不签发 token

`~/.okdokit/secrets/<server>.json`，`0600`，只有 hub 与 `okdo call` 读取。门控脚本只调用 `okdo call`，自身环境里没有任何凭据。不引入 capability token：hub 是短命进程，token 没有独立验证方，签了也是自签自验；同一 UID 下门控本来就能读那个文件。

因此文档必须写清楚：这是**策略与审计边界**，不是沙箱。要真隔离，得等独立 UID 或常驻 broker，那是一个独立能力。

*替代方案*：短时 token + 常驻 broker。推迟——为一个本地单用户工具引入守护进程，与 ADR-002 冲突。

### D5. hub 随 Agent 启动，不做预热缓存

Agent 拉起 hub 时并发连接所有上游，任一失败只影响该上游。工具列表不落盘缓存：缓存会让"上游刚加的工具"看不见，而握手成本（本地 stdio 上游通常几十毫秒）远低于一次误判的代价。

*替代方案*：常驻 hub + 缓存。推迟到出现"上游超过 10 个"的实际反馈。

### D6. 注册表格式不动，导出保留一个版本

`~/.okdokit/{agents,mcp,jobs}/*.json` 字段完全不变，v1 直接读旧文件。`mcp export` 保留并打印弃用提示，给还没接 hub 的宿主留迁移窗口。

*替代方案*：引入新 schema + 迁移脚本。否决——收益为零，风险是用户现有任务读不出来。

### D7. 测试用"假上游"而不是 mock 内部函数

`tests/fixtures/fake_mcp.py` 是一个 30 行的 stdio MCP server，提供 3 个工具（1 个写、2 个读）和 1 个故意失败的调用。hub 与 call 的测试全部打这个真进程，不打桩：协议层的问题只有真握手才暴露得出来。

*替代方案*：mock SDK 对象。否决——mock 会把"我理解的协议"当成协议。

### D8. 凭据边界：注册时声明的连接参数可以导出，hub 持有的凭据永不导出

`mcp add --env/--header` 是用户显式写下的"怎么连"，它属于定义，导出时必须保留，否则客户端根本连不上。与之相对，`secrets/<server>.json`（0600）是 hub 自己持有的登录态，它 MUST NOT 出现在导出、日志、run record 或工具输出里。

这条边界决定了 `mcp-hub` 里"导出不得含凭据"的准确含义：**指 hub 持有的凭据，不是用户写在定义里的连接参数**。测试同时断言两个方向（`test_export_keeps_user_declared_env` 与 `test_export_never_leaks_hub_secrets`）。

*替代方案*：注册时只存引用、由 hub 注入。否决——客户端拿到的配置无法解析占位符，迁移期会全断。

## Risks / Trade-offs

- **SDK 版本漂移** → 只在 `hub.py` 依赖，锁上界版本；CI 跑协议回归。
- **N 个 Agent = N 个 hub 进程** → 接受。凭据刷新用文件锁串行化；进程内存不共享，也不引入共享缓存。
- **工具面过大撑爆 Agent 上下文** → 这是 hub 模式的真实代价。缓解：profile 过滤 + 每个 Agent profile 可配置 allowlist；在 README 明确写出"上游越多，`tools/list` 越大"。
- **迁移期双入口** → `prototype/` 与 `src/` 并存，直到 v1.0 tag 后删除；期间只改 `src/`。
- **`okdo call` 启动开销** → 每次调用一次上游握手。门控通常只调 1–3 次，可接受；超过则说明该用"一次取批"，写进文档。

## Migration Plan

1. 冻结 `prototype/`，只读。
2. 建包骨架，把 `core/gate/agents/mcp/jobs` 原样迁入，补 characterization tests，全绿后打 `v0.9.0`。
3. 加 `hub` 与 `call`，先测试后实现；`export` 加弃用提示。
4. README 重写；`okdo` 通过 `pipx install -e .` 安装并切换 PATH。
5. 回滚：`v0.9.0` 之前 `prototype/okdo.py` 仍可直接执行；之后回滚靠 git tag。

## Open Questions

- 上游工具数超过约 50 个时 `tools/list` 是否需要分页或分组懒加载——等真实数据，不影响本期实现。
- `okdo call` 是否支持一次调用内复用连接（批量取数）——若门控普遍需要 3 次以上再评估。