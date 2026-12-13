## Why

定时任务之外还需要按事件唤起 Agent。上线前要解决权限误批、超时残留和结果误报，否则事件重试和取消会扩大影响。

## What Changes

- 修正 ACP 权限、结束原因、进程组回收和启动参数。
- 新增签名 Webhook 入口、本地持久队列和任务级排队、合并、替换。
- 支持 ACP 按需接入 MCP Hub、复用和恢复会话。用真实 Provider 验收。

## Capabilities

### New Capabilities

- `webhook-trigger`：本机事件接收与调度。

### Modified Capabilities

- `acp-runtime`：执行边界、会话恢复与 Hub 注入。

## Impact

扩展现有 Python CLI 和本地状态目录。定时任务继续由外部时钟触发。单机运行，不提供公网部署和跨机器租约。
