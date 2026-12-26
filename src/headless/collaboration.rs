use super::*;
use crate::store::CallbackRequest;

impl Host {
    pub(super) fn callback_request(
        &self,
        sender: Option<&str>,
        notify: bool,
        batch: Option<String>,
    ) -> Result<Option<CallbackRequest>> {
        let notification_turn = sender
            .and_then(|source| self.chats.get(source))
            .is_some_and(|chat| chat.notification_turn);
        commands::callback_request(
            &self.store.library,
            sender,
            notify,
            batch,
            notification_turn,
        )
    }

    pub(super) fn resume_pending_dispatches(&mut self) {
        let pending: Vec<_> = self
            .queues
            .pending_callbacks()
            .filter(|task| task.should_resume(&self.queues))
            .filter(|task| {
                !self.chats.contains_key(&task.session_id)
                    && self.available(&task.session_id).is_ok()
            })
            .map(|task| task.session_id.clone())
            .collect();
        for slug in pending {
            match self.connect(&slug) {
                Ok(chat) => chat.send_on_connect = true,
                Err(error) => eprintln!("恢复协助任务 {slug} 失败：{error:#}"),
            }
        }
    }

    pub(super) fn save_callback_results(&mut self) -> Result<()> {
        let results = self
            .queues
            .pending_callbacks()
            .filter(|task| {
                !self
                    .handoff
                    .background_sessions
                    .contains_key(&task.session_id)
            })
            .filter_map(|task| {
                let result = match self.chats.get_mut(&task.session_id) {
                    Some(chat) => {
                        let model = chat.config.models.as_ref().map(|m| m.current_name());
                        task.completion(
                            &self.queues,
                            Some(&mut chat.core),
                            model,
                            chat.turn.last_error.as_deref(),
                        )
                    }
                    None => task.completion(&self.queues, None, None, None),
                };
                result.map(|result| (task.message_id, result))
            })
            .collect();
        self.queues.complete_callbacks(results)
    }

    pub(super) fn drive_notifications(&mut self) -> Result<()> {
        self.save_callback_results()?;
        for source in self.queues.ready_notifications() {
            if !self.available(&source).is_ok_and(|task| task.is_open()) {
                continue;
            }
            match self.chats.get_mut(&source) {
                None => self.connect(&source)?.send_on_connect = true,
                Some(chat) if chat.core.can_receive_notification() && chat.config_job.is_none() => {
                    chat.resume(&source, &mut self.queues)?;
                }
                _ => {}
            }
        }
        self.archive_finished_helpers()
    }
}
