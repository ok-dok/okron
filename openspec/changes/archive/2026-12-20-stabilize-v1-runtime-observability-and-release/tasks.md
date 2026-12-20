## 1. MCP Hub 与 OAuth 稳定性

- [x] 1.1 上游重连后调用 `rebuild_indexes` 重建工具/资源/prompt 索引；忽略模板方法不支持噪声。
- [x] 1.2 OAuth 缓存刷新加 `oauth-<server>` 文件锁；新增 PKCE 授权码 + S256 + state 回调端到端测试。
- [x] 1.3 扩展 fixture 与测试验证重连后工具名变化能反映到 `tools/list`。

## 2. 观测与体检

- [x] 2.1 `metrics` 增加 Webhook 精确状态/死信、告警丢弃、OAuth 刷新失败、MCP 失败/重连计数；Webhook `/metrics` 同步扩展。
- [x] 2.2 `doctor` 增加 OAuth 缓存状态、Webhook backlog/dead 提示与 `--probe` MCP 上游连通性探测。

## 3. 发布链路与验证

- [x] 3.1 Release 工作流改为 Linux + 单 macOS Intel 交叉构建 x86_64/aarch64，支持 workflow_dispatch 与已有 Release 资产更新。
- [x] 3.2 全量测试、clippy、OpenSpec 严格校验通过并归档，提交推送。
