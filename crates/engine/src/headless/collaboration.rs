use super::*;
use crate::collaboration::{self as shared, CallbackSession, Notification, SessionState};
use crate::store::CallbackRequest;

impl Host {
    pub(super) fn in_notification_turn(&self, sender: Option<&str>) -> bool {
        sender
            .and_then(|slug| self.chats.get(slug))
            .is_some_and(|chat| chat.notification_turn && chat.core.phase.is_running())
    }

    pub(super) fn callback_request(
        &self,
        sender: Option<&str>,
        notify: bool,
        batch: Option<String>,
    ) -> Result<Option<CallbackRequest>> {
        let origin_turn = sender
            .and_then(|source| self.chats.get(source))
            .and_then(|chat| chat.core.active_turn_id());
        commands::callback_request(
            &self.store.library,
            sender,
            notify,
            batch,
            self.in_notification_turn(sender),
            origin_turn,
        )
    }

    pub(super) fn collaboration_state(&self, slug: &str) -> SessionState<'_> {
        let chat = self.chats.get(slug);
        SessionState {
            core: chat.map(|chat| &chat.core),
            rejoining: self.handoff.background_sessions.contains_key(slug)
                || chat.is_some_and(|chat| chat.rejoining),
            active_turn: chat.is_some_and(|chat| chat.core.phase.is_running()),
            can_steer: chat.is_some_and(session::Chat::can_steer),
            active_turn_id: chat.and_then(|chat| chat.core.active_turn_id()),
            configuring: chat
                .is_some_and(|chat| chat.config_job.is_some() || !chat.configs.is_empty()),
            has_error: chat.is_some_and(|chat| chat.turn.last_error.is_some()),
            helper_finished: chat.is_some_and(|chat| chat.helper_finished),
        }
    }

    pub(super) fn resume_pending_dispatches(&mut self) {
        let pending = shared::pending_dispatches(
            &self.queues,
            &self.store.library,
            |agent| self.settings.providers.enabled(agent),
            |slug| self.collaboration_state(slug),
        );
        for slug in pending {
            if let Err(error) = self.resume_collaboration(&slug) {
                eprintln!(
                    "{}",
                    crate::tf!(
                        "Failed to resume helper task {slug}: {error:#}",
                        "恢复协助任务 {slug} 失败：{error:#}"
                    )
                );
            }
        }
    }

    fn resume_collaboration(&mut self, slug: &str) -> Result<()> {
        self.connect(slug)?;
        self.chats
            .get_mut(slug)
            .context(t("Helper session not found", "找不到协助会话"))?
            .resume(slug, &mut self.queues)
    }

    pub(super) fn collect_callback_results(&mut self) -> Result<()> {
        shared::save_callback_results(
            &mut self.queues,
            &self.handoff.background_sessions,
            &mut self.chats,
            |chat| {
                if chat.rejoining {
                    return None;
                }
                Some(CallbackSession {
                    core: &mut chat.core,
                    model: chat.config.models.as_ref().map(|m| m.current_name()),
                    startup_error: chat.turn.last_error.as_deref(),
                })
            },
        )
    }

    pub(super) fn drive_notifications(&mut self) -> Result<()> {
        self.collect_callback_results()?;
        let notifications = shared::notifications(
            &self.queues,
            &self.store.library,
            |agent| self.settings.providers.enabled(agent),
            |slug| self.collaboration_state(slug),
        );
        let mut delivery = Ok(());
        for (source, action) in notifications {
            let result = match action {
                Notification::Open | Notification::Resume => self.resume_collaboration(&source),
                Notification::Steer(id) => match self.chats.get_mut(&source) {
                    Some(chat) => chat.steer_notification(&source, &mut self.queues, id),
                    None => Ok(()),
                },
            };
            delivery = delivery.and(result.with_context(|| {
                crate::tf!(
                    "Failed to deliver collaboration result to {source}",
                    "投递协作结果到 {source} 失败"
                )
            }));
        }
        delivery.and(self.archive_finished_helpers())
    }
}
