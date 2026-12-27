use super::*;
use crate::collaboration::{self as shared, CallbackSession, Notification, SessionState};
use anyhow::{Result, anyhow};

impl Chat {
    fn collaboration_state(&self, agent: Agent) -> SessionState<'_> {
        SessionState {
            core: Some(&self.core),
            active_turn: self.active_turn.is_some(),
            can_steer: self.can_steer(agent),
            active_turn_id: self.core.active_turn_id(),
            configuring: self.cli_job.is_some(),
            has_error: self.error.is_some(),
            helper_finished: self.helper_finished,
            ..Default::default()
        }
    }

    pub(super) fn can_receive_notification(&self) -> bool {
        self.collaboration_state(Agent::AntigravityChat)
            .notification()
            == Some(Notification::Resume)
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

    pub(in crate::ui) fn active_turn_id(&self, slug: &str) -> Option<Uuid> {
        self.tasks
            .get(slug)
            .and_then(|chat| chat.core.active_turn_id())
    }
}

impl Workspace {
    pub(super) fn collaboration_state(&self, slug: &str) -> SessionState<'_> {
        let agent = self
            .view
            .library
            .session_workspace(slug)
            .map_or(Agent::AntigravityChat, |(_, _, task)| task.agent);
        SessionState {
            rejoining: self.ui_state.background_sessions.contains_key(slug),
            ..self
                .chats
                .tasks
                .get(slug)
                .map(|chat| chat.collaboration_state(agent))
                .unwrap_or_default()
        }
    }

    pub(in crate::ui) fn resume_pending_dispatches(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(queues) = &self.chats.queues else {
            return;
        };
        let pending = shared::pending_dispatches(
            queues,
            &self.view.library,
            |agent| self.settings.can_use_provider(agent),
            |slug| self.collaboration_state(slug),
        );
        for target in pending {
            self.resume_cli_queue(&target, w, cx);
        }
    }

    pub(super) fn save_callback_results(&mut self) -> Result<()> {
        let Ok(queues) = &mut self.chats.queues else {
            return Ok(());
        };
        shared::save_callback_results(
            queues,
            &self.ui_state.background_sessions,
            &mut self.chats.tasks,
            |chat| {
                Some(CallbackSession {
                    core: &mut chat.core,
                    model: chat.models.as_ref().map(|m| m.current_name()),
                    startup_error: if chat.cli_job.is_none() {
                        chat.error.as_deref()
                    } else {
                        None
                    },
                })
            },
        )
    }

    pub(in crate::ui) fn drive_notifications(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.chats.callback_retry {
            return;
        }
        if let Err(error) = self.save_callback_results() {
            self.chats.callback_retry = true;
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!(
                    "Failed to save collaboration results; retrying shortly. {error:#}",
                    "保存协作结果失败，稍后重试。{error:#}"
                ),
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
        let notifications = shared::notifications(
            queues,
            &self.view.library,
            |agent| self.settings.can_use_provider(agent),
            |slug| self.collaboration_state(slug),
        );
        for (source, action) in notifications {
            match action {
                Notification::Open => self.open_chat(&source, w, cx),
                Notification::Resume => self.resume_cli_queue(&source, w, cx),
                Notification::Steer(id) => self.steer_queued_notification(&source, id, cx),
            }
        }
    }

    fn steer_queued_notification(&mut self, slug: &str, id: Uuid, cx: &mut Context<Self>) {
        let Some((_, _, session)) = self.view.library.session_workspace(slug) else {
            return;
        };
        let agent = session.agent;
        if !session.is_open() || !self.settings.can_use_provider(agent) {
            return;
        }
        let sent = {
            let (Some(chat), Ok(queues)) = (self.chats.tasks.get_mut(slug), &mut self.chats.queues)
            else {
                return;
            };
            if !chat.can_steer(agent) {
                return;
            }
            let Ok(index) = queues.position(slug, id) else {
                return;
            };
            chat.send_queued_auto_steer(queues, slug, index)
        };
        if sent {
            self.chats.sync_collaboration_rows(slug);
            if let Some(chat) = self.chats.tasks.get_mut(slug) {
                chat.sync_transcript();
            }
            if agent == Agent::AntigravityChat {
                self.sync_antigravity_subagents(slug, cx);
            }
            cx.notify();
        }
    }
}
