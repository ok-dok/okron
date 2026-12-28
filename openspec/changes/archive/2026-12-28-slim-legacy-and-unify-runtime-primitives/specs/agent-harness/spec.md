## MODIFIED Requirements

### Requirement: 执行必须受超时与进程树回收约束

每次子进程执行（门控、Agent CLI、钩子、通知与采样命令）MUST 经统一 `ProcessGroupRunner` 约束：独立进程组（`setsid`）、异步 `stdin` 写入并立即关闭管道、有界尾部输出采集（持续排空以防 `SIGPIPE` 与 OOM），超时或中断时 MUST 无条件向整个进程组发送 `SIGTERM -> SIGKILL`（即使外层包装进程已先退出），并以有限超时等待输出管道避免逃逸孙进程阻塞。同时检测进程组消亡状态并暴露 `cleanup_unconfirmed`。`StdioMcpClient::shutdown` 与 `hub::serve` 退出时同样 MUST 无条件回收子进程组。

#### Scenario: 子进程派生孙进程或阻塞读 stdin

- **WHEN** 子进程不读取大体积 stdin 或外层包装进程退出后仍有孙进程存活
- **THEN** 父进程按时触发超时或完成回收，不发生管道死锁或孤儿进程残留
- **AND** run record 的 `status` 为 `timeout`（超时场景）

### Requirement: 门控模板库

项目 MUST 提供 5 个内置门控模板（`basic`、`git-changes`、`github-pr-files`、`http-json`、`rss-atom`），所有模板 MUST 遵循严格 `GATE/1` 协议并在无变化时输出 `skip`。

#### Scenario: 模板符合门控协议

- **WHEN** 使用 `okron gate init git-changes` 或 `okron gate init github-pr-files` 生成模板并执行 `okron check <name>`
- **THEN** 模板可运行并输出合法 `run` 或 `skip` 裁决
