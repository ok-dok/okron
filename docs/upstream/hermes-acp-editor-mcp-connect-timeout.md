# Hermes: ACP 提供的 MCP server 在每轮执行前被 5s 连接超时打死，整轮以 `AuthorityRefusal('acp_mcp_discovery_failed')` 失败

- 版本：`Hermes Bundle: 0.1.5`，`hermes-agent v1.0.3 (2026.9.24) · upstream 0d114645`，Python 3.14.9
- 平台：macOS（darwin-arm64），`hermes acp` 由 ACP 客户端拉起
- 现象：ACP `session/new` 里带的 `mcpServers` 在会话建立阶段能注册成功，但**同一轮 prompt 执行时**又去重连一次，连接被 5 秒超时取消（`CancelledError`），随后 fail-closed 抛 `AuthorityRefusal('acp_mcp_discovery_failed')`，整轮 reply 变成 `⚠️ Something went wrong and I couldn't finish this reply.`；在没有超时的那些轮次里，则是模型侧根本看不到这些工具。

## 复现方式

1. 一个 stdio MCP server（本例是 `okron mcp serve --profile gate`，一个聚合网关：自己再拉起上游、对外暴露 `<server>__<tool>`）。冷启动完成 `initialize` + `tools/list` 实测：
   - release 二进制：1.71s
   - debug 二进制：**6.04s**
   - 同一进程内第二次拉起：0.14s
2. 用 ACP 客户端拉起 `hermes acp`，`session/new` 传：

```json
{"cwd": "/tmp", "mcpServers": [
  {"name": "okron", "command": "<path>/okron",
   "args": ["--home", "<okron-home>", "mcp", "serve", "--profile", "gate"], "env": []}
]}
```

3. 发一轮 `session/prompt`，宿主日志（`$HERMES_HOME/logs/agent.log`）稳定出现：

```
INFO  tools.mcp.client: MCP server 'editor_okron_<hash>' (stdio): registered 6 tool(s):
      mcp__editor_okron_<hash>__demo__search, ...__demo__read_item, ...__demo__slow
WARNING tools.mcp.client: Failed to connect to MCP server 'editor_okron_<hash>' (command=<path>/okron): CancelledError
INFO  tools.mcp.client: MCP: registered 0 tool(s) from 0 server(s) (1 failed: editor_okron_<hash> (CancelledError))
```

   `$HERMES_HOME/logs/errors.log` 里同一时刻的栈尾：

```
File ".../gateway/session_policy.py", line 1431, in policy_scope
    with (editor_scope(policy), editor_mcp_scope(authority, policy), aux_scope,
File ".../gateway/session_local_mcp.py", line 502, in editor_mcp_scope
    with _borrowed(authority, data['scope'], servers, _frozen_names(data, servers), policy.cwd) as (schemas, _):
File ".../gateway/session_local_mcp.py", line 207, in _borrowed
    raise AuthorityRefusal('acp_mcp_discovery_failed')
persistence.core.errors.AuthorityRefusal: acp_mcp_discovery_failed
```

   `$HERMES_HOME/logs/mcp-stderr.log` 里能看到同一个 server 在一轮里被拉起多次（会话建立一次、执行前又一次、失败后再来一次）。

## 根因

`gateway/session_local_mcp.py::_configs()` 给 ACP（editor）提供的 MCP server 写死了很短的连接预算：

```python
config.update(connect_timeout=5, timeout=30, lazy=False)
```

- `bind_editor_mcp()` / `rebind_editor_mcp()` 在会话建立时做一次 discovery（`partial=True`，失败可以降级），会冻结 manifest 并在作用域退出时断开连接；
- 真正执行一轮时，`policy_scope()` → `editor_mcp_scope()` → `_borrowed(..., partial=False)` 要**重新连**这些 server；这一次不允许缺服务器，`_connected()` 为空就再连；
- 5s 预算对「stdio 网关 / npx / node 系 server」明显不够（本例 debug 构建 6.04s、release 也有 1.71s，机器一忙就过线），连接被 anyio 在超时点取消 → `CancelledError`；
- `_borrowed` 把这个 `CancelledError` 当成「服务器没连上」，直接 `raise AuthorityRefusal('acp_mcp_discovery_failed')`，于是**一个可恢复的慢启动被升级成整轮失败**，且用户侧只看到一句通用错误。

为什么同一个 server 明明在会话建立阶段就已经注册成功、模型却仍拿不到工具：manifest 冻结后连接被释放，执行前重连又落在 5s 之外，`_connected()` 一直是空。

## 建议修复（已在本地验证）

最小改动、保持有界：

