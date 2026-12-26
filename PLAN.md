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
| 6.3（单会话窗口本地通过） | 独立桌面窗口和外部前端通过命令和事件接入宿主 | 桌面与外部前端查看同一轮流式回复、审批和队列，客户端退出后任务继续执行 |
| 6.4（主聊天区本地通过） | 桌面和无窗口宿主通过同一个 `Session` 收发命令和处理轮次 | 主聊天区首轮收到部分回复后取消，立即续发并双向交接，验证消息 ID、取消回执、队列和发送次数 |
| 6.5（普通会话本地通过） | 统一附件、提问、人工审批及历史恢复的前端接口 | 新前端能查看完整待处理项，按会话与请求 ID 答复，恢复后验证历史搜索和流式增量衔接 |
| 6.6（本地通过） | 将桌面调度和协作执行逻辑移入宿主 | 定时任务执行中切换宿主，核对触发次数、群聊轮次、批次回传和归档结果 |
| 7.0（下一步） | 独立构建引擎程序，解除宿主对 GPUI 的编译依赖 | 单独构建并启动宿主，检查依赖树，验证 CLI、MCP 与桌面客户端接入 |

## 前端与引擎边界

[会话引擎](crates/session/src/lib.rs) 管理消息投递、轮次状态、审批与提问、回执、持久化队列及协作通知。Worker 通过异步字节流收发命令并回放历史，宿主负责建立连接。[接入说明](README.md#接入会话引擎)

[调度引擎](crates/session/src/schedule.rs) 决定下次唤醒时间，按触发顺序保存待执行项。[目标分发](crates/session/src/schedule/dispatch.rs) 根据宿主提供的工作区和会话信息，决定创建、复用、配置或投递。消息队列在写入消息时保存回执，群聊用执行 ID 标记轮次。调度记录写入成功后再清理消息回执。

[无窗口宿主](src/headless.rs) 在 Tokio 中串行处理 CLI、MCP 和 Worker 事件，与桌面共用[命令规则](src/session_commands.rs)和[配置解析](src/session_config.rs)。同一数据目录由一个宿主持有。切换宿主时通过 Worker 历史恢复回执和进行中的轮次。[运行示例](README.md#无窗口运行会话与定时任务)

手动常驻和 CLI 自动唤醒共用同一套无窗口宿主。宿主通过持久化队列完成协助回传、批次汇总和归档。两端共用 [Bot 与记忆命令](src/bot_commands.rs)、[消息读取](src/session_messages.rs)、[群聊历史](src/group_history.rs)和[调度命令](src/schedule_commands.rs)。

[单会话窗口](src/ui/session_view.rs) 和外部前端通过同一个 [IPC 订阅接口](src/cli.rs) 连接桌面或无窗口宿主。宿主读取当前轮次、审批、最近消息与待发队列，由 [yi-session](crates/session/src/watch.rs) 合并同一会话的更新。客户端关闭后宿主持有 Worker 并继续推进队列。

[主聊天区](src/ui/acp_chat.rs) 和无窗口宿主都把 Worker 连接交给 `yi-session` 管理。两端使用 `Session::send` 投递命令，通过 [Session::apply](crates/session/src/worker/turn.rs) 恢复消息 ID、处理审批和提问、结算插话与轮次回执。桌面直接借用当前轮的聊天记录，无窗口宿主用 `Turn` 收集文本。回放已完成的轮次时，外部仍看到连接中，历史审批和问题不会重新弹出。

[附件导入](src/attachment.rs)供桌面草稿和 CLI 共用。命令在调用端读取源文件，宿主将附件和消息一起写入队列。[表单校验](crates/session/src/question/submit.rs)由引擎执行，独立窗口与主工作台复用问题卡片。无窗口宿主在连接就绪前[合并历史分片](src/headless/session/history.rs)，就绪后将当前回复接入[消息搜索](src/session_messages.rs)。[本地前端接入示例](README.md#从本地前端发送附件处理请求和搜索历史)

[调度运行时](crates/session/src/schedule/runtime.rs)在 Worker 回放期间先保存到期项，接管完成后恢复队首、分发任务、写入执行记录并清理回执。桌面通过 [GPUI 适配器](src/ui/schedules/runtime.rs)唤醒计时器、提交工作区命令和显示通知，[无窗口宿主](src/headless/schedules.rs)直接调用存储和会话连接。两端都实现 `ScheduleHost`。

[群聊执行](src/group_history/execution.rs)按轮次 ID 核对成员状态，先写入历史再派发或确认结果。[协作回传](src/collaboration.rs)在接回 Worker 后核对消息回执，[助手归档](src/session_archive.rs)统一检查未完成任务、待发队列和草稿，并保存可供查询的消息与回复。

双向交接验收使用 `--schedule-handoff`。桌面自动触发会话并派发普通助手和 Bot，无窗口宿主接回后收齐批次并自动触发群聊，再交回桌面完成顺序讨论。脚本检查 Worker 对应的模拟 ACP 进程、执行 ID、成员发言顺序、汇总次数和助手归档结果。

当前桌面和无窗口宿主仍在同一可执行文件中。下一步独立构建宿主，验证无 GPUI 依赖的命令、订阅和 Worker 连接。

## 本地复验

在仓库根目录执行以下命令。定时任务测试在临时数据目录内模拟写入失败，会话测试使用本地事件回放。

```powershell
cargo test --locked -p yi-session
cargo test --locked -p yi-code --bin yi-code -- schedule replay_cancellation failed_or_cancelled_turn network_interrupted_end_turn
cargo build --locked -p yi-code --features acp-smoke --bins
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --schedule
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --schedule-handoff
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --headless
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --handoff
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --watch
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
