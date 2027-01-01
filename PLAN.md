# yi-code 架构改造计划

目标是让桌面、CLI、MCP 和手机端共用主机业务规则，让会话与调度能在普通 Rust 测试中运行。沿用现有 Command、Event、Worker 和 Store，按一条可验证的业务流程逐步迁移。

| 顺序 | 改造范围 | 验收条件 |
| --- | --- | --- |
| 1（已完成） | 定时任务的创建、编辑、启停、删除统一由存储模块提交 | 模拟写入失败，CLI 返回错误，桌面保留原状态。恢复写入后重试并重新加载，结果一致 |
| 2（已完成） | 提取单轮会话结束判定，实时处理和后台回放共用规则 | 普通 Rust 测试覆盖完成、取消、拒绝、限额和网络中断。GPUI 测试验证队列、通知和取消回放 |
| 3（本地通过，待远端验证） | 清理格式和 Clippy 存量问题，接入 Windows 持续集成 | 合入主分支前，GitHub Actions 的 Rust、手机 Web 和云中继检查均通过 |
| 4（本地通过，待 Linux CI 验证） | 将会话状态、队列、协作回执和 Worker 传输提取为独立的 `yi-session` 包 | 无 GPUI 验证发送、审批、取消、断线恢复、重试与前端接管。桌面、CLI、MCP 共用会话规则 |
| 5（本地通过，待 Linux CI 验证） | 将触发时间计算、轮询、持久队列和四种目标的分发提取到 `yi-session` | 重启恢复已推进计划的任务，按执行 ID 补写已投递记录。验证模型配置失败、会话复用、群聊轮次去重及 CLI、MCP 入口 |
| 6.1（普通会话本地通过） | 通过 `yi serve` 在 Tokio 中直接驱动会话引擎 | 空目录启动、CLI 和 MCP 跨端收发、断线后重连、桌面双向接管，核对消息 ID 和投递次数 |
| 6.2（本地通过） | 将协助回传、群聊、Bot 与定时任务接入无窗口宿主 | 使用同一组 CLI 和 MCP 用例验证各类目标，统一后台自动唤醒入口 |
| 6.3（单会话窗口本地通过） | 独立桌面窗口和外部前端通过命令和事件接入宿主 | 桌面与外部前端查看同一轮流式回复、审批和队列，客户端退出后任务继续执行 |
| 6.4（主聊天区本地通过） | 桌面和无窗口宿主通过同一个 `Session` 收发命令和处理轮次 | 主聊天区首轮收到部分回复后取消，立即续发并双向交接，验证消息 ID、取消回执、队列和发送次数 |
| 6.5（普通会话本地通过） | 统一附件、提问、人工审批及历史恢复的前端接口 | 新前端能查看完整待处理项，按会话与请求 ID 答复，恢复后验证历史搜索和流式增量衔接 |
| 6.6（本地通过） | 将桌面调度和协作执行逻辑移入宿主 | 定时任务执行中切换宿主，核对触发次数、群聊轮次、批次回传和归档结果 |
| 7.0（本地通过） | 独立构建引擎程序，解除宿主对 GPUI 的编译依赖 | 单独构建并启动宿主，检查依赖树，验证 CLI、MCP 与桌面客户端接入 |
| 7.1（Windows 本地通过） | 让桌面主聊天区通过引擎订阅查看独立宿主中的会话 | 在引擎常驻时打开和关闭主聊天区，核对流式消息、审批和队列，确认宿主和 Worker 持续运行 |
| 7.2（Windows 本地通过） | 让连接常驻引擎的主聊天区通过宿主创建会话、发送附件和搜索历史 | 从空工作区开始，核对附件和消息的投递次数、搜索结果、切换会话后的订阅与关窗后队列推进 |
| 7.3（Windows 本地通过） | 主聊天区通过宿主读取并修改会话模型、思考强度和速度 | 核对客户端和 CLI 双向同步、忙碌禁用、拒绝后保留实际值，以及桌面接管后客户端重连 |
| 7.4（Windows 本地通过） | 主聊天区通过宿主将待发消息移到队首或插入当前轮 | 两种宿主按消息 ID 验证队列顺序、过期轮次、拒绝后的独立回执与取消权限，以及并发插话只投递一次 |
| 7.5（Windows 本地通过） | 主聊天区通过宿主归档和恢复会话 | 两种宿主验证归档与恢复后的侧栏、选中项、草稿及附件归属，核对跨端刷新、审批阻止和恢复后的清理警告 |
| 7.6（Windows 本地通过） | 手机端按引擎返回的插话能力和轮次操作队列 | 运行时不支持插话或等待审批、回答时隐藏入口。跨轮提交被拒后保留原队列，并发操作只投递一次 |
| 7.7（Windows 本地通过） | 跨端未读同步 | list、show 和 watch 同步 unread，前台可见的主聊天区标记已读，多个订阅者收到同一结果 |
| 7.8（Windows 本地通过） | 会话管理和回执 | 主聊天区可复制 ID、确认删除，归档失败显示原因，恢复成功后的清理警告送达移动端 |
| 8.1（Windows 本地通过） | 工作区和项目 | 连接客户端添加项目、新建工作区和改名。独立宿主支持工作区管理、Git 和项目脚本管理 |
| 8.2（Windows 本地通过） | 群聊、Bot 和回传 | 两种宿主共用成员创建与变更检查，终端用户可确认成员审批。待发通知失败后可重试 |
| 8.3（Windows 本地通过） | 调度管理和通知 | 任务保存、启停、手动触发和执行回执由引擎处理，记录补写成功后只通知一次 |
| 8.4（Windows 本地通过） | 会话默认值和供应商 | 独立宿主查询本地安装、模型，启停供应商，保存新会话默认值并保留桌面设置 |
| 9.1（Windows 本地通过） | 命令、快照和错误 | catalog 声明宿主能力，CLI 与 MCP 提供错误码，手机端按错误码处理 |
| 9.2（Windows 本地通过） | 订阅与重连 | 交接后连接客户端自动重订阅，恢复会话和配置，重复写入由调用方核对回执 |
| 9.3（Windows 本地通过） | 独立客户端示例 | Python 只读客户端可显示完整快照，断线重连，归档后退出 |
| 10.1（Windows 本地通过） | 依赖边界与去重 | 工作区后端、脚本与 Git 操作移入 yi-engine，单独构建引擎并验证依赖树 |
| 10.2（本地通过，跨平台由 CI 验证） | 集成验收 | Windows 双宿主、双程序发行构建和本地更新，Linux 会话测试，macOS 引擎测试与 CLI、MCP 冒烟，多读端持续验收 |
| 11.1（Windows 多进程与手机 Web 通过） | 多台电脑与手机共用可自托管的 WSS 中继和主机引擎 | 一次性配对、角色与工作区授权、撤销、原窗口切换机器、草稿隔离、附件与已读同步、断线只读、按游标补齐订阅及写入投递次数 |
| 11.2（Windows 多进程通过） | CLI 和 MCP 跨机派单 | 校验目标主机与工具组权限，验证智能体、Bot、回执和计划调度，执行前重新检查 Bot 挂载 |

