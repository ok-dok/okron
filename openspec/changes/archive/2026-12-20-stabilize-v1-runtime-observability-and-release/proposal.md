## Why

v1.0 发布后需要对运行时与发布链路做稳定性打磨：MCP Hub 上游重连后目录索引未重建；OAuth 缓存缺少并发刷新保护与 PKCE 自动化测试；观测指标/doctor 尚未覆盖 OAuth、MCP 重连、Webhook 死信与告警队列丢弃；Release 工作流依赖的 macOS arm64 runner 曾排队超时。

## What Changes

- MCP Hub 重连后重建工具/资源/prompt 目录索引；不支持的资源模板方法不再产生噪声告警日志。
- OAuth token 缓存读取与刷新使用文件锁串行化，补 PKCE 授权码流程端到端测试（含 S256 challenge、state 回调与 code 交换）。
- `okron metrics` 增加 Webhook 精确状态/死信、告警钩子丢弃、OAuth 刷新失败、MCP 上游失败/重连计数器；Webhook `/metrics` 同步增加精确状态与死信指标。
- `okron doctor` 增加 OAuth 缓存状态、Webhook 积压/死信提示与可选 `--probe` MCP 连通性探测。
- Release 工作流改为 Linux 独立构建 + 单 macOS Intel runner 交叉构建 x86_64/aarch64，支持 `workflow_dispatch` 演练，发布时支持已有 Release 资产更新。

## Capabilities

### Modified Capabilities

- `mcp-hub`：重连索引重建、OAuth 缓存并发安全与 PKCE 验证。
- `ops-observability`：运维指标扩展与告警丢弃计数。
- `cli-and-service`：doctor OAuth 状态、`--probe` 与发布工作流可靠性。

## Impact

仅影响 MCP Hub/OAuth/观测/CI 工作流与文档；保持既有 CLI 与状态目录兼容。
