# mcp-hub Specification

## Purpose
把 MCP 的定义、连接与凭据收敛到单一入口：Agent 只认识一个 stdio 条目，门控只通过 CLI 取数，长期凭据不再散落在每个宿主的凭据库里。
## Requirements
### Requirement: 注册 MCP server 定义

系统 MUST 支持注册、查询、移除 MCP server 定义，传输类型支持 `stdio` 与 `http`（Streamable HTTP）。HTTP+SSE 传输已于 2025-03-26 弃用，系统 MUST NOT 接受 `sse` 传输类型：注册时拒绝，历史定义在连接时也 MUST 拒绝并给出迁移提示，MUST NOT 静默按其它传输处理。每条定义 MUST 带有 `read_only` 标记，缺省为 `true`；`read_only=true` 的定义不得声明写工具。

写工具 MUST 按**工具**判定，不能只按 server 标签：工具自带 `annotations.readOnlyHint=true` 视为只读；未标注时 MUST 按名称动词启发式判定（`write_*`、`create_*`、`delete_*`、`send_*` …），拿不准 MUST 归为写。

#### Scenario: 注册 stdio server

- **WHEN** 用户注册命令为 `npx`、参数为 `["-y","@modelcontextprotocol/server-filesystem","/data"]` 的 server
- **THEN** `mcp list` 显示该 server 及 `read_only=true`
- **AND** 参数以数组形式保存，不经 shell 拼接

#### Scenario: 参数以短横线开头

- **WHEN** 用户提供的参数中包含 `-y`
- **THEN** 系统正确保存该参数，不把它误判为命令行选项

### Requirement: stdio hub 以单条目聚合多个上游

系统 MUST 提供 `mcp serve`，在标准输入输出上扮演一个 MCP server，内部连接到所有已启用的上游 server。工具名 MUST 以 `server__tool` 形式命名空间化，避免上游重名冲突。

#### Scenario: 一个条目接入全部上游

- **WHEN** Agent 以 `command=okron, args=["mcp","serve"]` 启动 hub
- **THEN** 握手后 `tools/list` 返回全部上游工具，名字带 server 前缀
- **AND** `tools/call` 能路由到正确的上游

#### Scenario: 上游重名工具

- **WHEN** 两个上游都提供名为 `search` 的工具
- **THEN** 工具列表中分别出现 `a__search` 与 `b__search`
- **AND** 调用任一名字都路由到对应上游

### Requirement: hub 按调用方身份裁剪工具面

hub MUST 支持至少两种工具面：`gate` 只暴露 `read_only` 工具，`agent` 暴露全部工具。工具面 MUST 在 hub 侧强制执行，不能依赖客户端自觉。工具级只读判定 MUST 优先检查 `annotations.destructiveHint == true`（判写），其次检查 `annotations.readOnlyHint`；未标注时 MUST NOT 剥离原始工具名中的 `__`，MUST 先按 `camelCase`/缩略词边界切词再转小写，命中任意写/执行动词或未知动词一律保守判为写工具，仅命中已知读动词时判为只读。

#### Scenario: 门控看不见写工具与未标注驼峰写工具

- **WHEN** 以 `gate` 身份连接 hub，上游暴露 `write_item`、`createIssue`、`delete__record` 或 `issue_close`
- **THEN** `tools/list` 不包含这些写工具
- **AND** 直接调用这些工具名返回拒绝错误

### Requirement: 凭据只由 hub 持有

上游需要的凭据 MUST 只存储在 `$OKRON_HOME/secrets/`（权限 `0600`），且不得出现在导出的配置、任务定义、run record 或审计日志中。未配置 `broker_socket` 时，hub MUST 在每次 `mcp serve` 启动、建立上游连接时重新读取 secrets 文件，不在其它位置缓存，也不依赖宿主 Agent 的凭据库。配置 `broker_socket`（或 `OKRON_BROKER_SOCKET`）时，hub MUST 把所有 HTTP MCP 请求交给该 Unix socket 上的 Broker 转发，由 Broker 读取 secrets/OAuth 缓存并注入凭据及刷新令牌；hub 与客户端 MUST NOT 读取或接收原始凭据，且 Broker 不可达时 HTTP 上游 MUST fail-closed。Broker MUST 只允许访问 `mcp` 注册表中已配置的 HTTP(S) 上游，仅转发协议白名单请求头并丢弃客户端传入的凭据头，仅记录 `kind=broker` 元数据审计，socket 权限 `0600`、校验同 UID、限制单实例与并发连接数。