```python
# gateway/session_local_mcp.py::_configs
-        config.update(connect_timeout=5, timeout=30, lazy=False)
+        config.update(connect_timeout=30, timeout=30, lazy=False)
```

改完同一套 ACP 场景（4 轮会话：首轮调工具、次轮复用会话、慢轮取消、新一轮热加载 hub）从「每轮都失败/工具不可见」变成**连续两次全绿**，宿主日志里只剩正常的 `registered 6 tool(s)`，`CancelledError` 与 `acp_mcp_discovery_failed` 不再出现。

另外两个建议（非必须）：

1. **区分取消与真失败**：`_borrowed` 里 `register_mcp_servers()` 抛 `CancelledError` 时，语义是「超时/被取消」，不等于「server 坏了」。可以重试一次并在日志里说明，而不是直接 fail-closed 打死整轮；真要 fail-closed 也建议把原因带进用户可见错误，别只给一句通用事故提示。
2. **`connect_timeout` 允许按 server 覆盖**：ACP 传过来的 server 规格里支持 `env`，但没有超时字段。给一个 `timeout_s`/`connect_timeout_s`（或读 config 里的同名键）能避免宿主替所有人定死一个值。

## 影响面

- 任何「启动偏慢」的 editor MCP server（stdio 网关、`npx` 拉包、容器内启动、冷缓存机器）都会踩到；轻量、常驻、秒开的 server 不会暴露问题，所以这个 bug 很容易被本地快机器掩盖。
- 症状有两种表现：①`⚠️ Something went wrong`；②工具静默缺失，模型只能绕道 `tool_search`，看起来像「宿主不支持 ACP MCP」，容易误判到客户端一侧。

## 本地修复状态

- 已在 `~/.hermes-bundle/venv/.../site-packages/gateway/session_local_mcp.py` 打上 30s 补丁（Bundle 自带的 `mcp-stderr.log` 只影响被拉起的 server，不影响这里的预算）。
- 幂等脚本：`~/.hermes/local-patches/hermes-acp-mcp-connect-timeout.py`（`status` / `apply` / `revert`，改动前自动备份到 `~/.hermes/local-patches/backups/`）。**Bundle 每次升级都会覆盖 site-packages，升级后需重跑 `apply`**（`status` 返回 1 即未打）。
- 验证：同一套 ACP 端到端用例（4 轮：首轮调工具 → 复用会话 → 慢轮取消 → 新一轮热加载 hub）改前必然 SKIP/失败，改后连续两轮全绿（141s / 113s），首轮即通过；宿主日志只剩 `registered 6 tool(s)`，`CancelledError` 与 `acp_mcp_discovery_failed` 消失。

## v1.0.5 复验（2026-12-17）

- 本机安装目录 `~/.hermes/hermes-agent` 的 `HEAD` 为 `e84079c39520fd83a678a41cbeaab2c01dc4c114`，与远端 `v1.0.5` tag 指向的提交一致。`hermes --version` 仍显示 `v1.0.4+1498.ge84079c`，是因为本地仓库尚未拉取 `v1.0.5` tag，git describe 回退到旧 tag。
- **源码中仍有 5s 硬限制**：`gateway/session_local_mcp.py::_configs()` 第 141 行仍是 `config.update(connect_timeout=5, timeout=30, lazy=False)`，本机未打本地补丁。v1.0.5 的 `_borrowed` 改用 `_Held` 在会话/查看者存活期间尝试复用连接，但 `rebind_editor_mcp()` 每次绑定仍会先调用 `_disconnect()` 再做 `partial=True` 的 eager discovery；如果连接在 discovery 后被释放，执行轮仍会重新连接，每次连接都受 5s 限制。若 discovery 超时，server 会被 warning 后**静默从冻结 manifest 中剔除**，模型看不到工具；若 discovery 成功而执行前重连超时，则仍是 `acp_mcp_discovery_failed`。
- 本机单次实跑 `OKRON_TEST_KEEP=1 cargo test --test real_acp_providers real_hermes_acp_end_to_end -- --nocapture`：**attempt 1 即通过（21.12s）**。宿主日志显示 `editor_okron_...` 两次启动分别约 0.79s 与 0.04s，均成功 `registered 6 tool(s) from 1 server(s)`；`agent.log` / `errors.log` 未出现 `CancelledError`、`acp_mcp_discovery_failed` 或 `Failed to connect to MCP server`。说明在当前冷启动耗时远低于 5s 的机器上 v1.0.5 可以正常通过，但 5s 超时引发的慢启动风险（尤其 debug 二进制冷启动、机器繁忙或 npx/容器类 MCP server）仍然存在，上游修复建议不变。


