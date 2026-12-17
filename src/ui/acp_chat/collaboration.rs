use super::*;
use crate::store::{Completion, TaskState};
use anyhow::{Result, anyhow};

impl Chat {
    pub(super) fn can_receive_notification(&self) -> bool {
        self.phase == Phase::Idle
            && self.active_turn.is_none()
            && self.cli_job.is_none()
            && self.permissions.is_empty()
            && self.questions.is_empty()
    }
}

impl Chats {
    pub(in crate::ui) fn message_queues(&mut self) -> Result<&mut MessageQueues> {
        self.queues.as_mut().map_err(|error| anyhow!("{error}"))
    }

    pub(in crate::ui) fn notification_turn(&self, slug: &str) -> bool {
        self.tasks
            .get(slug)
            .is_some_and(|chat| chat.notification_turn.is_some() && chat.active_turn.is_some())
    }
}

impl Workspace {
    pub(in crate::ui) fn resume_pending_dispatches(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(queues) = &self.chats.queues else {
            return;
        };
        let pending: Vec<_> =
            queues
                .pending_callbacks()
                .filter(|(target, id, resume)| {
                    *resume
                        && !self.ui_state.background_sessions.contains_key(*target)
                        && queues
                            .get(target)
                            .and_then(|queue| queue.front())
                            .is_some_and(|first| first.id == *id)
                        && self.view.library.session_workspace(target).is_some_and(
                            |(_, _, session)| {
                                !session.archived && self.settings.can_use_provider(session.agent)
                            },
                        )
                })
                .map(|(slug, ..)| slug.to_owned())
                .collect();
        for target in pending {
            self.resume_cli_queue(&target, w, cx);
        }
    }

    fn callback_result(
        &self,
        target: &str,
        id: Uuid,
        queues: &MessageQueues,
    ) -> Option<Completion> {
        if self.ui_state.background_sessions.contains_key(target) {
            return None;
        }
        if let Some(chat) = self.chats.tasks.get(target)
            && chat.message_replies.contains(id)
        {
            return chat
                .message_replies
                .completion(id, chat.models.as_ref().map(|m| m.current_name()));
        }
        if queues
            .get(target)
            .is_some_and(|messages| messages.iter().any(|item| item.id == id))
        {
            return None;
        }
        Some(Completion {
            state: TaskState::Cancelled,
            summary: "任务已移出队列或执行中断".into(),
            model: None,
        })
    }

    pub(super) fn save_callback_results(&mut self) -> Result<()> {
        let Ok(queues) = &self.chats.queues else {
            return Ok(());
        };
        let failed: Vec<_> = queues
            .pending_callbacks()
            .filter_map(|(target, id, resume)| {
                if !resume
                    || self.ui_state.background_sessions.contains_key(target)
                    || !queues
                        .get(target)?
                        .front()
                        .is_some_and(|first| first.id == id)
                {
                    return None;
                }
                let chat = self.chats.tasks.get(target)?;
                if chat.phase != Phase::Offline
                    || chat.cli_job.is_some()
                    || chat.message_replies.contains(id)
                {
                    return None;
                }
                Some((target.to_owned(), id, chat.error.clone()?))
            })
            .collect();
        for (target, id, error) in failed {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                chat.message_replies.start(id, None);
                chat.message_replies
                    .finish(vec![id], &[], ReplyOutcome::Failed(error));
            }
        }
        let results = queues
            .pending_callbacks()
            .filter_map(|(slug, id, _)| {
                self.callback_result(slug, id, queues)
                    .map(|result| (id, result))
            })
            .collect();
        self.chats.message_queues()?.complete_callbacks(results)
    }

    pub(in crate::ui) fn drive_notifications(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.chats.callback_retry {
            return;
        }
        if let Err(error) = self.save_callback_results() {
            self.chats.callback_retry = true;
            self.push_notice(
                notices::NoticeLevel::Error,
                format!("保存协作结果失败，稍后重试。{error:#}"),
                cx,
            );
            cx.spawn_in(w, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update_in(cx, |s, w, cx| {
                    s.chats.callback_retry = false;
                    s.drive_notifications(w, cx);
                    s.archive_finished_helpers(cx);
                });
            })
            .detach();
            return;
        }
        if self.pending_command.is_some() {
            return;
        }
        let Ok(queues) = &self.chats.queues else {
            return;
        };
        for source in queues.ready_notifications() {
            let Some((_, _, task)) = self.view.library.session_workspace(&source) else {
                continue;
            };
            if !task.is_open()
                || !self.settings.can_use_provider(task.agent)
                || self.ui_state.background_sessions.contains_key(&source)
            {
                continue;
            }
            let chat = self.chats.tasks.get(&source);
            if chat.is_none_or(|chat| chat.phase == Phase::Offline && chat.error.is_none()) {
                self.open_chat(&source, w, cx);
            } else if chat.is_some_and(Chat::can_receive_notification) {
                self.resume_cli_queue(&source, w, cx);
            }
        }
    }
}
