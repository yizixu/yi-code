<p align="center">
  <img src="assets/readme/logo.svg" alt="" width="76" height="76">
</p>

<h1 align="center">yi-code</h1>

<p align="center">
  <strong>本地多智能体开发工作台</strong><br>
  直连本机 CLI / ACP，复用已有账号、订阅额度和安全规则。
</p>

<p align="center">
  <a href="https://yicode.dev"><img alt="官网 yicode.dev" src="https://img.shields.io/badge/Website-yicode.dev-6366F1?style=flat-square"></a>
  <a href="https://yicode.dev/#release"><img alt="Windows x64 和 macOS Intel" src="https://img.shields.io/badge/Platform-Windows_x64_%7C_macOS_Intel-18181B?style=flat-square"></a>
  <a href="Cargo.toml"><img alt="Rust + GPUI" src="https://img.shields.io/badge/Built_with-Rust_%2B_GPUI-DEA584?style=flat-square&amp;logo=rust&amp;logoColor=white"></a>
  <a href="LICENSE"><img alt="Apache-2.0" src="https://img.shields.io/badge/License-Apache--2.0-818CF8?style=flat-square"></a>
</p>

<p align="center">
  <a href="https://yicode.dev"><img src="assets/readme/sec-rocket.svg" alt="" width="18" align="absmiddle">&nbsp;官网</a>&ensp;
  <a href="https://yicode.dev/#release"><img src="assets/readme/sec-download.svg" alt="" width="18" align="absmiddle">&nbsp;下载</a>&ensp;
  <a href="https://mobile.yicode.dev"><img src="assets/readme/feat-mobile.svg" alt="" width="18" align="absmiddle">&nbsp;手机网页版</a>&ensp;
  <a href="LICENSE"><img src="assets/readme/sec-shield.svg" alt="" width="18" align="absmiddle">&nbsp;协议</a>
</p>

## <img src="assets/readme/sec-sparkles.svg" alt="" align="absmiddle"> 核心特性

<img src="assets/readme/feat-collab.svg" alt="" align="absmiddle">&nbsp;**并行协作**&emsp;让多个智能体分工、交接和汇总任务，也可征求第二意见或发起双模型会诊。

<img src="assets/readme/feat-group.svg" alt="" align="absmiddle">&nbsp;**群聊讨论**&emsp;用 `@成员` 点名、`@全体` 并行审查或 `@讨论` 轮流发言，由主持人总结。

<img src="assets/readme/feat-git.svg" alt="" align="absmiddle">&nbsp;**变更审查**&emsp;用独立 Git 工作树隔离并行任务，逐行查看差异、暂存变更并核验提交。

<img src="assets/readme/feat-quality.svg" alt="" align="absmiddle">&nbsp;**代码体检**&emsp;通过四维 AI 评估、可维护性热力图和风险榜单，定位复杂结构与高风险模块。

<img src="assets/readme/feat-browser.svg" alt="" align="absmiddle">&nbsp;**网页标注**&emsp;在内置浏览器预览本地服务，按 `Ctrl+Shift+X` 选取元素、框选区域或涂鸦，再发到对话中。

<img src="assets/readme/feat-terminal.svg" alt="" align="absmiddle">&nbsp;**开发工具**&emsp;内置 Ghostty VT 终端。在对话中用 `@` 引用文件、Git 变更、会话、消息、模型和记忆。

<img src="assets/readme/feat-mobile.svg" alt="" align="absmiddle">&nbsp;**多机同步**&emsp;在工作台标题栏切换本机与已配对的电脑，实时同步回复、待发队列和未读状态。

<img src="assets/readme/feat-schedule.svg" alt="" align="absmiddle">&nbsp;**任务调度**&emsp;支持 Cron 定时任务、全局 / 项目 / Bot 三级记忆、`SKILL.md` 技能及本地和远程 MCP 服务。

## <img src="assets/readme/sec-agents.svg" alt="" align="absmiddle"> 支持的智能体

在 **设置 → 供应商** 中安装智能体或检测登录状态。

<img src="assets/readme/ag-codex.svg" alt="" align="absmiddle">&nbsp;**Codex**&emsp;通过 OpenAI 官方 CLI / App Server 接入。一键安装 `@openai/codex` 或复用本机 `codex`。

<img src="assets/readme/ag-antigravity.svg" alt="" align="absmiddle">&nbsp;**Antigravity**&emsp;安装 Google CLI 到 `%LOCALAPPDATA%\agy\bin\agy.exe` 并登录，通过 ACP 接入并校验签名。

<img src="assets/readme/ag-opencode.svg" alt="" align="absmiddle">&nbsp;**OpenCode**&emsp;一键安装 `@opencode/cli`，用 `opencode auth login` 配置模型，通过 `opencode acp` 接入。

<img src="assets/readme/ag-codebuddy.svg" alt="" align="absmiddle">&nbsp;**CodeBuddy**&emsp;一键安装 `@tencent-ai/codebuddy-code`，在官方窗口登录，通过 `codebuddy --acp` 接入。

<img src="assets/readme/ag-pi.svg" alt="" align="absmiddle">&nbsp;**Pi**&emsp;自动检测并复用本机已安装的 `pi` CLI。