#### Scenario: Agent 侧没有凭据

- **WHEN** Agent 通过 hub 调用需要 OAuth 的上游工具
- **THEN** Agent 的配置与环境变量中不存在该凭据
- **AND** 调用由 hub 完成，Agent 只看到工具结果

#### Scenario: 更新凭据

- **WHEN** 用户替换了 secrets 文件里的 token
- **THEN** 下一次启动 hub 时使用新值，注册定义无需改动
- **AND** 旧值不再出现在新的连接参数中

#### Scenario: Broker 注入凭据且不暴露给客户端

- **WHEN** 配置 `broker_socket` 后 hub 调用使用 secrets 或 OAuth 的 HTTP MCP 上游
- **THEN** 上游收到 Broker 注入的授权头与凭据
- **AND** hub/客户端只能看到工具结果，客户端自带的 `Authorization` 头被忽略
- **AND** 过期 OAuth 令牌由 Broker 刷新并写回缓存

#### Scenario: Broker 不可达时 fail-closed

- **WHEN** 配置了 `broker_socket` 但 Broker 未运行或 socket 不可连接
- **THEN** HTTP MCP 连接失败并返回明确错误
- **AND** hub 不得回退为直接读取 secrets 发起请求

### Requirement: 单个上游故障不得拖垮整个 hub

任一上游启动失败或调用失败时，hub MUST 保持其余上游可用，并把错误限定在该上游的工具调用上。

#### Scenario: 一个 server 起不来

- **WHEN** 三个上游中有一个启动失败
- **THEN** 其余两个的工具仍可列出与调用
- **AND** 失败上游的工具调用返回明确错误并记录原因

### Requirement: 单二进制内置 MCP Hub 与一次性调用

`okron mcp serve` 与 `okron call` MUST 直接内置于 `okron` 二进制中，无需额外安装外部 Python MCP SDK，同时支持 `stdio` 与 Streamable `http` 上游传输。

#### Scenario: 无 Python SDK 环境下运行 Hub

- **WHEN** 仅分发单个 `okron` 二进制并执行 `okron mcp serve` 或 `okron call`
- **THEN** 无需外部 Python 包即可连接上游 MCP 服务并按策略过滤与审计调用

### Requirement: 按上游超时配置

MCP server 定义 MUST 支持可选 `connect_timeout` 与 `call_timeout`（秒）；Hub 连接/列举/调用上游时 MUST 优先使用 server 级配置，否则回退 `OKRON_HUB_CONNECT_TIMEOUT`（默认 10s）与 `OKRON_HUB_CALL_TIMEOUT`（默认 120s）。

#### Scenario: 慢启动上游不阻塞握手

- **WHEN** 上游启动耗时 3s，客户端先发送 `initialize` 再发送 `tools/list`
- **THEN** `initialize` 立即返回，`tools/list` 等待上游就绪后返回工具列表

### Requirement: MCP 协议资源与提示代理

Hub MUST 在 `initialize` 声明 resources/prompts 能力，并 MUST 代理 `resources/list`、`resources/templates/list`、`resources/read`、`prompts/list`、`prompts/get`；prompt 名称 MUST 使用 `<server>__<prompt>` 命名空间，重复资源 URI MUST 取首个上游并记录日志。`resources/read` 收到未命中静态索引的 URI 时，MUST 仅向声明了匹配静态前缀 `resourceTemplates` 的上游转发，不得向无关上游盲广播。

#### Scenario: 读取上游资源与提示

- **WHEN** 上游声明 resources/prompts 能力且客户端调用 `resources/read` 或 `prompts/get`
- **THEN** Hub 将请求转发到对应上游并返回其结果

#### Scenario: 未知 URI 不广播至无关上游

- **WHEN** 客户端请求 `resources/read` 且 URI 未命中任何静态资源或 `resourceTemplates` 前缀
- **THEN** Hub 直接返回 `-32002` 且不向无关上游转发该 URI

### Requirement: 采样请求本地应答

