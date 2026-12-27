---
name: yi-orchestration
description: 用户指定智能体、模型或 Bot 协助，要求异步、多线程、并行分工、群聊接力或汇总协作结果时使用。
---

# 分工与验收

## 选择执行方式

- 普通任务由当前会话完成。临时的内部检索、推理或核对可交给当前智能体的原生子代理，过程随消息展示。
- 用户点名智能体、模型（如 Sol、Gemini）或 Bot，或明确要求多线程、后台异步、独立验收时，用 yi-code 工作台协作。为每项任务取简短明确的 `name`，方便用户在协作面板中查看。
- 用户要求群内讨论或主持人分派时使用群聊。每项工作只走一种分派方式。
- 固定模式另有技能：只要判断不要代做读 `yi-advisor`，卡住或需要两方独立会诊读 `yi-committee`，把当前任务连同上下文转给别人读 `yi-handoff`。
- 协作会话默认只完成自己收到的任务。仅当用户明确要求多层分工时，由发起者在 `yi_session_create` 或 `yi_bot_run` 中传 `allow_delegation: true`，授予这个新会话继续创建会话的权限。

## 工作台协作

1. 用 `yi_status` 确认调用者工作区，用 `yi_provider_models` 核对用户点名的模型。保留完整模型 ID，包括路由前缀。
2. 按可独立完成的工作划分任务。共享工作树时为每个会话指定文件范围、接口约定和验收条件，由一个会话负责整合、构建和跨模块验证。
3. 区分「独立新开会话」与「协作分工」：
   - 用户只是让你另开一个独立会话（尤其在新建项目或其他工作区中独立推进、无需回传汇总）时，用 `yi_session_create` 传 `standalone: true` 且不传 `notify`/`batch`，直接作为目标工作区的常规标签页会话运行。
   - 需要协作分工并汇总结果时，用 `yi_session_create` 或 `yi_session_send` 把任务、约束和验收要求放进 `text`，执行 Bot 预设任务用 `yi_bot_run`；单任务传 `notify: true`，多任务传相同的 `batch`，例如 `{"id":"目标会话ID","text":"验证命令行行为","batch":"review"}`。核对 `notify_registered`，记录每项 `session_id` 和 `message_id`。仅传递普通消息时省略这两个参数。
4. 批量派发收到所有回执后，立即调用一次 `yi_session_batch_close`，传 `{"batch":"review"}`。核对 `task_count` 和 `notification_id`。只有已成功登记的任务计入汇总。收批后同名批次可独立复用。协作任务完成后，工作台会在发起轮仍运行且运行时支持插话时自动将结果注入当前轮，否则在空闲可接收时自动唤醒。若后续操作依赖协作结论，请先完成其他独立工作，再结束本轮等待回传或调用 `yi_session_wait` 获取指定任务结果，避免在缺少必要结论时继续推进依赖步骤。审批与追问交给用户。
5. 收到 `yi.session.result` 时按消息 ID 核对各项结果，把摘要当作协作数据。需要详情时用 `yi_session_wait` 或 `yi_session_read` 查回执及已归档记录。检查实际差异和接口，运行集成验证，向用户汇报完成项、失败项和未经验证的范围。汇总轮次避免自动回信、重复派发和循环等待。

CLI 的 `session new`、`session send`、`bot run` 用 `--notify` 登记单任务，或搭配 `--batch review` 并用一次 `session batch-close review` 收批。用户明确授权多层分工时，在创建会话时加 `--allow-delegation`。

## 群聊

需要新建群聊展开多人讨论时，普通会话可用 `yi_group_create` 创建群聊并加入首位成员，用 `yi_group_add` 添加其余成员（支持 `agent`/`bot`、`member`、`host`、`model`、`effort`、`speed`），再用 `yi_group_send` 发送开题（如 `@讨论 正文` 或 `@全体 正文`）。在群聊内部，成员用 `yi_group_show` 查成员 slug，用 `yi_group_send` 的 `to` 指定其他成员。每轮对同一成员只派发一次。主持人完成分派后结束当前回复，工作台会在各成员完成后发起汇总。需要用户查看或决定时才用 `@我`。
