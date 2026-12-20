## 1. 凭据 Broker MVP

- [x] 1.1 新增 `src/broker.rs`：Unix socket 服务、同 UID 校验、单实例锁、0600 socket、非 socket 保护、并发上限、白名单头转发、secrets/OAuth 注入与刷新、`kind=broker` 元数据审计。
- [x] 1.2 新增 `broker_socket` 配置/环境变量与 `okron broker serve|status` CLI。
- [x] 1.3 Hub HTTP MCP 在配置 `broker_socket` 时经 Broker 发送 JSON-RPC，未配置时保留直接连接兼容路径。
- [x] 1.4 新增 `tests/broker_mcp.rs` 覆盖静态密钥注入、客户端伪造头、未知 server、OAuth 过期刷新、双实例互斥、非 socket 保护、0600 权限、状态探测与 Broker 不可达时 fail-closed。
- [x] 1.5 更新 README、安装文档、SECURITY 与 CHANGELOG，归档 OpenSpec 变更。