stdio 上游发出 `sampling/createMessage` 请求时，Hub MUST 调用 `sampling_command`（或环境变量 `OKRON_HUB_SAMPLING_COMMAND`）以 JSON stdin/stdout 应答；未配置或命令失败时 MUST 返回 JSON-RPC error。HTTP 上游在工具调用对应的 POST 响应的 `text/event-stream`（SSE）流中发起带 `method` 与 `id` 的 `sampling/createMessage` JSON-RPC 请求时，Hub（未启用 Broker）MUST 调用同一本地采样命令，并通过独立 POST（携带协议请求头、secrets/OAuth 注入头与会话 ID）回传 JSON-RPC `result` 或错误（未配置/命令失败时 MUST 为 `error` 且 code `-32601`），然后继续读取 SSE 直到匹配的最终响应。启用 `broker_socket` 时，上述 SSE 采样应答 MUST 由 Broker 在上游侧完成，Hub 客户端只接收最终响应。单次 MCP 请求中允许处理的 `sampling/createMessage` 回调 MUST 不超过 8 次，超限返回 JSON-RPC error（code `-32000`）；采样钩子子进程 MUST 注入 `OKRON_IN_SAMPLING_HOOK=1`，当检测到该标记时 MUST 拒绝递归触发并记录 `ok=false` 审计。SSE 响应解析 MUST 仅把无 `method` 字段且 id 与请求匹配的消息当作最终响应，避免与服务端请求 id 冲突。系统不要求实现独立 GET SSE 推送流。

#### Scenario: sampling 命令应答

- **WHEN** stdio 上游在工具调用中发起 `sampling/createMessage` 且已配置 `sampling_command`
- **THEN** Hub 执行本地命令并将输出作为采样结果返回上游，工具调用成功

#### Scenario: 递归或超限采样被拦截

- **WHEN** 采样钩子在 `OKRON_IN_SAMPLING_HOOK=1` 下再次触发采样，或单次请求发出超过 8 次采样请求
- **THEN** 系统拒绝执行采样命令并返回 JSON-RPC 错误

### Requirement: 上游断线自动重连

上游进程退出或连接错误时，Hub MUST 重新连接并刷新能力清单，然后重试当前调用一次。

#### Scenario: 首次调用进程退出

- **WHEN** 上游首次工具调用时进程退出，重连后第二次调用成功
- **THEN** 客户端收到成功的工具结果

### Requirement: HTTP 上游 OAuth 2.0

HTTP MCP 上游 MUST 支持 oauth 配置与 `okron mcp oauth <name>` 登录；支持 client_credentials、refresh_token 自动续期、issuer 元数据发现与 PKCE 授权码流程，令牌缓存 MUST 为 0600 且连接时自动注入 Bearer token。

#### Scenario: 过期令牌自动刷新

- **WHEN** 令牌缓存过期且包含 refresh_token
- **THEN** Hub 连接前调用 token endpoint 刷新并保存新令牌，再以新 Bearer token 连接上游

### Requirement: 重连后重建目录索引

Hub MUST 在上游断线重连成功后重建工具、resources/templates 与 prompts 的全局索引，重连后发现的新工具/资源/prompt MUST 立即出现在后续列表与调用路由中。`tools/call` 重连重建索引后 MUST 重新校验 `cat.blocked` 与 `cat.index`，若工具在 `gate` 视图下变为写工具 MUST 拒绝重试。

#### Scenario: 重连后工具改名或变为写工具

- **WHEN** 上游首次启动暴露 `before_crash`，崩溃重连后暴露 `after_crash`
- **THEN** `tools/list` 只返回新名称并可正常调用
- **WHEN** `gate` 视图下某工具重连后被判定为写工具
- **THEN** 重试被拦截并返回 refused 错误

### Requirement: OAuth 缓存并发安全与 PKCE 流程

OAuth token 缓存的检查/刷新/写回 MUST 在同一 `oauth-<server>` 文件锁内串行执行；PKCE 授权码登录 MUST 使用 S256 challenge 与 state 校验、校验 `getrandom` 与回环 `redirect_uri`、将已接受的回调 socket 切回阻塞模式并忽略空预连接与非回调请求（如 `/favicon.ico`）直到超时；自动打开浏览器前 MUST 校验 URL 为 `https://` 或回环 `http://`。

#### Scenario: PKCE 登录容忍 favicon 预连接

- **WHEN** 用户执行 `okron mcp oauth <name> --no-browser` 且客户端先请求 `/favicon.ico` 再发送合法回调
- **THEN** 服务端返回 404 后继续等待合法回调并完成 token 交换

### Requirement: HTTP MCP OAuth 自动发现