## 前端与引擎边界

[会话引擎](crates/session/src/lib.rs) 管理消息投递、轮次状态、审批与提问、回执、持久化队列及协作通知。Worker 通过异步字节流收发命令并回放历史，宿主负责建立连接。[接入说明](README.md#接入会话引擎)

[调度引擎](crates/session/src/schedule.rs) 决定下次唤醒时间，按触发顺序保存待执行项。[目标分发](crates/session/src/schedule/dispatch.rs) 根据宿主提供的工作区和会话信息，决定创建、复用、配置或投递。消息队列在写入消息时保存回执，群聊用执行 ID 标记轮次。调度记录写入成功后再清理消息回执。

[无窗口宿主](crates/engine/src/headless.rs) 在 Tokio 中串行处理 CLI、MCP 和 Worker 事件，与桌面共用[命令规则](crates/engine/src/session_commands.rs)和[配置解析](crates/engine/src/session_config.rs)。同一数据目录由一个宿主持有。切换宿主时通过 Worker 历史恢复回执和进行中的轮次。[运行示例](README.md#无窗口运行会话与定时任务)

手动常驻和 CLI 自动唤醒共用同一套无窗口宿主。宿主通过持久化队列完成协助回传、批次汇总和归档。两端共用 [Bot 与记忆命令](crates/engine/src/bot_commands.rs)、[消息读取](crates/engine/src/session_messages.rs)、[群聊历史](crates/engine/src/group_history.rs)和[调度命令](crates/engine/src/schedule_commands.rs)。

[主聊天客户端](src/ui/session_view/connected.rs)、[单会话窗口](src/ui/session_view.rs) 和外部前端通过同一个 [IPC 订阅接口](crates/engine/src/cli.rs) 连接桌面或无窗口宿主。宿主读取当前轮次、审批、最近消息与待发队列，由 [yi-session](crates/session/src/watch.rs) 合并同一会话的更新。客户端关闭后宿主持有 Worker 并继续推进队列。

[主聊天区](src/ui/acp_chat.rs) 和无窗口宿主都把 Worker 连接交给 `yi-session` 管理。两端使用 `Session::send` 投递命令，通过 [Session::apply](crates/session/src/worker/turn.rs) 恢复消息 ID、处理审批和提问、结算插话与轮次回执。桌面直接借用当前轮的聊天记录，无窗口宿主用 `Turn` 收集文本。回放已完成的轮次时，外部仍看到连接中，历史审批和问题不会重新弹出。

[附件导入](crates/engine/src/attachment.rs)供桌面草稿和 CLI 共用。命令在调用端读取源文件，宿主将附件和消息一起写入队列。[表单校验](crates/session/src/question/submit.rs)由引擎执行，独立窗口与主工作台复用问题卡片。无窗口宿主在连接就绪前[合并历史分片](crates/engine/src/headless/session/history.rs)，就绪后将当前回复接入[消息搜索](crates/engine/src/session_messages.rs)。[本地前端接入示例](README.md#从本地前端发送附件处理请求和搜索历史)

[调度运行时](crates/session/src/schedule/runtime.rs)在 Worker 回放期间先保存到期项，接管完成后恢复队首、分发任务、写入执行记录并清理回执。桌面通过 [GPUI 适配器](src/ui/schedules/runtime.rs)唤醒计时器、提交工作区命令和显示通知，[无窗口宿主](crates/engine/src/headless/schedules.rs)直接调用存储和会话连接。两端都实现 `ScheduleHost`。

[群聊执行](crates/engine/src/group_history/execution.rs)按轮次 ID 核对成员状态，先写入历史再派发或确认结果。[协作回传](crates/engine/src/collaboration.rs)在接回 Worker 后核对消息回执，[助手归档](crates/engine/src/session_archive.rs)统一检查未完成任务、待发队列和草稿，并保存可供查询的消息与回复。

双向交接验收使用 `--schedule-handoff`。桌面自动触发会话并派发普通助手和 Bot，无窗口宿主接回后收齐批次并自动触发群聊，再交回桌面完成顺序讨论。脚本检查 Worker 对应的模拟 ACP 进程、执行 ID、成员发言顺序、汇总次数和助手归档结果。

[yi-engine](crates/engine/Cargo.toml) 独立生成 `yi`，提供 `serve`、CLI、MCP 和会话 Worker。[桌面程序](src/main.rs) 负责 GPUI、终端 Worker 和独立观察窗口。Windows 按源程序分别保留会话与终端的 Worker 副本。`yi-code --connect [会话ID]` 和从标题栏切换机器都使用同一个 `Workspace` 渲染项目树、会话标签、消息和输入框。客户端用 `call_connected` 发命令，用 `watch_connected` 接收快照，切换会话时释放旧订阅。新建、[发送附件](src/ui/acp_chat/connected.rs)和[检索历史](src/ui/session_view/history.rs)分别调用 `session new`、`session send` 和 `session read`。常驻引擎持有 Store、队列及 Worker。直接启动完整工作台时由桌面接管数据目录。

[配置菜单](src/ui/session_view/config.rs) 根据 `session watch` 的 `config_revision` 按需调用 `session show`，只在宿主允许修改时通过 `session config` 回写。版本号在宿主进程内有效。重连时重新读取当前会话的选项，流式消息共用已读取的目录。

[引擎目录](crates/engine/src/cli/desktop.rs) 将 `catalog` 和 `session list --archived` 的结果映射为工作台使用的 `View` 和 `Library`。[工作台侧栏](src/ui/navigation.rs) 通过 `session archive` 和 `session restore` 操作选中的会话。客户端检查本地草稿，宿主核对待办和队列。归档成功以回执中的会话 ID 为准。

[工作区后端](crates/engine/src/workspace.rs)在引擎包中管理工作目录和 Git 快照。桌面和独立宿主共用[工作区命令](crates/engine/src/workspace/commands.rs)、[脚本管理](crates/engine/src/workspace/scripts.rs)、[群成员规则](crates/engine/src/group_history/management.rs)及[调度管理](crates/engine/src/schedule_commands.rs)。桌面负责窗口、剪贴板、终端交互、供应商登录与安装确认。前端可通过 [catalog 和订阅协议](README.md#独立客户端和宿主能力)识别当前宿主支持的操作。

## 多机同步与云中继

桌面与 CLI 通过 `yi_engine::cli::Client` 按已配对主机的稳定 ID 或无冲突名称选定目标。电脑和手机凭 120 秒的一次性链接或二维码配对。主机与客户端通过 `Noise_IK_25519_ChaChaPoly_BLAKE2s` 建立端到端加密通道。主机按设备公钥执行角色、工作区与撤销检查。每个数据目录由在线的单写引擎持有 Store、队列和 Worker。[连接实现](crates/engine/src/cli/cloud.rs) · [操作步骤](README.md#多机同步)

标题栏按主机 ID 切换机器，原窗口只显示当前机器的项目和会话。切走时释放目录和会话订阅，每台电脑分别保留选中项和草稿。客户端按主机持久化有界快照，断线时先切换到只读，重连后通过订阅按游标补齐增量。消息、审批与队列沿用 `session watch`。回执丢失时由调用方查询主机确认投递结果，避免重复写入。[机器切换](src/ui/machines.rs) · [快照缓存](crates/engine/src/cli/cloud/cache.rs) · [订阅协议](crates/session/src/watch.rs)

Node.js 24 单实例在内存中按主机公钥维护出站 WSS 注册，转发加密帧，并同源提供 NSH Web 静态文件。仅共享主机读取 `relay.json`，以部署令牌连接 `/v2/host` 和 `/v2/channel`。云端配置令牌摘要，电脑和手机使用 `/v2/client` 配对及连接，无需部署令牌。新旧协议互斥，升级后重新配对。[中继实现](cloud/server.mjs) · [部署说明](cloud/README.md)

跨机派单通过 `fleet` 工具组接入。客户端逐次检查目标主机的派单开关和本机会话的挂载权限。托管会话按稳定主机 ID 选择目标。主机核对操作范围和实际目标，调度器在执行与恢复跨机计划时再次检查 Bot 的工具组。回执中的主机、会话和消息 ID 共同定位执行结果。[派单规则](crates/engine/src/cli/fleet.rs) · [调度分发](crates/session/src/schedule/dispatch.rs)

## 本地复验

在仓库根目录执行以下命令。定时任务测试在临时数据目录内模拟写入失败，会话测试使用本地事件回放。

```powershell
cargo test --locked -p yi-session
cargo test --locked -p yi-code --bin yi-code -- schedule replay_cancellation failed_or_cancelled_turn network_interrupted_end_turn
cargo tree --locked -p yi-engine
cargo build --locked -p yi-engine --bin yi --features acp-smoke
python .\scripts\cli-smoke.py --app .\target\debug\yi.exe --headless
python .\scripts\mcp-smoke.py --app .\target\debug\yi.exe --headless
python -B -X utf8 scripts/engine-soak.py --yi target/debug/yi.exe --seconds 90 --clients 4
cargo build --locked --features acp-smoke --bins
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --schedule
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --schedule-handoff
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --handoff
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --watch
python .\scripts\mcp-smoke.py --app .\target\debug\yi-code.exe
cargo build --locked --bins
cargo build --locked --release --bins
```

[持续集成](.github/workflows/ci.yml) 在面向 `main` 的拉取请求和推送到 `main` 时运行。Linux 单独测试会话引擎，macOS 测试独立引擎及 CLI、MCP，Windows 先核对独立引擎依赖并单独验收 CLI 和 MCP，再验证整个 Rust 工作区。手机侧运行 Web 宿主与 NSH 测试并构建静态文件，云中继独立运行 Node.js 测试。Rust 1.100.1 和 Node.js 24 分别使用 `Cargo.lock` 和各自的 `package-lock.json` 锁定依赖。

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=2

npm ci --prefix mobile
node --test mobile/src/host.test.mjs
npm ci --prefix cloud
npm test --prefix cloud
```

安装 Native Shell 0.9.0 后，在 `mobile/` 运行 `nsh test` 和 `nsh package --target web -o .nsh/out/cloud`。
