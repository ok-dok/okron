# Tasks

## 1. 工程骨架

- [x] 1.1 创建 `pyproject.toml`（名称 `okdokit`、要求 Python ≥3.11、console script `okdo = okdokit.cli:main`），执行 `pip install -e .` 后 `okdo --version` 打印版本号
- [x] 1.2 建立 `src/okdokit/{__init__,core,gate,agents,mcp,jobs,cli}.py` 骨架并让 `python -c "import okdokit"` 通过
- [x] 1.3 配置 pytest（`tests/`、`OKDO_HOME` 指向临时目录的 fixture），`pytest -q` 在空测试集上退出码为 0
- [x] 1.4 把原型 `core/gate/agents/mcp/jobs` 迁入 `src/okdokit/`，保留函数名与行为，`okdo doctor` 输出与原型一致（人工比对路径与计数）

## 2. GATE/1 协议

- [x] 2.1 写 `tests/test_gate_parse.py`：覆盖最后一行 JSON、前面有日志行、空输出、非 JSON 四种输入，先红后绿
- [x] 2.2 实现判定解析使 2.1 全绿，并在解析失败时返回 `parse_error` 而不是抛异常
- [x] 2.3 写 `tests/test_gate_protocols.py` 的三份 golden 输出（`hermes` / `exit` / `json`），实现后逐字节比对通过
- [x] 2.4 测试并实现失败策略：崩溃 + `open` 判 run、崩溃 + `closed` 判 skip，断言审计行含 `crashed`
- [x] 2.5 测试并实现跳过预算：连续 6 次跳过，第 7 次强制 run 且 reason 含预算说明；run 后计数归零
- [x] 2.6 测试并实现水位线：skip 不推进、run 推进并回退 300 秒重叠窗口；`check` 不写状态与日志
- [x] 2.7 在 README 增加一节门控协议说明（判定示例、三种协议、失败策略选择表），并让示例可直接复制运行

## 3. Agent harness

- [x] 3.1 测试占位符展开：`{{prompt}}`/`{{job}}`/`{{run_id}}`/`{{mcp_config}}`/`{{gate_context}}` 全部替换，未提供者展开为空
- [x] 3.2 测试 `prompt_mode=stdin`：含换行的提示词从 stdin 完整到达，且不出现在 argv
- [x] 3.3 测试超时与进程组回收：worker 派生孙进程后超时，孙进程也被终止，状态为 `timeout`
- [x] 3.4 测试缺失 harness：`agent=ghost` 时 run 记录为 `error`，无子进程产生
- [x] 3.5 在 README 记录四个 preset（claude/codex/hermes/echo）的等价命令与适用场景

## 4. MCP 定义与导出

- [x] 4.1 测试定义校验：`args` 以 `-` 开头、`args` 为 JSON 数组字符串、非法名字三种情况
- [x] 4.2 测试三种导出格式（claude/codex/hermes）golden 文本，包含只读过滤分支
- [x] 4.3 测试导出结果不含 token/cookie/password 字段（对含 `env` 的定义做正向断言）
- [x] 4.4 给 `mcp export` 加弃用提示，测试 stderr 含 "deprecated"，README 标注保留一个版本

## 5. stdio hub

- [x] 5.1 写 `tests/fixtures/fake_mcp.py`（30 行 stdio server：2 个读工具、1 个写工具、1 个必失败调用），并能被 `python -m` 启动完成握手
- [x] 5.2 测试 `tools/list` 聚合与命名空间：两个假上游都叫 `search` 时返回 `a__search` 与 `b__search`
- [x] 5.3 实现 hub 的 server 端与 client 端，使 5.2 绿；`okdo mcp serve` 可被真实 MCP 客户端握手
- [x] 5.4 测试 `tools/call` 路由：调用 `a__search` 只命中上游 a，参数原样透传
- [x] 5.5 测试 profile 裁剪：`gate` 身份看不到写工具，直接调用写工具名返回拒绝；`agent` 身份可见
- [x] 5.6 测试故障隔离：三个上游中一个启动失败，其余工具可列出可调用，失败上游调用返回明确错误
- [x] 5.7 测试凭据路径：`secrets/*.json` 权限为 `0600`，hub 读到凭据但 `tools/list` 输出与日志中无凭据片段
- [x] 5.8 实现并发连接与单上游超时（默认 10 秒），测试一个上游卡住时 hub 在超时后仍返回其余工具

## 6. okdo call

- [x] 6.1 测试输出契约：成功时 `{"ok":true,"result":...}` 且退出码 0，失败时 `{"ok":false,"error":{...}}` 且退出码非 0
- [x] 6.2 测试默认只读：调用写工具被拒，审计记录一次拒绝；任务声明 `allow_write=true` 且带 `--allow-write` 时放行
- [x] 6.3 测试凭据不落入调用方：门控子进程 env/argv 无凭据，调用仍成功；401 时输出不含凭据片段
- [x] 6.4 测试超时与输出上限：上游卡住 20 秒后返回超时错误，超长输出被截断并标注
- [x] 6.5 实现审计行（时间、server、工具、耗时、结果、run_id 关联），测试 3 次调用产生 3 行且可按 run_id 关联
- [x] 6.6 在 `okdo call --help` 与 README 写明"半可信代码、同一用户边界"的隔离说明

