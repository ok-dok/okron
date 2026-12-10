# Tasks

## 1. 权限模型

- [x] 1.1 新增 `okron.permissions`：策略规范化、白名单解析、glob 匹配、命令/工具事实提取
- [x] 1.2 `policy=auto`：读类 + 白名单命中才批准；空名单等同读
- [x] 1.3 `policy=write`：配置白名单后收窄写类；未配置保持原行为
- [x] 1.4 `read` / `bypass` 与非空白名单组合在注册/加载时拒绝

## 2. Agent 与 CLI

- [x] 2.1 `agents.validate` / `load` / `load_all` 支持 `permission_allow` 并校验
- [x] 2.2 `agent add` 新增 `--permission-allow`、`--allow-tool`、`--allow-command`
- [x] 2.3 `--permission-policy` 接受 `auto`；`agent test` 输出白名单
- [x] 2.4 `AcpProvider` 读取白名单，权限请求执行 `decide_permission`

## 3. 审计与文档

- [x] 3.1 权限摘要输出命中规则 `via <rule>`
- [x] 3.2 README 增加 auto、白名单语法和命令示例
- [x] 3.3 `docs/acp.md` 增加授权模型、匹配规则和边界说明
- [x] 3.4 CHANGELOG / 版本号更新

## 4. 测试与规格

- [x] 4.1 fake ACP 支持命令、工具、未知 kind 权限场景
- [x] 4.2 测试 auto 放行/拒绝、write 白名单收窄、白名单校验
- [x] 4.3 测试命令/工具/kind 匹配与审计规则
- [x] 4.4 运行 pytest、ruff、mypy、`openspec validate --all --strict`