HTTP MCP 上游的 `oauth` 配置包含 `client_id` 且 server `url` 为 `http://`（仅限回环 `127.0.0.1`、`localhost`、`::1`）或 `https://` 时，系统 MUST 允许省略 `token_url` 与 `issuer`。所有非回环发现与令牌端点 MUST 强制使用 `https://`，且非回环服务器发现的元数据 MUST NOT 指向回环/私网/链路本地地址。当元数据包含 `resource`（RFC 9728）或 `issuer`（RFC 8414）时 MUST 校验其与预期值一致。发现结果 MUST 在进程内缓存至少 1 小时（过期后重新发现），成功后 MUST 写 `kind=oauth, action=discovered, server, issuer, has_authorization_endpoint` 审计日志。OAuth 发现与令牌请求客户端 MUST NOT 跟随 HTTP 重定向。`bearer_token` 在访问令牌缓存有效时 MUST 直接返回令牌且不得触发发现；需要刷新且未显式配置 `token_url` 时 MUST 优先复用缓存的 `token_url`（校验通过后），仅当缺失时才触发发现；发现失败且没有可用 `token_url` 时 MUST 返回明确错误且不得写缓存。显式 `token_url` / `issuer` / `authorization_url` 配置 MUST 保持兼容优先。

#### Scenario: 拒绝非回环明文与 SSRF 元数据

- **WHEN** 非回环服务器使用 `http://` 或通过 `WWW-Authenticate` / 元数据返回回环/私网地址
- **THEN** 发现流程拒绝该端点并报错，不发出越界请求

#### Scenario: 刷新锁定已缓存 token_url

- **WHEN** 访问令牌过期且 `secrets/<server>.oauth.json` 已缓存 `token_url` 与 `refresh_token`
- **THEN** 系统直接使用缓存的 `token_url` 执行刷新而不重新跑自动发现

### Requirement: Streamable HTTP 会话韧性与传输边界

Hub 与 Broker MUST 复用同一 `StreamableHttpTransport` 实现：禁用 HTTP 重定向、对响应与 SSE 流强制施加 16 MiB 总字节上限、按 SSE 规范用换行符拼接同一事件内的多行 `data:` 行、在所有错误文本中脱敏 URL 的 query 与 fragment。面对 OAuth 上游返回 `401` 时 MUST 执行一次加锁强制令牌刷新（优先锁定已缓存 `token_url`）并重试原请求一次；直连 `HttpMcpClient` 在非 `initialize` 请求返回 `404` 且存在 `Mcp-Session-Id` 时 MUST 清空会话并重新 `initialize` 后重试一次；会话关闭时 MUST 尽力发送带 `Mcp-Session-Id` 的 `HTTP DELETE`（1s 超时）。

#### Scenario: 多行 SSE 帧与重定向拦截

- **WHEN** 上游以多行 `data:` SSE 返回 JSON-RPC 响应，或返回 `302` 重定向
- **THEN** 多行 SSE 事件被正确拼接解析；`302` 重定向不被跟随并报错

#### Scenario: 401 刷新、404 重建与 DELETE 释放

- **WHEN** 上游依次返回 `401`（OAuth）或 `404`（会话过期），且最终会话正常关闭
- **THEN** 系统自动完成一次令牌刷新重试或会话重建重试，并在关闭时发送 `HTTP DELETE`

### Requirement: Hub 按需上游挂载与故障降级提示

`okron mcp serve` MUST 支持可选 `--servers <s1,s2>` 与 `--require <s1,s2>` 参数，仅挂载所列上游（未指定 `--servers` 时保持挂载全部已启用上游）。当指定 `--require` 时，Hub MUST 在初始化阶段同步校验所有必需上游连通性与工具列表；任一必需上游启动或发现失败时 MUST 记录 `mcp_required_unavailable` 告警、向 stderr 输出脱敏错误并以退出码 `1` fail-closed 退出。非必需上游启动失败时，Hub MUST 保持其余上游可用，对错误文本脱敏（移除 URL query/fragment 及长度至少为 6 的 secret 值并截断）后记录，并在 `tools/call` 或 `prompts/get` 命中 `<failed>__*` 时返回包含脱敏原因的显式降级提示。

#### Scenario: 必需上游失败导致 Hub fail-closed 退出

- **WHEN** 执行 `okron mcp serve --servers broken --require broken`
- **THEN** 进程退出码为 `1`，stderr 包含脱敏失败原因，且写入 `mcp_required_unavailable` 告警

#### Scenario: 可选上游失败返回脱敏降级提示

- **WHEN** 执行 `okron mcp serve --servers good,bad` 且 `bad` 启动报错中包含敏感 query 或 secret 值
- **THEN** `good` 的工具仍可正常列出与调用
- **AND** 调用 `bad__anything` 返回明确不可用降级提示，且错误文本中不包含原始 secret 或 URL query 参数

