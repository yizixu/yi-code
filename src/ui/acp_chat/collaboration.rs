use super::*;
use anyhow::{Result, anyhow};

impl Chat {
    pub(super) fn can_receive_notification(&self) -> bool {
        self.core.can_receive_notification() && self.active_turn.is_none() && self.cli_job.is_none()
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
                .filter(|task| task.should_resume(queues))
                .map(|task| &task.session_id)
                .filter(|target| {
                    !self.ui_state.background_sessions.contains_key(*target)
                        && self.view.library.session_workspace(target).is_some_and(
                            |(_, _, session)| {
                                !session.archived && self.settings.can_use_provider(session.agent)
                            },
                        )
                })
                .cloned()
                .collect();
        for target in pending {
            self.resume_cli_queue(&target, w, cx);
        }
    }

    pub(super) fn save_callback_results(&mut self) -> Result<()> {
        let Ok(queues) = &mut self.chats.queues else {
            return Ok(());
        };
        let results = queues
            .pending_callbacks()
            .filter(|task| {
                !self
                    .ui_state
                    .background_sessions
                    .contains_key(&task.session_id)
            })
            .filter_map(|task| {
                let result = match self.chats.tasks.get_mut(&task.session_id) {
                    Some(chat) => {
                        let model = chat.models.as_ref().map(|m| m.current_name());
                        let startup_error = if chat.cli_job.is_none() {
                            chat.error.as_deref()
                        } else {
                            None
                        };
                        task.completion(queues, Some(&mut chat.core), model, startup_error)
                    }
                    None => task.completion(queues, None, None, None),
                };
                result.map(|result| (task.message_id, result))
            })
            .collect();
        queues.complete_callbacks(results)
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
            if chat.is_none_or(|chat| chat.core.phase == Phase::Offline && chat.error.is_none()) {
                self.open_chat(&source, w, cx);
            } else if chat.is_some_and(Chat::can_receive_notification) {
                self.resume_cli_queue(&source, w, cx);
            }
        }
    }
}