## 7. 任务调度

- [x] 7.1 测试 schedule 解析：五段 cron、interval、非法表达式注册即拒绝
- [x] 7.2 测试到期判定：`*/5` 在 15:05 到期一次、15:06 不到期
- [x] 7.3 测试槽位去重：同槽第二次触发不产生新 run record
- [x] 7.4 测试单飞锁：长任务跨周期时下一轮跳过并记录 `locked`，stale 后可回收
- [x] 7.5 测试 run record 完整性：`ok/error/skipped/timeout` 四态各一条，输出超限时截断标注
- [x] 7.6 测试 `tick` 无常驻：连续两次调用互不影响，杀进程后再次调用可继续（用子进程模拟）

## 8. 文档与发布

- [x] 8.1 重写 README：产品定位、五个能力一图、快速开始（安装 → 注册 agent → 注册 mcp → 建任务 → tick）、故障排查
- [x] 8.2 增加 `docs/gate-authoring.md`：门控脚本模板（Python/Shell）、常见判定、调试用 `check`
- [x] 8.3 增加 `CHANGELOG.md` 与 `v1.0.0` tag 说明，标注 `prototype/` 的删除计划
- [x] 8.4 写 `docs/install.md`：pipx / venv / 容器三种安装方式，含 `OKDO_HOME` 挂载说明

## 9. 集成验证

- [x] 9.1 端到端：假上游 + 门控 + echo harness + `tick`，空跑 0 次 worker、有数据 1 次 worker，断言 run record
- [x] 9.2 Hermes 互操作回归：`--script` 指向 `okdo run` 时，跳过返回 `{"wakeAgent": false}`，准入返回 `{"wakeAgent": true}`
- [x] 9.3 跨宿主回归：同一门控分别以 `-p hermes/exit/json` 跑三种宿主消费路径，结果一致
- [x] 9.4 性能基线：记录 hub 冷启动（3 个本地上游）与 `okdo call` 单次耗时，写入 `docs/perf.md`

## 10. CR 第 1 轮修复

- [x] 10.1 写保护落到工具级：`annotations.readOnlyHint` 优先 + 动词启发式，gate 工具面隐藏写工具并拒绝直调
- [x] 10.2 任务级 `allow_write`：`job add --allow-write` + 调用级 `--allow-write` 双条件；run record 记录 `writes`
- [x] 10.3 门控 stdout 截断改为保留尾部，长日志不再切掉判定
- [x] 10.4 codex 导出合并 env 表，产物可被 TOML 解析器读取

## 11. CR 🟡 批次

- [x] 11.1 hub 并发连接上游 + 关闭超时兜底（不再线性叠加）
- [x] 11.2 `call` 超限输出保留结果块，消除 `ok:true` + `error` 自相矛盾
- [x] 11.3 `write_json` 改 `mkstemp` 原子写，消除固定 `.tmp` 名并发截断
- [x] 11.4 `$OKDO_HOME` 下 JSON 与导出产物统一 0600

## 12. review 决策批次

- [x] 12.1 移除 `sse` 传输，只保留 `stdio|http`
- [x] 12.2 `tick` 并发执行到期任务（`OKDO_TICK_PARALLEL`），单飞锁不变
- [x] 12.3 门控断路器：连续失败 N 次后暂停 + 指数退避 + `circuit_open` 告警 + status 展示
- [x] 12.4 凭据文件统一 `{"env","headers"}` 形状，扁平写法兼容，嵌套值跳过并记日志，权限告警
- [x] 12.5 `log.jsonl` 按大小轮转（`OKDO_LOG_MAX_BYTES` / `OKDO_LOG_BACKUPS`）

## 13. review 第 5 轮

- [x] 13.1 `commit --admit` 清断路器状态（`not_before` / `consecutive_errors` / `last_error`）
- [x] 13.2 `evaluate_gate` 读—跑—写加锁（线程锁 + flock），并发 tick 共用门控不丢状态
- [x] 13.3 日志写入与轮转同锁，消除并发下的归档/丢行
- [x] 13.4 `secrets` 的 env/headers 形状校验（非对象跳过 + `secrets_bad_shape`）
- [x] 13.5 历史 `sse` 定义读侧拒绝（connect / export 给迁移提示）
- [x] 13.6 `tick` 单任务 `SystemExit` 隔离
- [x] 13.7 `okdo call` 超时改按「到点」判定，不再依赖异常组类型

## 14. review 第 6 轮

- [x] 14.1 断路器告警按故障事件去重（`opened` 只在首次打开时为真）
- [x] 14.2 `okdo status` 统计跨日志轮转（当前文件 + `.1..N`）
- [x] 14.3 任务启动前失败也落 run record 并更新 `last_status`

## Workflow follow-up

- 全部任务完成后执行 `openspec archive add-mcp-hub-and-gate-call`，把 delta 合并进主 specs
- 推送到云效仓库并在 MR 里贴 `openspec validate --strict` 与 `pytest -q` 的输出