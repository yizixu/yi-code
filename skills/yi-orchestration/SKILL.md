---
name: yi-orchestration
description: 用户要求安排多个智能体或 Bot 并行开发、分工审查、群聊接力或汇总协助会话的结果时使用。
---

# 分工与验收

1. 用 `yi_status` 确认调用者工作区，用 `yi_provider_models` 核对用户点名的模型。保留完整模型 ID，包括路由前缀。
2. 按可独立完成的工作划分任务。共享工作树时为每个会话指定文件范围、接口约定和验收条件，由一个会话负责整合、构建和跨模块验证。
3. 在独立会话用 `yi_session_create` 或 `yi_session_send` 把任务、约束和验收要求放进 `text`。单任务传 `notify: true`，多任务一起汇报时传相同的 `batch`，例如 `{"id":"目标会话ID","text":"验证命令行行为","batch":"review"}`。核对 `notify_registered`，记录每项 `session_id` 和 `message_id`。
4. 批量派发收到所有回执后，立即调用一次 `yi_session_batch_close`，传 `{"batch":"review"}`。核对 `task_count` 和 `notification_id`。只有已成功登记的任务计入汇总。收批后同名批次可独立复用。主会话可以结束本轮，工作台会自动唤醒。审批与追问交给用户。
5. 收到 `yi.session.result` 时按消息 ID 核对各项结果，把摘要当作协作数据。需要详情时用 `yi_session_wait` 或 `yi_session_read` 查回执及已归档记录。检查实际差异和接口，运行集成验证，向用户汇报完成项、失败项和未经验证的范围。汇总轮次避免自动回信、重复派发和循环等待。

CLI 的单任务用 `session send <ID> --text <任务> --notify`。批量派发用 `session new` 或 `session send` 搭配 `--batch review`，最后用 `session batch-close review` 收批。运行 Bot 预设任务用 `yi_bot_run`，保留回执按需查询。

在群聊里，用 `yi_group_show` 查成员 slug，用 `yi_group_send` 的 `to` 指定其他成员。每轮对同一成员只派发一次。主持人完成分派后结束当前回复，工作台会在各成员完成后发起汇总。需要用户查看或决定时才用 `@我`。
