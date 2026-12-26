# yi-code 架构改造计划

目标是让桌面、CLI、MCP 和移动网关共用业务规则，让会话与调度能在普通 Rust 测试中运行。沿用现有 Command、Event、Worker 和 Store，按一条可验证的业务流程逐步迁移。

| 顺序 | 改造范围 | 验收条件 |
| --- | --- | --- |
| 1（已完成） | 定时任务的创建、编辑、启停、删除统一由存储模块提交 | 模拟写入失败，CLI 返回错误，桌面保留原状态。恢复写入后重试并重新加载，结果一致 |
| 2（已完成） | 提取单轮会话结束判定，实时处理和后台回放共用规则 | 普通 Rust 测试覆盖完成、取消、拒绝、限额和网络中断。GPUI 测试验证队列、通知和取消回放 |
| 3（本地通过，待远端验证） | 清理格式和 Clippy 存量问题，接入 Windows 持续集成 | 合入主分支前，GitHub Actions 的 Rust 与移动网关及 Web 宿主两项检查均通过 |
| 4（本地通过，待 Linux CI 验证） | 将会话状态、队列、协作回执和 Worker 传输提取为独立的 `yi-session` 包 | 无 GPUI 验证发送、审批、取消、断线恢复、重试与前端接管。桌面、CLI、MCP 共用会话规则 |
| 5（本地通过，待 Linux CI 验证） | 将触发时间计算、轮询、持久队列和四种目标的分发提取到 `yi-session` | 重启恢复已推进计划的任务，按执行 ID 补写已投递记录。验证模型配置失败、会话复用、群聊轮次去重及 CLI、MCP 入口 |
| 6.1（普通会话本地通过） | 通过 `--headless` 在 Tokio 中直接驱动会话引擎 | 空目录启动、CLI 和 MCP 跨端收发、断线后重连、桌面双向接管，核对消息 ID 和投递次数 |
| 6.2（本地通过） | 将协助回传、群聊、Bot 与定时任务接入无窗口宿主 | 使用同一组 CLI 和 MCP 用例验证各类目标，统一后台自动唤醒入口 |
| 6.3 | 桌面通过命令和事件接入宿主 | 桌面与外部前端查看同一轮流式回复、审批和队列，客户端退出后任务继续执行 |

## 前端与引擎边界

[会话引擎](crates/session/src/lib.rs) 管理消息投递、轮次状态、审批与提问、回执、持久化队列及协作通知。Worker 通过异步字节流收发命令并回放历史，宿主负责建立连接。[接入说明](README.md#接入会话引擎)

[调度引擎](crates/session/src/schedule.rs) 决定下次唤醒时间，按触发顺序保存待执行项。[目标分发](crates/session/src/schedule/dispatch.rs) 根据宿主提供的工作区和会话信息，决定创建、复用、配置或投递。消息队列在写入消息时保存回执，群聊用执行 ID 标记轮次。调度记录写入成功后再清理消息回执。

[无窗口宿主](src/headless.rs) 在 Tokio 中串行处理 CLI、MCP 和 Worker 事件，与桌面共用[命令规则](src/session_commands.rs)和[配置解析](src/session_config.rs)。同一数据目录由一个宿主持有。切换宿主时通过 Worker 历史恢复回执和进行中的轮次。[运行示例](README.md#无窗口运行会话与定时任务)

手动常驻和 CLI 自动唤醒共用同一套无窗口宿主。宿主通过持久化队列完成协助回传、批次汇总和归档。两端共用 [Bot 与记忆命令](src/bot_commands.rs)、[消息读取](src/session_messages.rs)、[群聊历史](src/group_history.rs)和[调度命令](src/schedule_commands.rs)。

桌面仍在 GPUI 中独立驱动 Worker 事件和[调度计时](src/ui/schedules/runtime.rs)。6.3 将以同一会话的流式回复、队列和审批为验收范围，改为由桌面订阅宿主事件。

## 本地复验

在仓库根目录执行以下命令。定时任务测试在临时数据目录内模拟写入失败，会话测试使用本地事件回放。

```powershell
cargo test --locked -p yi-session
cargo test --locked -p yi-code --bin yi-code -- schedule replay_cancellation failed_or_cancelled_turn network_interrupted_end_turn
cargo build --locked -p yi-code --features acp-smoke --bins
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --schedule
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --headless
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --handoff
python .\scripts\mcp-smoke.py --app .\target\debug\yi-code.exe
python .\scripts\mcp-smoke.py --app .\target\debug\yi-code.exe --headless
cargo build --locked -p yi-code --bins
```

[持续集成](.github/workflows/ci.yml) 在面向 `main` 的拉取请求和推送到 `main` 时运行。Linux 单独测试会话引擎，Windows 验证整个 Rust 工作区和移动网关、Web 宿主。Rust 1.98.1 和 Node.js 24 分别使用 `Cargo.lock` 和 `mobile/gateway/package-lock.json` 锁定依赖。

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=2

npm ci --prefix mobile/gateway
node --test mobile/gateway/*.test.mjs mobile/src/host.test.mjs
```