## <img src="assets/readme/sec-download.svg" alt="" align="absmiddle"> 下载与安装

从 [官网](https://yicode.dev/#release) 获取安装包，或直接下载测试版 `v0.4.0-beta.3`。

<img src="assets/readme/os-windows.svg" alt="" align="absmiddle">&nbsp;**[Windows x64](https://download.yicode.dev/yi-code-Setup-0.4.0-beta.3.exe)**（Windows 10 1809+）运行安装包即可自动配置桌面快捷方式与 `yi` 命令，免管理员权限。

<img src="assets/readme/os-macos.svg" alt="" align="absmiddle">&nbsp;**[macOS Intel](https://download.yicode.dev/yi-code-0.4.0-beta.3-macos-intel.dmg)**（macOS 14+）打开 DMG，将 `yi-code.app` 拖入 `Applications`。

> [!TIP]
> 在 **设置 → 关于 → 软件更新** 中可切换 **稳定**（仅正式版）或 **测试**（含 Beta 预发布版）渠道。客户端自动校验 Ed25519 签名与 SHA-256 摘要，Windows 支持一键热更新并重启。

## <img src="assets/readme/sec-rocket.svg" alt="" align="absmiddle"> 快速上手

1. 在 **设置 → 供应商** 中启用智能体，登录官方账号。
2. 按 `Ctrl+O` 添加本地仓库。并行开发时，为各任务创建独立的 Git 工作树。
3. 按 `Ctrl+N` 新建会话，用 `@` 引用文件或 Git 差异，用 `/` 调用技能。需要协作时，直接让智能体异步分工或发起审查。
4. 按 `Ctrl+4` 跟进协作任务，按 `Ctrl+2` 审查变更。在 **设置 → 多机同步** 共享本机并邀请手机扫码。

```mermaid
flowchart LR
    UI["桌面工作台 (GPUI)"] <--> Engine["独立引擎 (yi / yi-engine)"]
    Remote["其他电脑 / 远程 CLI"] <-->|加密通道| Cloud["云中继 · HTTPS / WSS"]
    Mobile["手机网页版"] <-->|加密通道| Cloud
    Cloud <-->|主机出站连接| Engine
    CLI["yi CLI / 托管 MCP"] <--> Engine
    Engine --> Agents["Codex · Antigravity · OpenCode · CodeBuddy · Pi"]
    Engine --> Context["Git 工作树 · 长期记忆 · 定时任务 · Skills & MCP"]
```

## 多机同步

桌面、CLI 和手机共用 [yi-code 中继和手机网页版](https://mobile.yicode.dev)。自托管可使用自己的 HTTPS 域名，配对链接会打开该部署的手机网页。仅共享主机需要在数据目录保存由 `cloud/init.mjs` 生成的 `relay.json` 或在 **设置 → 多机同步** 保存同一地址和部署令牌。[部署中继](cloud/README.md)

每台共享电脑持续运行工作台或独立引擎，由在线的单写引擎管理项目文件、工作树、会话记录和智能体账号，并执行任务。主机与客户端使用 `Noise_IK_25519_ChaChaPoly_BLAKE2s` 端到端加密。中继按主机公钥转发，设备权限由主机按客户端公钥校验。

1. 在主机打开 **设置 → 多机同步**，输入主机名（如 `office`），点击 **共享本机**。命令行可用 `yi serve --share office`。
2. 在主机选择 **电脑 · 完全控制**，生成链接后交给另一台电脑，在 **设置 → 多机同步** 点击 **粘贴配对链接**。手机选择 **手机 · 操作** 或 **手机 · 只读**，可限制到一个工作区，用相机扫二维码打开网页。邀请有效期 120 秒，使用一次或生成新邀请后失效。
3. 在主机的 **已授权设备** 中撤销单台设备的权限。新旧协议互斥，升级后须重新为电脑和手机配对。

命令行配对时，在主机的另一个终端使用同一个数据目录生成邀请。手机邀请默认是 `operator`，也可选 `--role viewer`，两者均可加 `--workspace <ID>`。

```powershell
# 主机终端
yi serve --share office

# 主机的另一个终端，使用同一个数据目录
yi host invite --role owner

# 客户端终端，粘贴上一步输出中的 link 值
$pairLink = Read-Host '配对链接'
$pairLink | yi host pair --name 笔记本
yi host list
yi-code --connect --cloud office
yi --cloud office session list --json
```

`--cloud` 接受稳定主机 ID 或无冲突的主机名。主机上的 `yi host devices` 列出已授权设备，`yi host revoke <id>` 撤销该设备。客户端可用 `yi host forget <id>` 删除本机配对记录和快照。

配对成功后，点击标题栏右侧的**电脑名称**即可在原窗口切换机器。侧栏显示当前机器的项目和会话。切回来时，工作台会恢复这台机器上次选中的会话、已打开的标签和未发送的草稿。

`yi-code --connect` 使用同一套工作台界面。断线时可只读查看本地保存的快照，重连后订阅按游标补齐增量。项目和工作树路径指向主机，`--file` 和 `--attach` 从发起命令的电脑读取。终端、文件浏览和 Git 操作需要在主机上打开。

### 跨机派单

在发起端的 **设置 → 多机同步** 为目标电脑开启 **允许智能体派单**，或运行 `yi host delegate <主机ID> on`。普通终端可按主机名查目标，托管智能体还需挂载 `fleet` 工具组，并使用 `yi fleet hosts` 返回的主机 ID。关闭该开关会阻止新的派单请求。已创建的计划由目标主机按当地时间执行，可在目标主机的定时任务中停用。

```powershell
yi fleet hosts
yi fleet catalog office
yi fleet new office scratch --agent codex --text '汇总当前项目的测试结果'
yi fleet bots office
yi fleet schedule office list
```

用回执里的 `host_id`、`session_id` 和 `message_id` 在原主机查询任务结果。目标 Bot 在执行跨机计划时会重新检查工具组，挂载了 `fleet` 的 Bot 无法接收跨机派单。[派单命令](crates/engine/src/cli/fleet/args.rs)

## <img src="assets/readme/sec-keyboard.svg" alt="" align="absmiddle"> 常用快捷键

| 快捷键 | 功能 | 快捷键 | 功能 |
| :--- | :--- | :--- | :--- |
| `Ctrl+O` | 添加本地项目 | `Ctrl+1` | 切换 **文件** 面板 |
| `Ctrl+N` | 新建会话 | `Ctrl+2` | 切换 **Git 审查** 面板 |
| `Ctrl+J` | 跳转到下一个待审批 / 待处理会话 | `Ctrl+3` | 切换 **终端** 面板 |
| `Ctrl+L` / `F6` | 聚焦消息输入框 / 聚焦终端 | `Ctrl+4` | 切换 **协作** 面板 |
| `Ctrl+Enter` | 发送消息或在生成途中实时插话 | `Ctrl+5` | 切换 **内置浏览器** 面板 |
| `Ctrl+Shift+X` | 网页元素 / 区域圈选标注并带入会话 | `Ctrl+6` | 切换 **代码质量** 面板 |

## <img src="assets/readme/sec-terminal.svg" alt="" align="absmiddle"> 命令行与无窗口引擎

安装后可在任意终端使用 `yi` 命令控制系统；无桌面环境或远程服务器上可直接运行 `yi serve` 独立托管全部会话、群聊与定时任务（传入 `--json` 获取结构化输出）：

```powershell
# 启动独立无窗口引擎（桌面工作台已打开时可直接使用下方命令）
yi serve

# 查看工作区与会话
yi workspace list
yi session list --workspace <WORKSPACE_ID>

# 后台派发任务并等待结果
yi session new <WORKSPACE_ID> --agent codex --name "代码复核" --text "检查最近一次提交的边界条件" --json
yi session wait <SESSION_ID> <MESSAGE_ID> --timeout 120

# 多 Bot 群聊讨论与 Cron 定时任务
yi group send <GROUP_ID> --text "@讨论 评估当前重构方案"
yi schedule save --name "工作日晨报" --cron "0 9 * * 1-5" --agent codex --workspace <WORKSPACE_ID> --text "汇总昨日变更与待办"

# 管理技能与 MCP 服务
yi skill list
yi --help
```

## <img src="assets/readme/sec-layers.svg" alt="" align="absmiddle"> 项目结构

```text
yi-code/
├── src/              # GPUI 原生桌面工作台（聊天、Git 审查、终端、浏览器、代码质量面板）
├── crates/
│   ├── engine/       # 独立无窗口引擎、yi 命令行与内置 MCP 服务
│   └── session/      # 纯 Rust 会话状态机、跨进程协议与定时调度核心库
├── mobile/           # NSH 手机客户端与 Web 静态文件构建入口
├── cloud/            # 单实例 WSS 中继与手机静态站点
├── skills/           # 内置多智能体协作、代码审查、第二意见、会诊与交接技能
├── website/          # 官方网站 (yicode.dev) 与跨平台打包、Ed25519 签名发布脚本
└── assets/           # 品牌矢量标识与界面图标资源
```

## <img src="assets/readme/sec-wrench.svg" alt="" align="absmiddle"> 源码构建

**环境要求**：Rust `1.100.1`（Windows 需 MSVC + Windows SDK `fxc.exe` / `rc.exe`；macOS Intel 需 macOS 14+ 与 Xcode Command Line Tools）。

```powershell
# 编译桌面工作台 (yi-code) 与独立引擎 CLI (yi)
cargo build --release --locked --bins

# 代码格式、静态检查与全工作区测试
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=2
```

默认用户数据存放在 `%LOCALAPPDATA%\yi-code\data`（可通过环境变量 `YI_CODE_DATA_DIR` 或 `yi --data-dir` 指定独立目录）。

## <img src="assets/readme/sec-shield.svg" alt="" align="absmiddle"> 开源协议与致谢

- 本项目基于 **[Apache License 2.0](LICENSE)** 开源。
- 桌面基础组件与早期项目导航参考了 [CodeAny](https://github.com/codeany-ai/codeany) 与 `gpui-kit`。
