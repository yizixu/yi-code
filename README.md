![yi-code](assets/readme/logo.svg)

# yi-code

**基于 Rust 与 GPUI 构建的本地多智能体开发工作台**

[![Website](https://img.shields.io/badge/Website-yicode.dev-6366F1?style=flat-square)](https://yicode.dev)
[![Platform](https://img.shields.io/badge/Platform-Windows_x64_%7C_macOS_Intel-18181B?style=flat-square)](https://yicode.dev/#release)
[![Rust](https://img.shields.io/badge/Built_with-Rust_%2B_GPUI-DEA584?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![License](https://img.shields.io/badge/License-Apache--2.0-818CF8?style=flat-square)](LICENSE)

`yi-code` 将多种主流 AI 编程智能体统一到同一原生桌面工作台中。直接调用本机官方 CLI / ACP 进程，**不经过任何第三方中转服务**，完整复用你自己的账号登录态、订阅额度与安全规则。支持 Git 工作树并行开发、异步分工汇总、多模型群聊会诊、代码质量体检以及关窗续跑与手机续聊。

![](assets/readme/sec-rocket.svg) **[官方网站 yicode.dev](https://yicode.dev)** · ![](assets/readme/sec-download.svg) **[下载安装包](https://yicode.dev/#release)** · ![](assets/readme/feat-mobile.svg) **[移动端文档](mobile/README.md)** · ![](assets/readme/sec-shield.svg) **[Apache-2.0 协议](LICENSE)**

---

## ![](assets/readme/sec-sparkles.svg) 核心特性

| 能力 | 说明 |
| :--- | :--- |
| ![](assets/readme/feat-collab.svg) **多智能体并行与协作** | 同一项目同时驱动多个智能体；内置异步派单、批次汇总、第二意见、双模型会诊与标准交接工作流。 |
| ![](assets/readme/feat-group.svg) **多 Bot 群聊圆桌** | 自由组合专属人设 Bot，支持 `@成员` 点名、`@全体` 并行审查、`@讨论` 顺序接力与主持人自动总结。 |
| ![](assets/readme/feat-git.svg) **Git 工作树与差异审查** | 每个工作区可绑定独立 Git Worktree，多任务改代码互不干扰；内置逐行 Diff 审查、暂存与提交核验。 |
| ![](assets/readme/feat-quality.svg) **四维 AI 代码体检** | 内置代码可维护性热力图（Treemap）与风险榜单，直观定位超大文件、复杂结构与高风险模块。 |
| ![](assets/readme/feat-browser.svg) **内置浏览器与圈选标注** | 集成网页预览与本地开发端口调试，支持 `Ctrl+Shift+X` 元素吸附、区域框选和涂鸦一键带入对话。 |
| ![](assets/readme/feat-terminal.svg) **原生终端与 `@` 引用** | 内置 Ghostty VT 终端；输入框键入 `@` 即可精准关联文件、Git 变更、历史会话、消息、模型与记忆。 |
| ![](assets/readme/feat-mobile.svg) **关窗续跑与手机续聊** | 会话运行于独立引擎 `yi`，关闭桌面窗口任务照常推进；手机扫码即可远程查看进度与继续对话。 |
| ![](assets/readme/feat-schedule.svg) **定时任务、记忆与扩展** | 支持 Cron 定时自动执行、三级长期记忆（全局 / 项目 / Bot），以及 `SKILL.md` 技能和本地/远程 MCP 服务。 |

---

## ![](assets/readme/sec-agents.svg) 支持的智能体

所有智能体均以本机子进程直连运行，可在 **设置 → 供应商** 中一键安装或检测登录状态：

| 智能体 | 接入方式 | 安装与认证 |
| :--- | :--- | :--- |
| ![](assets/readme/ag-codex.svg) **Codex** | OpenAI 官方 CLI / App Server | 支持一键安装 `@openai/codex` 或复用本机 `codex` |
| ![](assets/readme/ag-antigravity.svg) **Antigravity** | Google 官方 CLI（ACP 协议 + 签名校验） | 安装官方客户端至 `%LOCALAPPDATA%\agy\bin\agy.exe` 并完成登录 |
| ![](assets/readme/ag-opencode.svg) **OpenCode** | ACP 协议（`opencode acp`） | 支持一键安装 `@opencode/cli`，通过 `opencode auth login` 配置模型 |
| ![](assets/readme/ag-codebuddy.svg) **CodeBuddy** | ACP 协议（`codebuddy --acp`） | 支持一键安装 `@tencent-ai/codebuddy-code`，在官方窗口登录 |
| ![](assets/readme/ag-pi.svg) **Pi** | 本机 CLI 接入 | 检测并复用本机已安装的 `pi` 运行时 |

---

## ![](assets/readme/sec-download.svg) 下载与安装

前往官网 **[yicode.dev](https://yicode.dev/#release)** 获取经 Ed25519 签名校验的安装包（当前测试渠道已上线 `v0.4.0-beta.1`）：

- ![](assets/readme/os-windows.svg) **Windows x64**（Windows 10 1809+）：运行 [`yi-code-Setup-0.4.0-beta.1.exe`](https://download.yicode.dev/yi-code-Setup-0.4.0-beta.1.exe)，免管理员权限安装，自动配置桌面快捷方式与 `yi` 命令。
- ![](assets/readme/os-macos.svg) **macOS Intel**（macOS 14+）：打开 [`yi-code-0.4.0-beta.1-macos-intel.dmg`](https://download.yicode.dev/yi-code-0.4.0-beta.1-macos-intel.dmg)，将 `yi-code.app` 拖入 `Applications`。

> [!TIP]
> 在 **设置 → 关于 → 软件更新** 中可切换 **稳定**（仅正式版）或 **测试**（含 Beta 预发布版）渠道。客户端自动校验 Ed25519 签名与 SHA-256 摘要，Windows 支持一键热更新并重启。

---

## ![](assets/readme/sec-rocket.svg) 快速上手

1. **配置供应商**：打开 **设置 → 供应商**，启用你常用的智能体并完成官方账号登录。
2. **创建项目与工作区**：按 `Ctrl+O` 添加本地代码仓库；为并行需求创建独立 **Git 工作树**，避免分支互相污染。
3. **发起对话与协作**：按 `Ctrl+N` 新建会话，用 `@` 引用文件或 Git 差异，用 `/` 调用技能；需要多模型配合时，直接让当前智能体发起**异步分工、代码审查、第二意见或委员会会诊**。
4. **核对变更与多端接力**：通过右侧面板查看 **差异审查**（`Ctrl+2`）、**终端**（`Ctrl+3`）、**协作任务**（`Ctrl+4`）或 **代码质量**（`Ctrl+6`）；外出时在 **设置 → 移动端** 扫码即可用手机继续跟进。

```mermaid
flowchart LR
    UI["桌面工作台 (GPUI)"] <--> Engine["独立引擎 (yi / yi-engine)"]
    Mobile["手机 / Web 工作台"] <--> Engine
    CLI["yi CLI / 托管 MCP"] <--> Engine
    Engine --> Agents["Codex · Antigravity · OpenCode · CodeBuddy · Pi"]
    Engine --> Context["Git 工作树 · 长期记忆 · 定时任务 · Skills & MCP"]
```

---

## ![](assets/readme/sec-keyboard.svg) 常用快捷键

| 快捷键 | 功能 | 快捷键 | 功能 |
| :--- | :--- | :--- | :--- |
| `Ctrl+O` | 添加本地项目 | `Ctrl+1` | 切换 **文件** 面板 |
| `Ctrl+N` | 新建会话 | `Ctrl+2` | 切换 **Git 审查** 面板 |
| `Ctrl+J` | 跳转到下一个待审批 / 待处理会话 | `Ctrl+3` | 切换 **终端** 面板 |
| `Ctrl+L` / `F6` | 聚焦消息输入框 / 聚焦终端 | `Ctrl+4` | 切换 **协作** 面板 |
| `Ctrl+Enter` | 发送消息或在生成途中实时插话 | `Ctrl+5` | 切换 **内置浏览器** 面板 |
| `Ctrl+Shift+X` | 网页元素 / 区域圈选标注并带入会话 | `Ctrl+6` | 切换 **代码质量** 面板 |

---

## ![](assets/readme/sec-terminal.svg) 命令行与无窗口引擎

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

---

## ![](assets/readme/sec-layers.svg) 项目结构

```text
yi-code/
├── src/              # GPUI 原生桌面工作台（聊天、Git 审查、终端、浏览器、代码质量面板）
├── crates/
│   ├── engine/       # 独立无窗口引擎、yi 命令行与内置 MCP 服务
│   └── session/      # 纯 Rust 会话状态机、跨进程协议与定时调度核心库
├── mobile/           # 移动端界面（Android / iOS / 鸿蒙 / Web）与 HTTPS 配对网关
├── skills/           # 内置多智能体协作、代码审查、第二意见、会诊与交接技能
├── website/          # 官方网站 (yicode.dev) 与跨平台打包、Ed25519 签名发布脚本
└── assets/           # 品牌矢量标识与界面图标资源
```

---

## ![](assets/readme/sec-wrench.svg) 源码构建

**环境要求**：Rust `1.98.1`（Windows 需 MSVC + Windows SDK `fxc.exe` / `rc.exe`；macOS Intel 需 macOS 14+ 与 Xcode Command Line Tools）。

```powershell
# 编译桌面工作台 (yi-code) 与独立引擎 CLI (yi)
cargo build --release --locked --bins

# 代码格式、静态检查与全工作区测试
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=2
```

默认用户数据存放在 `%LOCALAPPDATA%\yi-code\data`（可通过环境变量 `YI_CODE_DATA_DIR` 或 `yi --data-dir` 指定独立目录）。

---

## ![](assets/readme/sec-shield.svg) 开源协议与致谢

- 本项目基于 **[Apache License 2.0](LICENSE)** 开源。
- 桌面基础组件与早期项目导航参考了 [CodeAny](https://github.com/codeany-ai/codeany) 与 `gpui-kit`。
