---
name: yi-code
description: 在 yi-code 中查找工作区、模型和会话，操作工作台，管理群聊协作、Bot 或记忆时使用。
---

# 操作 yi-code 工作台

用 `yi_status` 读取调用者身份 `identity`。`status` 描述前台窗口，用户可能已切到别处。用 `yi_catalog` 查工作区 ID，用 `yi_provider_models` 查供应商实际提供的模型 ID 和参数。

## 会话和 Bot

普通任务在当前会话完成，内部辅助可用原生子代理。用户指定智能体、模型、Bot 或要求异步、多线程协作时，读取 `yi-orchestration` 并使用工作台协作。协作会话默认禁止再创建会话，只有用户明确要求多层分工时才由发起者在创建时传 `allow_delegation: true`。

- 用 `yi_session_list` 的 `parent` 精确查找指定父会话的直接协助，可叠加 `workspace`、`side_chat`、`archived` 和 `since`（如 `7d`、`24h`、`2026-12-14` 或 RFC3339，按最近活跃时间 `updated_at` 筛选并倒序排列）。用 `queue_count`、`pending_approvals`、`pending_questions`、`has_draft` 检查待办。用 `yi_session_read` 读已加载历史、离线本地缓存或已保存的协助记录，也可传 `since` 仅读取指定时间之后的消息。
- 用 `yi_session_create` 一次传入智能体、模型和首条任务 `text`。默认使用调用者的工作区。向已有会话追加任务用 `yi_session_send`。
- 用户要求“新开一个独立会话 / 新建项目或工作区并在其中独立开展工作”且无需回传汇总时，给 `yi_session_create` 传 `standalone: true`（省略 `notify` 和 `batch`），将其作为目标工作区的常规标签页会话创建（不进入协作面板、不自动归档、也不会回传唤醒当前会话）。
- 派发需要分工汇总的单项协作任务时，给 `yi_session_create`、`yi_session_send` 或 `yi_bot_run` 传 `notify: true`。检查 `notify_registered`，保留 `session_id`、`message_id` 和 `notification_id`，然后可以结束当前轮次，继续接受用户消息。普通消息省略回传参数。
- 多任务合并汇报时传相同的 `batch` 名称，自动启用回传。收到全部派发回执后调用一次 `yi_session_batch_close`，例如 `{"batch":"review"}`。核对 `task_count`。工作台会在所有任务完成、失败或取消后自动发起一轮汇总。收批后可复用名称。
- 收到 `yi.session.result` 时按原消息 ID 核对各项结果，向用户汇报，避免自动回信或重复派发。需要核实详情时用 `yi_session_wait`，将 `session_id` 传给 `id`。需要人工审批或回答时交给用户。
- 用 `yi_bot_list` 查全局 Bot。`yi_bot_run` 会启动该 Bot 的预设任务。它和 `yi_session_create` 都返回 `helper_for` 和 `side_chat`。后台协助会话在最后一轮成功且队列清空后自动归档，仍可查询结果。

## 定时任务

- 用 `yi_schedule_list` 查询现有定时任务，用 `yi_schedule_show` 查看配置与最近执行记录。
- 用 `yi_schedule_save` 新建或更新定时任务：调度规则五选一（`once`、`every`、`daily`、`weekly`、`cron`），目标四选一（`agent`、`bot`、`session`、`group`）。新建默认启用，Bot 目标可省略 `text` 以沿用 Bot 默认提示词。
- 用 `yi_schedule_toggle` 启用或暂停，用 `yi_schedule_run` 立即手动触发一次，用 `yi_schedule_delete` 删除。

## 群聊和记忆

- 普通会话可用 `yi_group_create` 创建群聊并添加首位成员，用 `yi_group_add` 添加其余成员（均支持直接传 `model`、`effort`、`speed`、`host`），再用 `yi_group_send` 发送开题或消息（支持 `@讨论`、`@全体`、`@成员名` 或 `to` / `all`）。用 `yi_group_list`、`yi_group_show`、`yi_group_read` 查看群聊、成员和公开记录。
- 群成员会话仅能访问所在群：用 `yi_group_list` 查所在群，`yi_group_show` 查成员 slug，`yi_group_read` 查公开发言，当前轮次中用 `yi_group_send` 的 `to` 指定其他成员；需要用户决策时用 `@我 正文` 提醒。
- 用 `yi_memory_search` 搜索目标记忆。用 `yi_memory_write` 新增，更新时附带刚查到的 `index`。跨项目偏好用 `global`，当前项目规范用 `project`，当前 Bot 专属信息用 `self`。其他目标用 `memory targets` 查 `project:KEY` 或 Bot UUID。每份记忆上限 200 行。

## 系统流程图

- 用户要求画系统流程图、业务流程或梳理模块流转时，优先调用 `yi_flow_write`（CLI：`& $env:YI_CODE_CLI flow write --text "..." --json`，大文本用 `--file <路径>` 或 `--file -`），写入后会自动打开右侧「系统流程图」面板展示。
- 需要了解当前流程图或读取用户在右侧面板中的任何调整（含节点增删改、类型切换、分支条件/去向变更、拖拽偏移、页面增删/重命名及统一 diff）时，调用 `yi_flow_read`（CLI：`flow read --json`，仅看变更可加 `--changes-only`）。
- 切换、删除页面或将当前状态确认为新基线时，使用 `flow select --page <名或序号>`、`flow delete`、`flow baseline`。

## 低频命令

PowerShell 中通过 `& $env:YI_CODE_CLI <命令> --json` 调用，先核对 `ok` 再读取 `result`。用 `& $env:YI_CODE_CLI <命令> --help` 查参数。只执行用户授权的操作，审批交给用户。

- `session list --parent <会话ID> --archived` 查询指定会话发起的全部协助。`session archive <ID1> [ID2 ...]` 批量归档后检查 `archived` 和 `skipped` 中的逐项原因。手动归档有结果的协助会话后仍可查回执。
- 恢复归档会话用 `session restore <ID>`，加载历史用 `session connect <ID>`，调整模型用 `session config <ID> --model <值>`。
- `session queue` 查看待发消息，`session resume` 继续暂停队列，`panel open side-chat` 打开协作面板。
- CLI 的 `session new`、`session send` 和 `bot run` 用 `--notify` 登记回传，或用 `--batch review` 汇总多项任务，最后执行 `session batch-close review`。
- `group wait <群ID> <轮次ID> --timeout 0` 查询群聊进度；普通会话还可用 `group open`、`group host`、`group rename`、`group remove`、`group stop` 和 `group member show/rename/config`（禁止切权限模式）。删除群聊、草稿、提醒标记与成员审批交给用户。
- 工作树、变更、文件和面板操作分别查 `workspace`、`git`、`file`、`panel` 的帮助。
