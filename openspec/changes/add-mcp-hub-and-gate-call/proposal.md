# Proposal

## Why

定时任务最常见的浪费不是"跑错了"，而是"没活也跑"：cron 到点就唤起一整轮 Agent 会话，system prompt、工具 schema、记忆与技能全都要重新付一遍，一次冷启动就是几万 token。

v0.2 原型已经证明"门控先于会话创建"这条路可行，`okdo tick` 也能把 schedule、gate、agent 串起来。但原型停在**定义管理**：MCP 只导出成各家配置文件，凭据仍然散落在每个宿主的凭据库里，门控脚本更是完全拿不到 Agent 已有的 MCP 能力，只能自己去敲 HTTP、自己管 token。

结果就是三份重复：同一批 MCP server 定义写三遍、同一套 OAuth 登录做三遍、门控与 Agent 各自维护一套取数逻辑。v1 要把 okdokit 从"配置生成器"推进到"**定义、凭据、调用的单一入口**"，否则它没有存在的必要。

## What Changes

- **新增 `okdo mcp serve`（stdio hub）**：对 Agent 暴露一个 MCP 条目，内部代理所有已登记的 server；凭据只由 hub 持有与刷新，Agent 侧不再各自登录。仅 stdio，不做 HTTP 监听面。
- **新增 `okdo call`**：门控脚本在自己的子进程里调用 MCP 工具，复用 hub 的连接定义与凭据存储；默认只读白名单，写操作需任务级显式开启；凭据由 `okdo call` 在子进程内读取，**不进入门控脚本的环境变量、参数与日志**。
- **工程化落地**：`prototype/*.py` 迁移为 `src/okdokit/` 包，新增 `pyproject.toml` 与 console script `okdo`；先补 characterization tests 锁住 v0.2 已验收行为，再按 TDD 实现新能力。
- **BREAKING**：入口从"仓库里的 `okdo.py` 脚本"改为安装后的 `okdo` 命令；`OKDO_HOME` 默认值与状态目录结构保持不变，已有 jobs/agents/mcp 注册表可直接读取。
- **文档**：README 从设计草稿重写为产品文档；`openspec/` 成为规格唯一真相源，后续改动先提 change 再实现。

## Capabilities

### New Capabilities

- `gate-protocol`: 准入判定的协议与状态机——判定 JSON、stdout 约定、失败策略、跳过预算、水位线推进与重叠窗口、审计日志。这是"空跑不花钱"的根，必须最先固化。
- `agent-harness`: 可插拔的 Agent 运行时——按名字注册/移除 harness，命令模板与占位符展开，提示词投递方式（argv/stdin），超时与进程树回收。
- `mcp-hub`: MCP 的单一入口——server 定义的增删查、只读标记、多格式导出（兼容期），以及新增的 stdio hub：聚合代理、工具面分 profile（gate 只读 / agent 全量）、凭据持有与刷新。
- `gate-tool-access`: 门控访问工具面——`okdo call` 的参数与输出契约、只读白名单、凭据不落入调用方环境、调用审计。
- `job-scheduling`: 任务注册与调度——schedule 解析（cron 与 interval）、到期判定、单飞锁、run record、静默跳过与强制运行。

### Modified Capabilities

无。项目此前没有 spec，本 change 建立第一批能力基线。

## Impact

- **代码**：`prototype/` 的 5 个模块迁入 `src/okdokit/`（`core` / `gate` / `agents` / `mcp` / `jobs` / `cli`），新增 `hub.py` 与 `call.py`；`prototype/` 作为只读参考保留到 v1.0 发布。
- **依赖**：仅 Python 标准库 + 打包工具；不引入 Web 框架、不引入数据库。MCP 协议实现优先复用官方 Python SDK（`mcp`），若体积或版本不合适再退回手写 JSON-RPC。
- **CLI**：`okdo` 增加 `mcp serve`、`call`；其余子命令签名不变。
- **运行时**：hub 是短生命周期进程（由 Agent 拉起），不常驻、不监听端口；`okdo tick` 仍由系统 cron 每分钟驱动。
- **兼容性**：`~/.okdokit/` 现有 JSON 注册表格式不变；导出能力保留一个版本用于迁移，README 标注弃用时间。
- **风险**：stdio hub 代理多 server 时的启动延迟（每个上游 server 一次握手）；OAuth 刷新在多进程下的竞态，需要文件锁 fence，沿用 Hermes 已验证的做法。