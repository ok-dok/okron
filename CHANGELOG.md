# Changelog

## 0.9.0 — 未发布

首个可安装版本，行为等价于 v0.2 原型，并补齐测试与 hub。

### 新增

- `okdo mcp serve`：一个 stdio 条目聚合全部上游，工具名 `server__tool`，`--profile gate` 只暴露只读 server，单上游故障隔离。
- `okdo call`：门控侧一次性调用，默认只读，超时与输出上限，每次调用落审计。
- `src/okdokit/` 包结构：`core` / `gate` / `agents` / `mcp` / `hub` / `call` / `jobs` / `cli`。
- 69 条 pytest：GATE/1 协议、失败策略、跳过预算、水位线、harness 超时树杀、MCP 导出、hub 路由与故障隔离、调用契约、调度去重。
- `docs/gate-authoring.md`、`docs/install.md`。

### 修复（相对原型）

- 未提供的占位符保留原文 → 现在展开为空。
- 任务引用未注册 harness 时抛异常中断 tick → 现在记 `status=error` 并继续。
- `--args` 传字符串被逐字符拆分。
- `job update` 对已解析的 schedule 二次解析必崩。

### 变更

- `OKDO_HOME` 由模块级常量改为 `core.home()`，`--home` 不再依赖 import 顺序。
- 新增 `OKDO_GATE_DIRS`（路径分隔符分隔），可挂多个门控目录。
- `mcp export` 标记为弃用，保留一个版本用于迁移；推荐 `mcp serve`。
- 新增 `secrets/` 目录；hub 的凭据与"连接定义"分离（见 design D8）。

## 0.2.0 — 原型

单目录脚本：门控判定、三种宿主协议、harness 注册、MCP 导出、`tick` 调度与去重。保留在 `prototype/`，只读参考，v1.0 后删除。