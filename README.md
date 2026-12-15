# yi-code

Windows x64 本地开发工作台，使用 Rust 2024 和 GPUI/gpui-kit。每个项目可创建多个工作区，会话在所属工作区的目录中运行。Git 工作区可绑定独立工作树。Codex、Antigravity、OpenCode 和 CodeBuddy 通过本机子进程运行，侧栏通过 Windows ConPTY 运行 PowerShell。

## 启动

双击 `D:\code\yi-code\yi-code.exe`，或在 PowerShell 运行以下命令。

```powershell
& 'D:\code\yi-code\yi-code.exe'
```

运行环境需要支持 ConPTY 的 Windows 10 1809 或更新版本。侧栏终端使用系统自带的 Windows PowerShell。Git 项目需要在 PATH 中提供 `git.exe`。Codex 支持 PATH 中的 `codex.exe`，以及 Windows npm 安装的 `codex.cmd`、官方 JS 入口和 `node.exe`。实测 Codex CLI 0.174.0。登录、信任目录和审批沿用 Codex 自身设置。

在 **设置 → 供应商** 查看安装状态、启用供应商并登录。Codex、OpenCode 和 CodeBuddy 的一键安装需要 npm，对应的包名为 `@openai/codex`、`opencode-ai` 和 `@tencent-ai/codebuddy-code`。OpenCode 使用 `opencode acp`，通过 `opencode auth login` 配置模型源。CodeBuddy 使用 `codebuddy --acp`，在官方交互窗口中完成登录。Antigravity 的安装和认证步骤见下文。

## 命令行控制

先启动 `yi-code.exe`。同目录的 `yi.exe` 通过本机 Windows 命名管道连接正在运行的应用，命令和窗口共享同一份工作区及会话状态。若应用使用了自定义数据目录，可以传入 `--data-dir` 或设置 `YI_CODE_DATA_DIR`。直接执行 `yi.exe --help` 可查看所有命令，`--json` 输出结构化回执。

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

会话和 Bot 默认后台运行。使用 `--activate` 可以切换到新会话。目标会话忙时，`session send` 把消息加入已有待发队列。返回 `queued` 表示已保存待发消息，`submitted` 表示应用已交给运行时。通过 `session show` 和 `session read` 查看后续状态与结果。历史尚未加载时，可先执行 `session connect`。先前暂停的队列可以用 `session resume` 继续。

`session wait` 等待指定消息所在的一轮回复，默认最多等待 300 秒。`--timeout 0` 只查询一次。完成时返回 `state: "completed"` 和按顺序排列的 `replies`，回复总长超过 25,000 个字符时标记 `truncated`。失败或取消分别返回 `failed` 或 `cancelled`，也会附上本轮已生成的回复。消息进入审批或回答环节时立即返回 `awaiting_approval` 或 `awaiting_answer`，处理后可用同一 ID 继续等待。到达等待时限时会返回最近的状态和 `timed_out: true`，目标会话照常执行。显式插话的回执含 `steered: true`，返回的是共享轮次的回复。已提交消息的回执保存在当前应用进程中，待发队列里的 ID 会随队列保留。

`session new --text` 返回首条消息的 `message_id` 和 `state`，可直接用于 `session wait`。`--wait` 等待会话连接与配置完成。`--agent` 可选 `codex`、`antigravity`、`opencode` 或 `codebuddy`。`catalog` 返回工作区、供应商和全局 Bot 总数 `global_bot_count`。`bot list`、`bot show`、`bot save`、`bot delete` 操作全局配置，`bot run` 的第一个参数指定运行工作区。

在托管会话的 PowerShell 中通过 `& $env:YI_CODE_CLI --help` 查看命令，通过 `& $env:YI_CODE_CLI whoami --json` 查看当前会话及工作区 ID。从会话发出的交接消息会附上来源会话。待审批操作由用户确认。普通终端可管理供应商、设置新会话默认权限、删除记录和确认 Git 提交。

