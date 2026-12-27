# yi-code

Windows x64 本地开发工作台，使用 Rust 2024 和 GPUI/gpui-kit。每个项目可创建多个工作区，会话在所属工作区的目录中运行。Git 工作区可绑定独立工作树。Codex、Antigravity、OpenCode 和 CodeBuddy 通过本机子进程运行，侧栏通过 Windows ConPTY 运行 PowerShell。

在 **设置 → 移动端** 生成配对二维码、查看授权范围和撤销授权。手机通过 HTTPS 配对后，可按项目搜索和切换工作区，查看会话、发送消息，新建会话时可选择智能体、模型、思考强度和速度。Android、iOS 和鸿蒙共用 NSH 界面。[移动端连接与构建](mobile/README.md)

## 启动

从[官网下载区](https://yicode.dev/#release)下载 `yi-code-Setup-<版本>.exe`，免管理员权限安装到 `%LOCALAPPDATA%\Programs\yi-code` 后，可从开始菜单、桌面快捷方式启动工作台，并在任意终端直接执行 `yi` 命令。开发工作区也可在 PowerShell 直接运行构建产物：

```powershell
& 'D:\code\yi-code\target\release\yi-code.exe'
```

运行环境需要支持 ConPTY 的 Windows 10 1809 或更新版本。侧栏终端使用系统自带的 Windows PowerShell。Git 项目需要在 PATH 中提供 `git.exe`。Codex 支持 PATH 中的 `codex.exe`，以及 Windows npm 安装的 `codex.cmd`、官方 JS 入口和 `node.exe`。实测 Codex CLI 0.174.0。登录、信任目录和审批沿用 Codex 自身设置。

在 **设置 → 供应商** 查看安装状态、启用供应商并登录。Codex、OpenCode 和 CodeBuddy 的一键安装需要 npm，对应的包名为 `@openai/codex`、`@opencode/cli` 和 `@tencent-ai/codebuddy-code`。OpenCode 使用 `opencode acp`，通过 `opencode auth login` 配置模型源。CodeBuddy 使用 `codebuddy --acp`，在官方交互窗口中完成登录。Antigravity 的安装和认证步骤见下文。

## 命令行控制

先启动桌面工作台或运行 `yi serve`。在 Windows 上，`yi.exe` 通过本机命名管道连接同一数据目录的宿主。若应用使用了自定义数据目录，可以传入 `--data-dir` 或设置 `YI_CODE_DATA_DIR`。直接执行 `yi.exe --help` 可查看所有命令，`--json` 输出结构化回执。

```powershell
.\yi.exe workspace list --json
.\yi.exe session list --workspace $workspaceId --json
.\yi.exe session new $workspaceId --agent codex --name '复核' --text '复核当前改动' --json
$sent = (.\yi.exe session send $sessionId --file .\交接说明.md --json | ConvertFrom-Json).result
.\yi.exe session wait $sent.session_id $sent.message_id --timeout 120 --json
.\yi.exe session read $sessionId --limit 10 --json
.\yi.exe bot list --json
$botId = (.\yi.exe bot save --name '摘要' --agent codex --text '整理项目进度' --json | ConvertFrom-Json).result.bot_id
.\yi.exe bot run $workspaceId $botId --json
```

按 **Ctrl+4** 或执行 `yi panel open side-chat` 打开右侧 **协作** 面板。默认查看 **当前会话** 发起的任务，切换到 **全部** 可按发起会话查看各组任务，普通终端通过 `session new` 和 `bot run` 创建的会话列在 **独立会话** 下。待审批和待回答的会话优先显示。点击任务可阅读、回复或处理审批，点击 **返回发起会话** 回到原对话。在 **已归档** 中可恢复协作会话。

智能体内部调用的 **原生子代理** 在消息中显示为卡片。卡片展示任务、模型和最近一次上报的状态，收到结果后显示摘要。悬停可查看全文，展开可查看操作记录。用户指定智能体、模型、Bot 或要求异步、多线程分工时，内置协作技能引导智能体通过工作台派发，默认登记结果回传。单项任务和批次都在聊天记录中显示为 **协助会话** 卡片。卡片实时显示模型、状态和进度，回传后在原位显示摘要，展开可逐项查看和复制回传内容。

`--activate` 可直接打开新建的会话。`session list --side-chat` 筛选协作会话，可加 `--workspace <工作区ID>` 限定工作区，加 `--archived` 包含已归档的协作会话。`session show` 中的 `side_chat` 标记会随会话保存。

会话和 Bot 默认后台运行。目标会话忙时，`session send` 把消息加入已有待发队列。返回 `queued` 表示已保存待发消息，`submitted` 表示应用已交给运行时。通过 `session show` 和 `session read` 查看后续状态与结果。历史尚未加载时，可先执行 `session connect`。先前暂停的队列可以用 `session resume` 继续。

`session new`、`bot run` 和对应 MCP 工具的回执会返回 `side_chat` 和 `helper_for`。后者是直接发起协助的父会话 ID，普通会话为 `null`。`yi session list --parent <会话ID> --archived` 精确查找该会话发起的协助，可叠加 `--workspace` 和 `--side-chat`。MCP 的 `yi_session_list` 使用 `parent` 参数。

`session list` 和 `session show` 都会返回待发消息数 `queue_count`、待审批数 `pending_approvals`、待回答数 `pending_questions`、是否有文字或附件草稿 `has_draft` 以及最近活跃时间 `updated_at`（RFC3339）。`session list --since <时间>`（如 `7d`、`24h`、`2026-12-14` 或 RFC3339）筛选该时间之后活跃的会话并按活跃时间倒序排列；`session read` 支持直接读取离线会话的本地磁盘缓存，也支持 `--since` 按消息时间筛选。`draft` 表示尚未正式创建的临时会话。

后台协助会话在最后一轮成功且队列清空后自动归档。正在查看时会等你切走，有草稿、待审批、待回答或本轮失败、取消时会保留会话。界面、普通终端和 `--activate` 创建的会话均由你手动归档。执行 `yi session archive <ID1> [ID2 ...]` 可一次归档多个会话。回执 `archived` 列出实际归档的会话 ID，`skipped` 逐项给出跳过的 `id` 和 `reason`，包括运行中、有待办、重复或找不到的会话。

自动或手动归档有结果的协助会话时，工作台会保留 `helper_for`，把消息回执和最近 100 条文本消息保存到 `data\library\helper-results`。自动保存失败后会延时重试。重启后仍可使用原 ID 执行 `session wait` 和 `session read`。使用 `session restore <ID>` 恢复后，该会话转为普通会话。恢复或删除时会清理这份协助结果。若恢复已成功但清理失败，恢复回执会同时返回 `applied: true` 和 `warning`。

`session wait` 等待指定消息所在的一轮回复，默认最多等待 300 秒。`--timeout 0` 只查询一次。完成时返回 `state: "completed"` 和按顺序排列的 `replies`，回复总长超过 25,000 个字符时标记 `truncated`。失败或取消分别返回 `failed` 或 `cancelled`，也会附上本轮已生成的回复。消息进入审批或回答环节时立即返回 `awaiting_approval` 或 `awaiting_answer`，处理后可用同一 ID 继续等待。到达等待时限时会返回最近的状态和 `timed_out: true`，目标会话照常执行。显式插话的回执含 `steered: true`，插话成功时共享原轮回复，运行时拒绝时该消息单独返回 `failed`。重启后可用原来的消息 ID 查询关窗时正在执行的轮次和待发队列。

`session new --text` 返回首条消息的 `message_id` 和 `state`，可直接用于 `session wait`。`--wait` 等待会话连接与配置完成。`--agent` 可选 `codex`、`antigravity`、`opencode`、`codebuddy` 或 `pi`。`catalog` 返回工作区、供应商和全局 Bot 总数 `global_bot_count`。`bot list`、`bot show`、`bot save`、`bot delete` 操作全局配置，`bot run` 的第一个参数指定运行工作区。

在托管会话的 PowerShell 中通过 `& $env:YI_CODE_CLI --help` 查看命令，通过 `& $env:YI_CODE_CLI whoami --json` 查看当前会话及工作区 ID。从会话发出的交接消息会附上来源会话。待审批操作由用户确认。普通终端可管理供应商、设置新会话默认权限、删除记录和确认 Git 提交。

Antigravity 聊天使用 Google 官方 Windows CLI。按官方下载页安装到默认位置 `%LOCALAPPDATA%\agy\bin\agy.exe`。yi-code 通过 Windows 的 LocalAppData 已知文件夹定位文件，验证 Authenticode 信任链和 Google LLC 发布者。签名校验失败时，界面显示错误及安装地址。登录、条款、模型可用性、权限规则和配额均由官方运行时处理。[Google 官方下载](https://antigravity.google/download) · [Antigravity 附加服务条款第 6 条](https://antigravity.google/terms/) · [官方 FAQ](https://antigravity.google/docs/faq/)

### 异步跨会话协作

在 yi-code 托管的独立会话里，给 `session new` 的首条任务、`session send` 或 `bot run` 加 `--notify`。工作台按调用者身份和原消息 ID 登记。检查回执里的 `notify_registered` 为 `true` 后，发起会话就可以结束当前轮次，用户可以继续聊天。普通调用返回 `notify_registered: false`。

协作会话默认只能完成分给自己的任务。用户明确要求多层分工时，由发起会话在 `session new` 或 `bot run` 时加 `--allow-delegation`，对应 MCP 参数为 `allow_delegation: true`。该授权只允许这个新会话继续创建会话。结果汇总轮次禁止再次创建协作会话。

```powershell
& $env:YI_CODE_CLI session new $env:YI_CODE_WORKSPACE_ID --agent codex --text '核对构建结果' --notify --json
& $env:YI_CODE_CLI session send $target --text '复核上次的变更' --notify --json
```

多任务只需一次汇总时，用 `--batch` 指定同一批次名。它会自动登记回传。等每次派发都收到成功回执后，执行一次 `batch-close` 结束登记。派发失败可以重试，或只汇总已登记的任务。先完成的结果会保留到收批。收批后可以立即复用名称，新一批有独立的 `notification_id`。不同发起会话的同名批次各自独立。

```powershell
& $env:YI_CODE_CLI session new $env:YI_CODE_WORKSPACE_ID --agent codex --text '检查实现' --batch review --json
& $env:YI_CODE_CLI session send $target --text '运行回归测试' --batch review --json
& $env:YI_CODE_CLI session batch-close review --json
```

MCP 单条派发可调用 `yi_session_send` 并传入 `{"id":"目标会话ID","text":"复核变更","notify":true}`。批量派发时，给 `yi_session_create`、`yi_session_send` 或 `yi_bot_run` 传入 `batch`，最后调用 `yi_session_batch_close` 并传入 `{"batch":"review"}`。收批回执包含登记数 `task_count` 和本次汇总的 `notification_id`。

任务完成、失败或取消后，工作台将 `yi.session.result` 事件放入发起会话的待发队列。每条结果包含目标 `session_id`、原 `message_id`、`state` 和 `summary`，可用原 ID 查询可用的完整回执。批次等待所有任务进入终态再投递一次。审批和追问仍由用户处理。汇总轮次只负责报告结果，工作台会拒绝该轮再次登记回传。

发起会话空闲时自动开始新一轮，忙碌时依序排队。关闭标签或归档后保留通知，重新打开或手动恢复时继续投递。删除发起会话会终止它的回调。关窗期间的结果在后台控制器或工作台接回后处理。

## 无窗口运行会话与定时任务

`yi serve` 使用 Tokio 处理本机命令和 Worker 事件。Windows 上只需部署 `yi.exe`，会话、定时任务、CLI 和 MCP 都由这个程序提供。宿主独占指定的数据目录，首次运行可直接创建项目和工作区。直接启动完整工作台时，同一目录的宿主交出运行中和空闲的会话并退出。要让引擎持续运行，请用 `yi-code --connect` 打开主聊天区。

从源码单独构建引擎时，在仓库根目录运行以下命令。`yi-engine` 的依赖树独立于 GPUI 和桌面渲染库。

```powershell
cargo build --locked --release -p yi-engine --bin yi
cargo tree --locked -p yi-engine
```

在 `yi.exe` 所在目录执行以下示例。示例使用内置的 `scratch` 工作区和已登录的 Codex。

```powershell
$env:YI_CODE_DATA_DIR = Join-Path $env:LOCALAPPDATA 'yi-code-headless'
$process = Start-Process .\yi.exe -ArgumentList 'serve' -WindowStyle Hidden -PassThru
$deadline = (Get-Date).AddSeconds(15)
do {
    if ($process.HasExited -or (Get-Date) -gt $deadline) { throw '无窗口宿主启动失败' }
    Start-Sleep -Milliseconds 200
    .\yi.exe workspace list --json 2>$null | Out-Null
} until ($LASTEXITCODE -eq 0)
$first = (.\yi.exe session new scratch --agent codex --text '回复收到' --json | ConvertFrom-Json).result
.\yi.exe session wait $first.session_id $first.message_id --timeout 120 --json
$next = (.\yi.exe session send $first.session_id --text '上一条消息是什么' --json | ConvertFrom-Json).result
.\yi.exe session wait $next.session_id $next.message_id --timeout 120 --json
```

其他前端可调用 `yi --json`，通过 `session_id` 和 `message_id` 查询消息进度，通过 `group_id` 和 `round_id` 查询群聊轮次。托管 MCP 和 CLI 共用会话、协助回传、批次汇总、Bot、记忆、群聊和定时任务。协助会话自动归档后仍可用原 ID 执行 `session wait` 和 `session read`。普通会话的审批和提问可在工作台、独立窗口或普通终端中处理。

桌面退出后，CLI 可以按需唤醒引擎接回后台会话。需要按时触发定时任务时，请保持桌面或 `yi serve` 运行。使用同一数据目录的桌面接管后，可在原终端通过 `yi status --json` 查看 `background` 变为 `false`。

### 在多个前端查看同一会话

右键会话标签或打开协作会话的更多操作，选择 **在独立窗口查看**。独立窗口通过本地 IPC 订阅当前宿主，可查看流式回复、确认或拒绝审批、填写或跳过表单、取消当前轮、移除待发消息或恢复队列。关闭独立窗口后，宿主继续执行当前轮并处理队列。

用 `yi-code --connect` 打开主聊天区，默认选中最近活跃的会话。也可以指定 `yi session list` 返回的会话 ID。侧栏按工作区显示未归档会话，最近活动的排在前面。点击 **刷新** 更新工作区、智能体和会话列表。

- **工作区** 打开侧栏顶部的工作区菜单，选择目录添加项目，在已有项目下创建工作区，或重命名当前工作区。工作区提交成功后从宿主重新读取列表。
- **未读与重连** 前台窗口每 5 秒刷新侧栏，当前会话可见时自动标记已读。宿主切换时客户端按 1、2、4、8 秒的间隔重连，随后每 8 秒重试。重连后重新读取配置和当前快照。
- **新建会话** 在侧栏顶部选择项目和工作区。首次使用可直接在“对话”工作区新建。只有一个可用智能体时直接创建，有多个时从菜单选择。创建后客户端自动订阅新会话。
- **归档与恢复** 点击选中会话右侧的归档图标，归档后自动选中当前工作区最近活跃的另一条会话。点击 **已归档** 查看当前工作区的归档列表，点击 **恢复** 会打开原会话。审批、排队等状态阻止归档时，侧栏显示原因。
- **跨端草稿** 当前窗口有文字草稿或附件时，先发送或清空再归档。其他前端归档了正在编辑的会话时，点击 **刷新** 会将文字和附件路径暂存在本窗口。恢复并选中原会话后可以继续编辑。
- **模型、思考强度和速度** 在输入框下方显示智能体提供的选项。会话空闲时可切换。其他前端或 CLI 改动后，菜单会自动更新。切换失败时显示错误和实际生效的选项。
- **添加附件** 可多选文件和图片，单独发送或配上正文。切换工作区或会话时，窗口按会话分别保存文字和附件路径。发送时读取源文件，失败后可移除附件或恢复文件再重试。关窗后丢弃未发送的草稿。
- **搜索历史** 输入关键词后按回车或点击 **搜索**，查看当前会话最近 20 条匹配的消息片段。搜索范围覆盖宿主可读取的历史，包括已移出实时快照的消息。离线会话可点击 **加载会话历史**。

主聊天区也支持查看流式回复、审批、回答问题、取消当前轮和管理队列。普通待发消息可 **移到队首**。智能体支持插话且当前轮允许时，点击 **插入当前轮** 即可把选中消息发给正在回复的智能体。轮次已切换或提交失败时，消息仍在队列中。若智能体收到请求后拒绝插话，界面显示“插话未确认”，原轮继续，系统不会自动重发这条消息。

主聊天区、独立窗口和 `session watch` 都连接同一数据目录中正在运行的宿主。使用自定义目录时，在启动桌面客户端的终端中设置 `$env:YI_CODE_DATA_DIR`。关闭客户端后，`yi serve` 继续处理会话和队列。

```powershell
$id = 'chat-实际会话ID'
Start-Process .\yi-code.exe -ArgumentList '--connect', $id
Start-Process .\yi-code.exe -ArgumentList '--watch-session', $id
.\yi.exe session watch $id --json
```

其他前端可逐行解析标准输出的 UTF-8 JSON。首行立即返回当前快照，后续每次用 `result` 替换旧快照。宿主按 50 毫秒合并更新，慢客户端收到最新状态。`ok` 为 `false` 时读取 `error`。宿主退出或交接后，连接会断开，可在新宿主就绪后重新订阅。

- `session_id`、`name`、`agent`、`status` 和 `error` 描述会话。`active_messages` 是当前轮的消息 ID 列表。使用 `yi session cancel <会话ID> --message <消息ID>` 可避免误取消已经开始的下一轮。
- `config_revision` 标识当前模型、思考强度和速度的选项与取值。首次订阅、重新连接或版本变化时，若版本为零就清空选项，否则从 `yi session show <会话ID> --json` 的 `result.config` 读取。
- 按 `category` 区分 `model`、`thought_level` 和 `speed`，按 `current` 匹配 `options` 中的 `value` 并显示 `label`。仅在 `configurable` 为真时允许提交 `yi session config <会话ID> <key>=<value>`。
- `messages` 包含最近 20 条已加载的用户与助手消息。每条保留末尾最多 24 KiB 的完整 UTF-8 字符，`truncated` 表示前文已截去。
- `approvals` 提供审批请求 ID、工具调用和选项。`queue` 按待发顺序提供消息 ID、文本预览、通知标记和附件数。完整队列可用 `session queue` 读取。
- 用 `yi session move-to-front <会话ID> <消息ID>` 移到队首。仅在 `can_steer` 为真时显示插话操作。用同一快照中的 `queue` 消息 ID 和 `active_turn_id` 调用 `yi session steer <会话ID> <消息ID> --turn <首条消息ID>`。宿主在出队前核对轮次。`accepted` 表示宿主已提交请求，最终结果用原消息 ID 查询 `session wait`。
- `questions` 按提问顺序提供 `id`、`source`、`message` 和 `fields`。每个字段有标识、标签、说明、必填标记和类型。标为 `secret` 的文本及自定义选项会清空默认值。连接中的客户端可在 `session show` 读取相同的审批和提问列表。

移动端网关复用同一订阅通道。`yi session watch <会话ID> --history --json` 返回已加载的最近 60 条消息，截断和时间规则与 `session read --limit 60` 一致。`yi session watch-list --json` 订阅目录与状态徽章变化，加 `--workspace <工作区ID>` 订阅该区会话列表，再加 `--archived` 只关注归档列表。每行的 `result.revision` 仅用于判断当前范围是否变化。先订阅再读取对应列表，宿主交接后重新订阅。

### 独立客户端和宿主能力

先启动 `yi serve`。其他本地前端可调用 `yi --json`，或在 Rust 中使用 `yi_engine::cli::call_connected` 和 `watch_connected`。外部客户端使用自己的数据目录参数连接宿主，宿主统一写入会话、工作区和队列。以下示例在仓库根目录运行，使用与宿主相同的 `$dataDir` 和已有会话 ID。

```powershell
$catalog = (.\target\release\yi.exe --data-dir $dataDir --json catalog | ConvertFrom-Json).result
$catalog.capabilities
python -B scripts/session-client.py --yi .\target\release\yi.exe --data-dir $dataDir $id
```

[Python 客户端](scripts/session-client.py)只使用标准库。它在断线后重新订阅，跳过相同快照，按 Ctrl+C 退出。用 `session list`、`session show` 或 `session watch` 读取 `unread`、`can_steer` 和 `active_turn_id`。当前会话展示给用户后可调用 `session mark-read <会话ID>`，其他订阅者会收到更新。

| 操作 | 独立宿主接口 |
| --- | --- |
| 项目、工作区 | `project list/add` 和 `workspace list/show/create/select/edit/delete`。删除要加 `--confirm` |
| Git 与脚本 | `git status/diff/stage/unstage/review/commit`，`script list/show/add/update/delete` |
| 群成员审批 | 先通过 `group member show` 查看请求。终端用户核对后用 `group member approve <群ID> <成员> <请求ID> <选项ID> --confirm` |
| 供应商 | `provider list` 查询本地安装和版本。用 `provider models` 查询已连接会话的选项，`--refresh` 可重新探测 Codex。终端用户可执行 `provider enable/disable` |
| 会话默认值 | `settings get` 返回 `chat_defaults`，`settings set` 支持 `default_models`、`default_thought_level`、`default_full_access`。默认权限由终端用户设置 |

`catalog.capabilities` 中的 `session_open`、`terminal`、`provider_manage`、`appearance_settings` 随当前宿主变化。打开窗口、运行终端脚本、安装或登录供应商、调整外观需要桌面宿主。接管后重新读取目录。

命令失败时，CLI 的 JSON 和 MCP 工具错误提供 `code` 与 `error`。遇到 `stale_turn` 或 `conflict` 重新读取会话和队列。遇到 `history_not_loaded` 先连接会话，`history_loading` 等待历史回放。遇到 `session_not_found` 或 `workspace_not_found` 刷新列表。权限、宿主能力及供应商错误分别为 `forbidden`、`unsupported` 和 `provider_unavailable`。连接中断或超时后先查回执，再决定是否重新提交。已生效操作可能附带 `warning`，应展示警告并刷新状态。

### 从本地前端发送附件、处理请求和搜索历史

`session new` 和 `session send` 支持重复指定 `--attach`，可单独发送附件，也可搭配 `--text` 或 `--file` 发送正文。相对路径从调用目录解析。普通文件复制到当前数据目录的 `attachments` 后以链接发送，图片按比例缩放至最长边 2048 像素以内并内嵌为 PNG。每条消息最多 8 个附件，每个源文件最多 20 MiB，包含图片编码的整条 IPC 请求上限为 16 MiB。

```powershell
.\yi.exe session send $id --text '请核对变更' --attach .\截图.png --attach .\说明.md --json
.\yi.exe session show $id --json
.\yi.exe session read $id --search '变更' --limit 10 --json
```

普通终端和本地用户界面可按请求 ID 提交操作。前端先展示请求详情和选项，用户选定后再发送命令。托管会话无权代答或审批。宿主接受操作后返回 `accepted` 和 `request_id`，重复或过期请求会报错。原消息可继续用 `session wait` 查询。

| 操作 | 命令 |
| --- | --- |
| 提交审批选项 | `yi session approve <会话ID> <审批ID> <optionId> --confirm` |
| 回答队首问题 | `yi session answer <会话ID> <问题ID> --file <答案.json>`，使用 `--file -` 可从标准输入读取 |
| 跳过或取消提问 | `yi session answer <会话ID> <问题ID> --decline` 或 `--cancel` |

答案使用 UTF-8 JSON 对象，例如 `{"channel":"stable","jobs":3,"targets":["Windows","Linux"],"report":false}`。键为字段 ID，单选填选项的 `value`，多选填值数组。数字和开关使用 JSON 数字与布尔值。自定义答案使用 `other.field_id`，缺省时使用原字段 ID。可选字段可以省略。校验失败后可用原问题 ID 更正。

`session read --search` 和 MCP 的 `yi_session_read` 参数 `search` 在正文中按字面子串匹配，忽略大小写并去除关键词两端的空白。可结合 `--since` 筛选，按时间顺序返回最近的匹配消息，最多 100 条。长消息截取包含命中位置的片段。无窗口宿主保留最近 100 条和 16 MiB 历史预算内的更早记录。离线查询使用本地缓存或已保存的协助结果。恢复连接时，等 `status` 离开 `connecting` 后再检索，正在生成的回复也可搜索。

## 关窗后继续工作

关闭窗口后，普通会话、Bot 和群聊成员已开始的轮次由独立进程继续执行。下次启动时使用同一个数据目录，工作台会自动接回这些会话，包括已生成的内容、工具调用、待审批操作和提问。修改界面时可以关窗、重新构建 `yi-code.exe` 和 `yi.exe`，然后启动新版本。

关窗后，只要该数据目录中还有后台会话，执行 `yi status`、`session`、`group`、`bot`、`memory`、`schedule` 或 `catalog` 命令就会按需启动后台控制器。`yi.exe` 会使用原来的 `YI_CODE_DATA_DIR` 或 `--data-dir` 接回会话。`status` 的 `background` 为 `true` 表示由后台控制器响应。可以继续查询、发消息、管理队列、等待结果和取消任务。直接启动完整工作台后，工作台自动接管。全部会话空闲且最近 60 秒没有 CLI 调用时，控制器会退出。

关窗时已经开始的轮次会继续运行。待发队列和群聊后续轮次在后台控制器或界面接回后继续调度。打开面板、切换界面、`--activate` 和群成员审批需要打开工作台窗口。强制结束后台进程、注销或重启系统会中断后台会话。

## Antigravity 原生聊天

1. 添加本地项目目录，点击项目行右侧的 **＋** 创建工作区。进入工作区后，点击聊天区顶部标签栏的 **＋** 新建会话，选择 **Antigravity**。
2. 打开会话后，yi-code 自动连接。应用在工作区目录中启动已验证的 `agy.exe acp`，通过 stdio 协商 ACP v1。需要认证时，由你在本机终端交互运行官方 `agy` 完成登录，再回到原会话重试。官方也支持手动执行 `agy acp --login`。[Google CLI ACP](https://antigravity.google/docs/cli/acp/) · [认证与模型可用范围](https://antigravity.google/docs/ide/extensions/acp/)
3. 连接后，输入框左下角显示当前模型。点击模型名可查看官方运行时为该会话提供的选项，选中后等切换完成即可发送。恢复原会话时以运行时重新报告的模型为准。点击输入框右下角的 **↵** 或按 **Enter** 发送消息，**Shift+Enter** 换行。向上翻阅记录时，收到新回复会显示“有新消息”，点击记录下方的 **↓** 可回到底部并继续跟随回复。**取消本轮** 可中断生成。切到其他会话时原会话继续，标签显示生成中或待审批。[模型选择器实景](evidence/workspace-ui/acp/model-menu.png)
4. 出现 **请求审批** 时，先核对操作、运行时提供的文件位置或命令，再选择原始选项。按钮说明该选择是单次还是持续生效。运行时已有权限规则可能直接允许或拒绝操作。打开 **Git 变更** 可核对同一工作树的实际差异并暂存、提交。yi-code 的 ACP 客户端未声明客户端文件读写或终端执行能力。
5. 归档会话会结束该 ACP 进程。再次打开已保存的会话时，运行时声明 `loadSession` 可回放原会话历史，仅声明 `sessionCapabilities.resume` 时续接原会话上下文。恢复会核对工作区目录及已保存的会话 ID。恢复失败会显示错误，可手动重试。[Google 会话说明](https://antigravity.google/docs/ide/extensions/acp/#sessions)

聊天记录会随回复流式排版，支持 Markdown 标题、列表、表格和代码块。点击代码块右上角可复制整段代码。连续工具调用归在同一组，点击组名可收起，点击具体调用可查看运行时提供的参数、输出、文件位置和逐行差异。鼠标悬浮在每轮最后一段回复时，可查看整轮用时和完成时间。支持历史回放的会话会将计时保存在本地，重开后可继续查看。

生成期间，新消息默认加入当前会话的队列。当前轮成功结束后按队列顺序发送，切换会话也会继续。点待发消息右侧的 **···** 可插入当前轮、移到队首、取回编辑或移出队列。待发消息按会话保存在 `queued-messages.json` 中。停止本轮、达到请求或 token 上限、发送失败或断线时，队列会暂停，连接可用后可点 **继续发送**。已保存会话的输入草稿按会话写入 `ui_state.json`。可在 **设置 → 通用** 选择 **Enter** 或 **Ctrl+Enter** 发送、设定思考和工具组的默认展开状态，以及启用 **Esc** 停止当前回复。

yi-code 在支持恢复时将会话 ID 和规范化工作树路径随会话保存。官方运行时管理自己的历史与登录状态。运行时发送计划更新时，聊天区会显示任务步骤或 Markdown 计划文档。任务卡片可以收起或隐藏，下一次计划更新时会重新显示。[Windows ACP 验收与截图](evidence/antigravity-acp/verification.md)

## 使用与验收

浅色标题栏可拖动窗口，双击可最大化或还原。鼠标停在添加项目、新建工作区、新建会话、刷新或会话展开图标上会显示操作名称，有快捷键的操作也会显示按键。[工具栏悬浮提示](evidence/workspace-ui/acp/toolbar-hover.png)

左侧「对话」是独立的临时聊天入口。「项目」列出本地项目和各自的工作区。点击项目名展开或收起工作区列表，可同时展开多个项目。点击工作区后，该工作区的会话出现在聊天区顶部的标签栏。

1. 选择 **添加项目** 并指定本地文件夹，然后为项目创建工作区。普通目录的工作区用于会话分组。Git 项目的工作区可使用项目目录、绑定已有工作树，或从当前 HEAD 创建新工作树，进入工作区后可使用审查面板。
2. 在右侧活动栏点击 **文件**、**终端**、**协作** 或 **浏览器**（**Ctrl+5** / `yi panel open browser`）切换面板，Git 项目还可选择 **审查**。协作图标的角标显示运行中和待处理的会话总数。嵌入式浏览器基于 Windows WebView2，支持多标签页、按工作区独立记忆标签（独立对话与群聊共用全局一组）、书签与本地开发端口快捷入口、页面缩放、DevTools（**F12**）、持久化登录态、页内实时标注并一键带入会话框（**Ctrl+Shift+X**，支持元素吸附 `V` / 区域框选 `R` / 自由涂鸦 `D` / 擦除 `E` 与实时样式微调），以及从聊天链接和文件面板本地 `.html` 文件直接预览。
3. 在终端运行 `Get-Location` 可以查看当前目录。初始目录为当前工作区目录。可以在 Git 项目的终端中修改文件，再切到 **审查** 查看差异。
4. 同一工作树的会话共用右侧栏。切换会话时会保留标签、选中的审查文件、侧栏宽度和展开状态。切到其他工作树再返回，会恢复该工作树在当前窗口的布局和提交说明草稿。切换或关闭终端标签时 PowerShell 会继续运行，再次选择 **终端** 可接回原进程。输入 `exit` 后，点击 **重新打开** 可启动新的 PowerShell。
5. 在工作区的 **审查** 面板 中选择未暂存或未跟踪文件，点击 **暂存文件**。同一文件可以同时出现在 **已暂存** 和 **未暂存** 两组，分别查看将要提交的版本和后续编辑。在已暂存组点击 **取消暂存** 会保留磁盘上的内容。
6. 点击 **核对并提交**，检查当前分支、暂存树和文件清单，填写提交说明后点击 **确认提交**。提交失败时说明保留在表单中。根据 Git 提示处理后，点击 **重新核对**。成功后可在面板查看提交哈希、标题及剩余改动。
7. 右键会话标签或侧栏中的对话，可以归档、删除会话或复制已有的会话 ID。项目会话从 **会话列表 → 已归档** 恢复，独立对话从侧栏的 **已归档对话** 恢复。重启后，工作台会恢复当前工作区及其上次选中的已保存会话。删除会话会移除工作台中的会话记录并结束对应的聊天进程。工作树、Git 分支、提交和文件保存在原处，官方聊天历史由运行时管理。
8. 点击左栏 **Bot** 旁的 **＋** 新建 Bot，右键已有 Bot 选择 **人设与配置**。模型可以从列表选择或输入 ID。工作台确认模型支持标准和快速两档后显示速度选项。Bot 默认请求完全访问，实际权限以智能体支持并确认的模式为准。分叉会话继承关联的 Bot。

Bot 的专属记忆跟随 Bot 身份，跨项目和群聊共享。项目里可以在新会话中选择 Bot，也可以从 Bot 直接新建项目话题。首条消息发送前可以更换智能体，输入框下方的模型、思考程度、速度和权限只调整当前会话。更换智能体后使用对应供应商的模型列表。

群聊成员连接时应用 Bot 的默认值。成员忙时需等待任务结束再保存 Bot。保存后已有群成员在下一次连接时使用新配置。更换智能体会为群成员新建对应供应商的会话，群内公开记录和 Bot 记忆继续保留。各项选择以供应商和模型支持的选项为准。

CLI 示例为 `yi bot save --name 秘书 --agent codex --text "整理待办" --model MODEL_ID --effort high --fast true`。`bot show` 和 `bot list` 的 `defaults` 字段显示默认值。通过 `--id` 更新时会保留省略的偏好，切换智能体时需重新指定模型和速度。Bot 配置由用户在应用或普通终端中保存。`bot run` 可在指定工作区新建会话并发送任务。

### 工作台工具与技能

托管会话通过本地 stdio 连接 `yi-code` MCP。Codex 使用当前 app-server 进程的配置，Antigravity、OpenCode 和 CodeBuddy 通过 ACP 的 `mcpServers` 接收配置。`yi-code` 为工作台服务名，请给其他 MCP 服务使用独立名称。工作台从后台会话进程副本启动服务，关窗后正在执行的任务仍可使用工具。`yi mcp` 提供同一服务的独立入口，标准输出用于协议消息。涉及工作台的调用需要宿主提供会话和工作区身份。

在 **Bot → 人设与配置** 中分别选择技能和工作台工具组。默认全部启用。项目话题和群成员在下一次新建连接时采用 Bot 的选择。工具组控制模型可发现和调用的工作台 MCP 工具。智能体自身的终端、文件权限和其他 MCP 服务由各运行时管理。

| 工具组 | 可用工具 |
| --- | --- |
| 工作台 `workspace` | `yi_status`、`yi_catalog`、`yi_provider_models` |
| 会话 `session` | `yi_session_list`、`yi_session_create`、`yi_session_send`、`yi_session_batch_close`、`yi_session_read`、`yi_session_wait` |
| Bot `bot` | `yi_bot_list`、`yi_bot_run` |
| 群聊 `group` | `yi_group_list`、`yi_group_create`、`yi_group_add`、`yi_group_show`、`yi_group_read`、`yi_group_send` |
| 定时任务 `schedule` | `yi_schedule_list`、`yi_schedule_show`、`yi_schedule_save`、`yi_schedule_toggle`、`yi_schedule_run`、`yi_schedule_delete` |
| 记忆 `memory` | `yi_memory_search`、`yi_memory_write` |

工作台内置 `yi-code`（工作台操作）、`yi-orchestration`（多智能体协作）、`yi-code-review`（代码审查）、`yi-advisor`（第二意见：派一个不同智能体只做分析）、`yi-committee`（委员会会诊：两个不同智能体并行做根因分析，再比对分歧）和 `yi-handoff`（任务交接：按固定模板把上下文、失败尝试和验收标准交给新会话）。启用技能后，模型可以用 `yi_skill_list` 查询摘要，按需用 `yi_skill_read` 读取正文。支持技能扩展的 MCP 客户端可用 `skills/list`、`skills/get` 和 `resources/read`。工具返回结构化结果，列表放在 `items`，执行失败时返回 `isError`。

在普通终端中管理技能。安装来源为单个 UTF-8 Markdown 文件，或仅包含 `SKILL.md` 的目录。文件开头的 YAML 需包含 `name` 和 `description`。自装技能保存在数据目录的 `skills\<name>\SKILL.md`，通过导出文件分享。安装和导出需要使用新名称或新文件。技能目录在建立 MCP 连接时读取。

```powershell
.\yi.exe skill list --json
.\yi.exe skill read yi-orchestration --json
.\yi.exe skill install .\briefing.md
.\yi.exe skill export briefing .\shared-briefing.md
.\yi.exe bot save --name 秘书 --agent codex --text '整理今日待办' --skills 'briefing,yi-code' --tools 'workspace,memory'
.\yi.exe skill remove briefing
```

`--skills` 和 `--tools` 可填逗号分隔的名称、`all` 或 `none`。关闭所有技能后，技能读取工具也会从该 Bot 的工具列表中移除。

## 对话中的 @ 引用

在普通对话或协作会话中输入 `@` 或点击输入框下方的 **@**，选一个类别继续筛选，也可直接输入 `@关键词`。用 `↑`、`↓` 浏览，`Enter` 或 `Tab` 插入，`Esc` 收起。可连续插入多个引用，退格一次删除一个。鼠标停在引用上可核对完整内容。

| 输入示例 | 可选内容 |
| --- | --- |
| `@会话:复核` | 跨项目的普通会话、协作会话、群成员、已关闭和已归档会话，可按标题、工作区或会话 ID 搜索 |
| `@智能体:`、`@模型:`、`@Codex:gpt` | 四种智能体、它们已发现和配置的模型。可用 `@OpenCode:供应商/模型ID` 等形式手填 ID，目录外的 ID 会标注未验证 |
| `@Bot:`、`@群聊:` | 全局 Bot 和所有工作区的群聊 |
| `@项目:`、`@工作区:`、`@文件:main` | 项目和工作区，以及当前工作区索引中的文件和目录 |
| `@Git:` | 当前工作树的分支、最近提交和变更文件 |
| `@消息:`、`@记忆:` | 已加载会话中的用户和助手消息、群聊公开消息，以及全局、项目和 Bot 记忆。消息可按关键词定位，摘录最多 240 个字符 |
| `@计划:`、`@技能:` | 当前会话中的计划、任务和智能体提供的技能与命令 |

发送时，当前智能体会收到所选对象的名称和定位信息，例如会话 ID、模型 ID、文件路径或所选摘录。若要让其他会话参与、调用指定模型或读取完整记录，在正文中说明要它执行的操作。群聊输入框中的 `@` 用于点名成员。

## 群聊

左栏 **群聊** 汇集所有工作区的群，同名群会标出项目和工作区。打开群聊时，文件、终端和审查面板跟随建群时的工作区。群聊和成员页独立显示，返回工作区时保留原先选中的会话标签。

选好工作区后点击 **群聊 → ＋**，填写群名，从 **添加 Bot** 菜单选择已有 Bot。每位成员都可以设置群内昵称。通过 **主持人** 下拉框指定一位成员，默认无主持人，未点名的消息发给全员。点击群聊右上角的设置按钮可改名、增减成员、更换主持人或删除群聊。

在群聊输入框键入 `@`，继续输入昵称可筛选成员。点击成员，或用 `↑`、`↓` 选择后按 `Enter` 或 `Tab` 确认。按 `Esc` 收起列表。选中的成员会放在消息开头，可连续点名，按退格键一次删除一个点名。

| 发送方式 | 谁会回复 |
| --- | --- |
| `核对这次改动` | 指定了主持人时由主持人接收，其余群聊默认发给全员 |
| `@小甲 检查边界条件` | 仅小甲，可连续写多个 `@昵称`，昵称后留空格 |
| `@全体 独立复核` | 所有成员并行处理，每个成员按自己的队列顺序回复 |
| `@讨论 比较两种方案` | 按成员列表顺序各发言一次，后续成员能看到前面的回复 |

发出的消息会在气泡中保留点名。群内 Bot 和智能体都可以在回复开头写 `@成员名 正文`，也可以在当前轮次中用 `group send --to` 点名。回复完成后，工作台会将开头点名的任务交给对应成员。正文中间的 `@` 只作文字显示。每条用户消息中，甲可以点名乙，乙也可以回点甲，每个方向最多触发一次。

Bot 需要你确认或查看结果时，可以在回复开头写 `@我 请确认方案`，或执行 `group send <群ID> --text '@我 请确认方案'`。这类消息在群内高亮显示，群聊在后台时，左栏会标出 `@我`，打开群聊后标记消失。群消息的完成提醒仅用于 `@我`，审批和提问各自遵循通知设置。

主持人独自接收任务时，工作台会等原任务和后续点名的任务完成，再请主持人汇总一次。点击成员名可进入专属会话查看工具调用、处理审批和提问，再点 **返回群聊**。运行时可以停止指定成员或全部停止。

成员在同一工作区目录运行，各自使用独立的模型会话。点名决定本轮由谁回复，群消息及已完成的公开回复可作为后续成员的上下文。群聊记录保存在 `data\group-chats`，重启后恢复历史、输入草稿和后台任务。无法接回的任务会标记为已中断。移除成员会删除其专属会话，之前的群内发言保留。删除群聊会同时清理群记录和成员会话。

```powershell
$groupId = (.\yi.exe group create $workspaceId --name '复核组' --agent codex --member '小甲' --json | ConvertFrom-Json).result.group_id
.\yi.exe group add $groupId --bot $botId --member '主持' --host --json
.\yi.exe group send $groupId --text '@讨论 核对这次改动' --json
.\yi.exe group status $groupId --json
.\yi.exe group read $groupId --limit 10 --json
```

`group show` 列出成员的 `slug`。`group send --to` 和 `group stop --member` 使用该标识指定成员。`group send` 返回 `round_id`，对应 `group read` 中的轮次 `id`。普通托管会话可创建群聊、添加和配置成员（不可切换权限模式）、收发群消息；群成员会话仍仅能访问自己所在的群。删除群聊、草稿、提醒标记与审批仍由用户在界面或普通终端中执行。

在普通终端中，可以用以下命令操作已有群聊。`<成员>` 取自 `group show` 返回的 `members[].slug`。

| 命令 | 用途 |
| --- | --- |
| `group open <群ID>`、`group close [群ID]` | 打开群聊或关闭当前群聊，关闭时传入 ID 会核对当前群 |
| `group member rename <群ID> <成员> --name 新昵称` | 保留原成员会话并修改昵称 |
| `group host <群ID> <成员>`、`group host <群ID> --clear` | 更换主持人或恢复默认发给全员 |
| `group member show <群ID> <成员>`、`group member open <群ID> <成员>` | 查询成员状态、已加载的模型选项和待审批请求，或在界面打开该成员会话 |
| `group member config <群ID> <成员> --model <模型> --effort <思考程度>` | 自动连接成员并修改运行时选项，也支持 `--speed`、`--permission` 和 `--config KEY=VALUE` |
| `group member approve <群ID> <成员> <请求ID> <选项ID>` | 在工作台窗口请求用户确认审批选项，或由终端用户加 `--confirm` 提交 |
| `group mentions [群ID]`、`group mentions <群ID> --clear` | 列出有未读 `@我` 的群，查询指定群的标记或将该群标记已读 |
| `group draft <群ID>` | 读取草稿，加 `--text '正文'` 保存或加 `--clear` 清空。正在打开的群聊会同步更新输入框 |

`group wait <群ID> <轮次ID> [--timeout 秒数]` 默认等待 300 秒，`--timeout 0` 只查询一次。等待用户发起的轮次时，`replies` 返回本轮回复，`related` 包含后续点名和主持人汇总。`state` 为 `awaiting_approval` 或 `awaiting_answer` 时，先通过 `group status` 定位成员并在窗口处理，再用原 ID 继续等待。超时返回最近的进度和 `timed_out: true`。最终状态为 `completed`、`failed`、`cancelled` 或 `interrupted`。

## 定时任务

点击左侧活动栏顶部的 **定时任务**（时钟图标）切换到专属定时任务侧边栏。桌面或无窗口宿主运行期间会按计划自动触发任务，任务定义、待执行项与每个任务最近 30 条执行记录原子保存在数据目录的 `schedules.json` 中。

- **独立边栏与会话隔离**：定时任务默认**不绑定工作区（独立运行）**，也可按需绑定具体项目工作区；触发出来的会话统一归属在左侧定时任务条目下展开查看，不会占用项目工作区标签栏、「对话」或 Bot 话题列表。绑定工作区后，打开触发会话仍可使用该工作区的文件、审查和终端面板。
- **五种触发计划**：一次性（指定日期时间，执行后自动暂停）、固定间隔（1 至 10080 分钟）、每天（`HH:MM`）、每周（指定星期几与 `HH:MM`）和标准 5 字段 Cron 表达式（`分 时 日 月 周`，如 `0 9 * * 1-5`）。编辑器会实时预览下一次触发时间。
- **四种执行目标**：智能体（可选绑定工作区、模型及“复用固定会话”）、全局 Bot（可选绑定工作区，留空提示词默认沿用 Bot 人设提示词，可选复用会话）、向已有会话发消息、向群聊发消息。
- **防风暴与补跑**：默认跳过关窗/休眠期间错过的历史槽位，避免重启瞬间重复触发；勾选“错过计划时下次打开补跑一次”后，仅补跑一次并推进到下一次计划时间。
- **中断恢复**会用到触发时一并保存的执行 ID 和下次计划时间。重启后按顺序继续已排队的任务，即使未勾选补跑也会恢复。已投递到消息队列或群聊的任务按回执补写执行记录。编辑任务只影响后续触发，删除任务会取消尚未分发的待执行项。
- **切换宿主**时，桌面和无窗口宿主按同一执行 ID 接续任务。用 `yi schedule show <任务ID> --json` 查看执行记录，按 `message_id` 查询会话回复，按 `round_id` 查询群聊轮次。协作批次关闭且所有成员结束后，发起会话收到一条汇总，归档助手仍可按原会话和消息 ID 查询。
- **执行记录与通知**：点击定时任务查看详情与最近执行记录，点击展开的触发会话或通知中心提醒可直接跳转进入对应会话或群聊。

```powershell
.\yi.exe schedule save --name '工作日晨报' --cron '0 9 * * 1-5' --agent codex --workspace $workspaceId --text '总结昨日提交与待办' --json
.\yi.exe schedule list --json
.\yi.exe schedule run $scheduleId --json
.\yi.exe schedule disable $scheduleId --json
.\yi.exe schedule enable $scheduleId --json
.\yi.exe schedule delete $scheduleId --confirm --json
```

手动触发会返回本次的 `run_id`。当 `queued` 为 `true` 时，用 `yi schedule show <任务 ID> --json` 在 `runs` 中按该 ID 查询。`launched` 表示消息已投递到会话队列或群聊。使用记录中的 `message_id` 或 `round_id` 等待实际回复。

## 记忆和更新

记忆面板支持新增、修改、移动、删除和从历史恢复条目。每份记忆上限为 200 行。`yi memory targets --json` 列出可选目标，`yi memory list --target global --json` 查看全局记忆。当前项目用 `project`，指定项目用 `project:KEY`，当前 Bot 用 `self`，指定 Bot 用其 UUID。项目下的工作区共享项目记忆。

新会话在发送首条消息时读取全局、当前项目和关联 Bot 的记忆。打开会话后、首次发送前的增删改都会生效。后续消息沿用本轮连接已注入的内容。会话详情可查看注入预览和实际发送的提示词。

在「设置 → 关于 → 软件更新」中选择渠道。**稳定**接收正式版，**测试**接收正式版和预发布版。发行包在启动时和每隔 30 分钟通过 HTTPS 获取签名清单。Windows 选择「立即更新并重启」会一起更新 `yi-code.exe` 和 `yi.exe`，Intel Mac 选择「下载并打开安装包」后手动替换应用。客户端先验证 Ed25519 签名，再核对下载大小和 SHA-256。

Windows 开发构建可选**本地**，监听指定目录中的更新清单、`yi-code*.zip` 或配套的两个程序。在线更新地址和公钥在发行打包时编入。原局域网安装版首次切换需从新官网下载安装包并覆盖安装，若渠道显示「不可用」，在软件更新中重新选择渠道。用户数据位于 `%LOCALAPPDATA%\yi-code\data`。

### 构建和发布

[发布工作流](.github/workflows/release.yml) 由 `vX.Y.Z` 或 `vX.Y.Z-beta.N` 附注标签触发。先更新工作区版本和锁文件，标签版本须与 Cargo 一致。标签说明会公开显示。CI 和两个平台的打包任务均通过后才发布。首次上线前配置以下资源。

- 官网 `https://yicode.dev` 和更新地址 `https://download.yicode.dev` 共用台湾区的独立 Cloud Storage 存储桶。官网根路径提供 `index.html`，下载域名直接提供签名清单和发行包，首页跳转到官网下载区。桶内文件公开可读，仅上传发行包、签名清单和导出的官网静态文件。
- 在 GitHub 仓库变量中设置 `YI_CODE_SITE_URL` 为 `https://download.yicode.dev`，`YI_CODE_SITE_KEY` 为 Ed25519 原始 32 字节公钥的标准 Base64。配置 `release` 环境的密钥 `YI_CODE_SIGNING_KEY` 为对应的 PKCS#8 PEM 私钥。签名步骤会核对密钥是否配套。
- 在 `release` 环境配置变量 `GCP_PROJECT_ID`、`GCP_WORKLOAD_IDENTITY_PROVIDER`、`GCP_SERVICE_ACCOUNT` 和 `YI_CODE_BUCKET`（仅桶名）。通过 Workload Identity Federation 授权本仓库的发行标签使用该服务账号，授予目标桶的对象读写权限。
- 需要 GitHub Releases 镜像时，设置 `YI_CODE_RELEASE_REPO` 为已有初始提交的独立发行仓库 `owner/repo`，设置 `YI_CODE_RELEASE_TOKEN` 为仅允许该仓库 Contents 读写的环境密钥。镜像同步使用发行仓库自己的默认分支创建标签，仅上传发行资产。

本地演练使用 Node.js 24、Rust 和 Python 3.13。分别在 Windows x64（Inno Setup 7，按需设置 `ISCC_PATH`）和 Intel macOS 14+（Xcode）设置上述地址与公钥后执行第一条命令。将两端同版本的 EXE、ZIP、DMG 合到同一个空目录，再在签名环境中执行其余命令，签名私钥仅供最后一步使用。

```sh
node website/package.mjs .local/packages
node website/build-site.mjs .local/site
python -m pip install -r website/requirements.txt
python website/publish.py .local/packages 0.3.7 '本次更新说明'
```

同一版本的发行文件不可覆盖。正式版写入 `update.json` 和 `mac.json`，测试渠道读取对应的 `beta-` 前缀清单。发布正式版时，若测试渠道有更高版本，则保留该测试版本。上传中断后重跑失败的发布任务，使用同一批构建产物。

## 快捷键与数据目录

| 快捷键 | 操作 |
| --- | --- |
| Ctrl+O / Ctrl+N | 添加项目 / 新建会话（当前项目尚无工作区时打开创建表单） |
| Ctrl+1 / Ctrl+2 | 切换文件面板 / 切换审查面板 |
| Ctrl+3 / Ctrl+4 | 切换终端面板 / 切换协作面板 |
| F6 / Ctrl+L | 聚焦终端网格 / 在聊天模式聚焦消息输入框 |
| Enter / Esc | 终端内交给当前程序；表单中确认或取消 |

项目、工作区和会话默认存放在 `%LOCALAPPDATA%\yi-code\data\library`（若可执行文件同级已存在旧版 `data` 目录，则优先沿用）。新建的工作树位于数据目录下的 `library\worktrees`，其 Git 分支及工作树元数据属于用户选中的仓库。`YI_CODE_DATA_DIR` 或 `yi --data-dir` 可指定独立数据目录。应用对状态文件加锁并原子替换。

## 终端与 Git 的边界

侧栏按工作目录共享一个 PowerShell 进程。应用用 `portable-pty` 管理 ConPTY 的输入输出和大小，Ghostty 处理终端渲染、按键及滚动历史。关闭应用会结束这些 PowerShell 进程及其子进程。重开侧栏终端时会启动新的 PowerShell。

点击终端或按 **F6** 可聚焦终端。终端支持中文输入法、**Ctrl+V** 粘贴、**Enter** 提交、鼠标滚轮回看历史。

Git 使用选中工作区的目录，区分已暂存、工作区和未跟踪变更。单文件差异最多展示 800 行；重命名按删除与新增呈现。终端中手动切换目录不会改变 Git 面板所属的工作树。

本地提交使用 Git for Windows 2.55 或更新版的配置式 hook。应用以当前仓库的身份和 hooks 执行 `git commit -F -`。确认页从固定的 HEAD 和暂存树读取文件清单，执行时检查工作区、分支及暂存树。Git 锁定分支引用后，应用通过仅对本次命令生效的 `reference-transaction` hook 核对候选提交的树。即使另一个终端或 pre-commit hook 在执行期间重新暂存，内容不符也会中止分支更新。[Git hook](https://git-scm.com/docs/git-hook) · [引用事务](https://git-scm.com/docs/githooks#_reference_transaction)

## 接入会话引擎

`yi-session` 是独立的 Rust 库。只运行引擎测试需要 Rust 工具链，Cargo 会单独编译会话库及其依赖。

```sh
cargo test --locked -p yi-session
```

Rust 宿主通过 `Session::connected` 为每个 Worker 建立一个会话，将返回的命令接收端和交接确认端传给 `worker::relay`。使用 `Session::send` 投递命令，发送新消息和插话时同时传入 `Posted`，记录消息 ID、显示内容和插话位置。返回 `Ok(true)` 后再更新本地消息列表。`MessageQueues` 持久化待发消息和协作结果。[连接与接管示例](crates/session/tests/worker.rs)

有完整聊天记录的前端按顺序调用 `Session::apply`，传入当前投递和本轮助手回复的迭代器，按返回的 `Effect` 更新审批、问题卡片、插话状态和轮次结果。只需要文本的宿主可以直接调用 `worker::turn::Turn::apply`，由它收集流式回复并调用同一个状态处理入口。每条投递只处理一次。历史回放期间暂停队列，实时就绪或成功结束后再检查配置和队列。[桌面接入](src/ui/acp_chat/background.rs) · [无窗口接入](crates/engine/src/headless/session.rs)

调度宿主实现 `schedule::Catalog`，提供工作区、会话、Bot 和供应商信息。启动时调用 `ScheduleStore::poll`，根据 `wake_after` 安排下一次唤醒，修改计划后重置计时器。用 `dispatch_next` 驱动队首，创建或配置完成后更新宿主状态并继续。投递成功或失败时调用 `complete`，再调用 `reconcile` 清理已记账的回执。宿主重启时根据 `MessageQueues::scheduled_heads` 恢复自动发送。[无窗口调度与中断恢复示例](crates/session/tests/schedule.rs)

跨进程宿主可在 Tokio 双向流上使用 `worker::relay` 和 `Worker::attached`。连接建立后，Worker 先发送一个小端 u64 表示历史记录条数，随后双方用小端 u32 长度和 UTF-8 JSON 传输 `Request` 与 `Record`。前端按顺序还原历史，再处理当前轮次。`yi-engine` 负责启动供应商进程、配置工作区和建立本地连接。Web 与移动端通过宿主调用业务命令。[前端接管示例](crates/session/tests/worker.rs) · [传输实现](crates/session/src/worker.rs)

## 构建和复验

Windows 桌面构建需要 Rust MSVC、Visual Studio C++ Build Tools、Windows SDK 的 `fxc.exe`。本机使用 `rustc 1.98.1` 和 `cargo 1.98.1`。在本目录执行：

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=2
cargo build --release --locked --bins
python .\scripts\desktop-smoke.py
```

本项目用 `rust-lld` 在 Windows MSVC 目标静态链接 Ghostty VT。首次构建需要获取通过 SHA-256 校验的 Ghostty 官方预编译库。桌面工作台从同目录的 `yi.exe` 启动会话 Worker。发布和本地更新都使用上述 `--bins` 命令同时构建这两个程序。

桌面烟测需要 Python 3.11 或更新版、pywinauto、pywin32 和 Pillow。脚本在独立 Windows 桌面和临时数据目录中运行。`desktop-smoke.py` 默认使用普通 Release，验证本地 PowerShell、Git 审查、工作树侧栏共享和退出时的进程清理。

`--headless` 验收只需 Python 3.11 或更新版和启用 `acp-smoke` 的 `yi.exe`。以下命令用 Debug 构建连接本地模拟 ACP，依次验证 CLI、文件输入与长回复截断、跨项目记忆与 Bot、群聊、定时任务恢复、MCP 和完整聊天交互。`acp-smoke.py` 会在系统临时目录保存截图和验收报告。发布时使用普通 Release 构建。

```powershell
cargo build --locked --features acp-smoke --bins
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe
python .\scripts\cli-smoke.py --app .\target\debug\yi.exe --headless
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --handoff
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --watch
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --notify
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --session-file
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --memory-bot
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --group
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --schedule
python .\scripts\mcp-smoke.py --app .\target\debug\yi-code.exe
python .\scripts\mcp-smoke.py --app .\target\debug\yi.exe --headless
$env:YI_CODE_TEST_EXE = (Resolve-Path .\target\debug\yi-code.exe).Path
python .\scripts\acp-smoke.py
Remove-Item Env:YI_CODE_TEST_EXE
```

技术选型和项目导航参考 CodeAny 的 Rust 2024、GPUI、gpui-kit 0.8.1、serde 和 Tokio 工作区配置，以及其桌面项目导航和编辑器。yi-code 直接使用 gpui-kit 的窗口、按钮、输入组件和后台任务，不需要自建服务。实际核对的上游快照为 `ab379c9a`。[官方 Cargo.toml](https://github.com/codeany-ai/codeany/blob/ab379c9a76fbc3113b9ff7e6c6da90adc048d107/Cargo.toml) · [桌面工作区](https://github.com/codeany-ai/codeany/blob/ab379c9a76fbc3113b9ff7e6c6da90adc048d107/assets/screenshots/desktop-light.webp) · [编辑器](https://github.com/codeany-ai/codeany/blob/ab379c9a76fbc3113b9ff7e6c6da90adc048d107/assets/screenshots/editor-light.webp)