Antigravity 聊天使用 Google 官方 Windows CLI。按官方下载页安装到默认位置 `%LOCALAPPDATA%\agy\bin\agy.exe`。yi-code 通过 Windows 的 LocalAppData 已知文件夹定位文件，验证 Authenticode 信任链和 Google LLC 发布者。签名校验失败时，界面显示错误及安装地址。登录、条款、模型可用性、权限规则和配额均由官方运行时处理。[Google 官方下载](https://antigravity.google/download) · [Antigravity 附加服务条款第 6 条](https://antigravity.google/terms/) · [官方 FAQ](https://antigravity.google/docs/faq/)

## Antigravity 原生聊天

1. 添加本地项目目录，点击项目行右侧的 **＋** 创建工作区。进入工作区后，点击聊天区顶部标签栏的 **＋** 新建会话，选择 **Antigravity**。
2. 打开会话后，yi-code 自动连接。应用在工作区目录中启动已验证的 `agy.exe acp`，通过 stdio 协商 ACP v1。需要认证时，由你在本机终端交互运行官方 `agy` 完成登录，再回到原会话重试。官方也支持手动执行 `agy acp --login`。[Google CLI ACP](https://antigravity.google/docs/cli/acp/) · [认证与模型可用范围](https://antigravity.google/docs/ide/extensions/acp/)
3. 连接后，输入框左下角显示当前模型。点击模型名可查看官方运行时为该会话提供的选项，选中后等切换完成即可发送。恢复原会话时以运行时重新报告的模型为准。点击输入框右下角的 **↵** 或按 **Enter** 发送消息，**Shift+Enter** 换行。向上翻阅记录时，收到新回复会显示“有新消息”，点击记录下方的 **↓** 可回到底部并继续跟随回复。**取消本轮** 可中断生成。切到其他会话时原会话继续，标签显示生成中或待审批。[模型选择器实景](evidence/workspace-ui/acp/model-menu.png)
4. 出现 **请求审批** 时，先核对操作、运行时提供的文件位置或命令，再选择原始选项。按钮说明该选择是单次还是持续生效。运行时已有权限规则可能直接允许或拒绝操作。打开 **Git 变更** 可核对同一工作树的实际差异并暂存、提交。yi-code 的 ACP 客户端未声明客户端文件读写或终端执行能力。
5. **关闭窗口或归档会话会结束该 ACP 进程。** 已写入磁盘的改动保留，未决审批失效。再次打开会话或重启工作台会自动恢复已保存的会话。连接失败时可手动重试。运行时声明 `loadSession` 时可回放原会话历史，仅声明 `sessionCapabilities.resume` 时续接原会话上下文。恢复会核对工作区目录及已保存的会话 ID。恢复失败会显示错误，用户可以自行决定是否新建另一个会话。[Google 会话说明](https://antigravity.google/docs/ide/extensions/acp/#sessions)

聊天记录会随回复流式排版，支持 Markdown 标题、列表、表格和代码块。点击代码块右上角可复制整段代码。连续工具调用归在同一组，点击组名可收起，点击具体调用可查看运行时提供的参数、输出、文件位置和逐行差异。鼠标悬浮在每轮最后一段回复时，可查看整轮用时和完成时间。支持历史回放的会话会将计时保存在本地，重开后可继续查看。

生成期间，新消息默认加入当前会话的队列。当前轮成功结束后按队列顺序发送，切换会话也会继续。点待发消息右侧的 **···** 可插入当前轮、移到队首、取回编辑或移出队列。待发消息按会话保存在 `queued-messages.json` 中。重开应用、停止本轮、达到请求或 token 上限、发送失败或断线时，队列会暂停，连接可用后可点 **继续发送**。已保存会话的输入草稿按会话写入 `ui_state.json`。可在 **设置 → 通用** 选择 **Enter** 或 **Ctrl+Enter** 发送、设定思考和工具组的默认展开状态，以及启用 **Esc** 停止当前回复。

yi-code 在支持恢复时将会话 ID 和规范化工作树路径随会话保存。官方运行时管理自己的历史与登录状态。运行时发送计划更新时，聊天区会显示任务步骤或 Markdown 计划文档。任务卡片可以收起或隐藏，下一次计划更新时会重新显示。[Windows ACP 验收与截图](evidence/antigravity-acp/verification.md)

## 使用与验收

浅色标题栏可拖动窗口，双击可最大化或还原。鼠标停在添加项目、新建工作区、新建会话、刷新或会话展开图标上会显示操作名称，有快捷键的操作也会显示按键。[工具栏悬浮提示](evidence/workspace-ui/acp/toolbar-hover.png)

左侧「对话」是独立的临时聊天入口。「项目」列出本地项目和各自的工作区。点击项目名展开或收起工作区列表，可同时展开多个项目。点击工作区后，该工作区的会话出现在聊天区顶部的标签栏。

1. 选择 **添加项目** 并指定本地文件夹，然后为项目创建工作区。普通目录的工作区用于会话分组。Git 项目的工作区可使用项目目录、绑定已有工作树，或从当前 HEAD 创建新工作树，进入工作区后可使用审查面板。
2. 首次展开右侧栏会显示 **打开面板**。选择 **终端**（T）即可进入普通 PowerShell；Git 项目还可选择 **审查**（D）。面板打开后，点击标签旁的 **＋** 继续添加，点击标签切换，点击 **×** 关闭。关闭最后一个标签后回到面板列表。
3. 在终端运行 `Get-Location` 可以查看当前目录。初始目录为当前工作区目录。可以在 Git 项目的终端中修改文件，再切到 **审查** 查看差异。
4. 同一工作树的会话共用右侧栏。切换会话时会保留标签、选中的审查文件、侧栏宽度和展开状态。切到其他工作树再返回，会恢复该工作树在当前窗口的布局和提交说明草稿。切换或关闭终端标签时 PowerShell 会继续运行，再次选择 **终端** 可接回原进程。输入 `exit` 后，点击 **重新打开** 可启动新的 PowerShell。
5. 在工作区的 **审查** 面板 中选择未暂存或未跟踪文件，点击 **暂存文件**。同一文件可以同时出现在 **已暂存** 和 **未暂存** 两组，分别查看将要提交的版本和后续编辑。在已暂存组点击 **取消暂存** 会保留磁盘上的内容。
6. 点击 **核对并提交**，检查当前分支、暂存树和文件清单，填写提交说明后点击 **确认提交**。提交失败时说明保留在表单中。根据 Git 提示处理后，点击 **重新核对**。成功后可在面板查看提交哈希、标题及剩余改动。
7. 右键会话标签或侧栏中的对话，可以归档、删除会话或复制已有的会话 ID。项目会话从 **会话列表 → 已归档** 恢复，独立对话从侧栏的 **已归档对话** 恢复。重启后，工作台会恢复当前工作区及其上次选中的已保存会话。删除会话会移除工作台中的会话记录并结束对应的聊天进程。工作树、Git 分支、提交和文件保存在原处，官方聊天历史由运行时管理。
8. 通过 **Bot 与记忆 → 新建 Bot** 保存名称、智能体和角色指令。Bot 配置全局共享。点击 **对话** 进入最近的话题，首次使用时会新建话题。使用 `bot run` 可在指定工作区新建会话并发送任务。分叉会话继承关联的 Bot。编辑或删除配置后，已创建的会话仍然可打开。

## 记忆和更新

记忆面板支持新增、修改、移动、删除和从历史恢复条目。每份记忆上限为 200 行。`yi memory targets --json` 列出可选目标，`yi memory list --target global --json` 查看全局记忆。当前项目用 `project`，指定项目用 `project:KEY`，当前 Bot 用 `self`，指定 Bot 用其 UUID。项目下的工作区共享项目记忆。

新会话在发送首条消息时读取全局、当前项目和关联 Bot 的记忆。打开会话后、首次发送前的增删改都会生效。后续消息沿用本轮连接已注入的内容。会话详情可查看注入预览和实际发送的提示词。

在设置的 **软件更新** 中选择渠道。稳定渠道检查 GitHub Releases 正式版，测试渠道包含预发布版，本地渠道检查指定目录中的更新清单、`yi-code*.zip` 或配套的 `yi-code.exe` 和 `yi.exe`。工作台会自动检查更新，也可以点击 **检查更新**。确认 **立即更新并重启** 后安装配套程序。

## 快捷键与数据目录

| 快捷键 | 操作 |
| --- | --- |
| Ctrl+O / Ctrl+N | 添加项目 / 新建会话（当前项目尚无工作区时打开创建表单） |
| Ctrl+1 / Ctrl+2 | 收起侧栏 / 切换审查面板 |
| F6 / Ctrl+L | 聚焦终端网格 / 在聊天模式聚焦消息输入框 |
| Enter / Esc | 终端内交给当前程序；表单中确认或取消 |
| F5 | 刷新工作区和 Git 状态 |

项目、工作区和会话存放在可执行文件同目录的 `data\library`。新建的工作树位于 `data\library\worktrees`，其 Git 分支及工作树元数据属于用户选中的仓库。`YI_CODE_DATA_DIR` 可指定独立数据目录。应用对状态文件加锁并原子替换。

## 终端与 Git 的边界

侧栏按工作目录共享一个 PowerShell 进程。应用用 `portable-pty` 管理 ConPTY 的输入输出和大小，Ghostty 处理终端渲染、按键及滚动历史。关闭应用会结束这些 PowerShell 进程及其子进程。重开侧栏终端时会启动新的 PowerShell。

点击终端或按 **F6** 可聚焦终端。终端支持中文输入法、**Ctrl+V** 粘贴、**Enter** 提交、鼠标滚轮回看历史。

Git 使用选中工作区的目录，区分已暂存、工作区和未跟踪变更。单文件差异最多展示 800 行；重命名按删除与新增呈现。终端中手动切换目录不会改变 Git 面板所属的工作树。

本地提交使用 Git for Windows 2.55 或更新版的配置式 hook。应用以当前仓库的身份和 hooks 执行 `git commit -F -`。确认页从固定的 HEAD 和暂存树读取文件清单，执行时检查工作区、分支及暂存树。Git 锁定分支引用后，应用通过仅对本次命令生效的 `reference-transaction` hook 核对候选提交的树。即使另一个终端或 pre-commit hook 在执行期间重新暂存，内容不符也会中止分支更新。[Git hook](https://git-scm.com/docs/git-hook) · [引用事务](https://git-scm.com/docs/githooks#_reference_transaction)

## 构建和复验

构建需要 Rust MSVC、Visual Studio C++ Build Tools、Windows SDK 的 `fxc.exe`。本机使用 `rustc 1.98.1` 和 `cargo 1.98.1`。在本目录执行：

```powershell
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --release --locked --bins
python .\scripts\desktop-smoke.py
```

本项目用 `rust-lld` 在 Windows MSVC 目标静态链接 Ghostty VT。首次构建需要获取通过 SHA-256 校验的 Ghostty 官方预编译库。发布时将 `yi-code.exe` 和 `yi.exe` 放在同一目录。

桌面烟测需要 Python 3.11 或更新版、pywinauto、pywin32 和 Pillow。脚本在独立 Windows 桌面和临时数据目录中运行。`desktop-smoke.py` 默认使用普通 Release，验证本地 PowerShell、Git 审查、工作树侧栏共享和退出时的进程清理。

以下命令用 Debug 构建连接本地模拟 ACP，依次验证 CLI、文件输入与长回复截断、跨项目记忆与 Bot、完整聊天交互。`acp-smoke.py` 会在系统临时目录保存截图和验收报告。发布时使用普通 Release 构建。

```powershell
cargo build --locked --features acp-smoke --bins
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --session-file
python .\scripts\cli-smoke.py --app .\target\debug\yi-code.exe --memory-bot
$env:YI_CODE_TEST_EXE = (Resolve-Path .\target\debug\yi-code.exe).Path
python .\scripts\acp-smoke.py
Remove-Item Env:YI_CODE_TEST_EXE
```

技术选型和项目导航参考 CodeAny 的 Rust 2024、GPUI、gpui-kit 0.8.1、serde 和 Tokio 工作区配置，以及其桌面项目导航和编辑器。yi-code 直接使用 gpui-kit 的窗口、按钮、输入组件和后台任务，不需要自建服务。实际核对的上游快照为 `ab379c9a`。[官方 Cargo.toml](https://github.com/codeany-ai/codeany/blob/ab379c9a76fbc3113b9ff7e6c6da90adc048d107/Cargo.toml) · [桌面工作区](https://github.com/codeany-ai/codeany/blob/ab379c9a76fbc3113b9ff7e6c6da90adc048d107/assets/screenshots/desktop-light.webp) · [编辑器](https://github.com/codeany-ai/codeany/blob/ab379c9a76fbc3113b9ff7e6c6da90adc048d107/assets/screenshots/editor-light.webp)
