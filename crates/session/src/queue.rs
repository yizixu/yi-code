use crate::ErrorCode;
use crate::i18n::t;
use crate::storage::{read_json, save_json};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod callbacks;
mod scheduled;
pub use callbacks::{Batch, CallbackRequest, Completion, Dispatch, TaskState};

const QUEUES_FILE: &str = "queued-messages.json";

#[derive(Clone, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: Uuid,
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notification: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_turn: Option<Uuid>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub steer_attempted: bool,
    #[serde(flatten)]
    pub attachments: crate::attachment::Attachments,
}

#[derive(Clone, Serialize, Deserialize)]
struct InFlightNotification {
    message: QueuedMessage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after: Option<Uuid>,
}

pub struct MessageQueues {
    dir: PathBuf,
    state: QueueState,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct QueueState {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    callbacks: Vec<Batch>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    scheduled_receipts: HashMap<Uuid, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    scheduled_heads: HashMap<String, Uuid>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    in_flight_notifications: HashMap<String, Vec<InFlightNotification>>,
    #[serde(flatten)]
    by_session: HashMap<String, VecDeque<QueuedMessage>>,
}

impl QueueState {
    fn enqueue(
        &mut self,
        target: &str,
        id: Uuid,
        text: String,
        attachments: crate::attachment::Attachments,
    ) {
        self.by_session
            .entry(target.to_owned())
            .or_default()
            .push_back(QueuedMessage {
                id,
                text,
                notification: false,
                origin_turn: None,
                steer_attempted: false,
                attachments,
            });
    }
}

impl MessageQueues {
    pub fn load(dir: &Path, session_exists: impl Fn(&str) -> bool) -> Result<Self> {
        let path = dir.join(QUEUES_FILE);
        let mut state: QueueState = if path.try_exists()? {
            read_json(&path).context(t("Failed to read pending message queue", "无法读取待发消息队列"))?
        } else {
            QueueState::default()
        };
        state
            .by_session
            .retain(|slug, queue| !queue.is_empty() && session_exists(slug));
        state
            .in_flight_notifications
            .retain(|slug, list| !list.is_empty() && session_exists(slug));
        state.retain_scheduled_heads();
        state
            .callbacks
            .retain(|batch| session_exists(&batch.source));
        Ok(Self {
            dir: dir.to_path_buf(),
            state,
        })
    }

    pub fn get(&self, slug: &str) -> Option<&VecDeque<QueuedMessage>> {
        self.state.by_session.get(slug)
    }

    pub fn position(&self, slug: &str, id: Uuid) -> Result<usize> {
        self.get(slug)
            .context(ErrorCode::Conflict.message(t(
                "This session has no pending messages",
                "此会话没有待发消息",
            )))?
            .iter()
            .position(|item| item.id == id)
            .context(ErrorCode::Conflict.message(t(
                "Message has already been sent or removed",
                "消息已发出或移除",
            )))
    }

    pub fn remove(&mut self, slug: &str, id: Uuid) -> Result<QueuedMessage> {
        let index = self.position(slug, id)?;
        let mut next = self.state.clone();
        let queue = next
            .by_session
            .get_mut(slug)
            .context(ErrorCode::Conflict.message(t(
                "This session has no pending messages",
                "此会话没有待发消息",
            )))?;
        let message = queue
            .remove(index)
            .context(ErrorCode::Conflict.message(t(
                "Message has already been sent or removed",
                "消息已发出或移除",
            )))?;
        if queue.is_empty() {
            next.by_session.remove(slug);
        }
        self.save(next)?;
        Ok(message)
    }

    pub fn move_message(&mut self, slug: &str, id: Uuid, to: usize) -> Result<()> {
        let index = self.position(slug, id)?;
        if index == to {
            return Ok(());
        }
        let mut next = self.state.clone();
        let queue = next
            .by_session
            .get_mut(slug)
            .context(ErrorCode::Conflict.message(t(
                "This session has no pending messages",
                "此会话没有待发消息",
            )))?;
        anyhow::ensure!(
            to < queue.len(),
            "{}",
            t("Target position has changed", "目标位置已变化")
        );
        let message = queue
            .remove(index)
            .context(ErrorCode::Conflict.message(t(
                "Message has already been sent or removed",
                "消息已发出或移除",
            )))?;
        queue.insert(to, message);
        self.save(next)
    }

    pub fn send_queued(
        &mut self,
        slug: &str,
        index: usize,
        steer: bool,
        can_receive_notification: bool,
        send: impl FnOnce(&QueuedMessage) -> bool,
    ) -> Result<bool> {
        let allow_notification = steer || can_receive_notification;
        let after = self
            .state
            .by_session
            .get(slug)
            .and_then(|queue| index.checked_sub(1).and_then(|i| queue.get(i)))
            .map(|item| item.id);
        let Some(mut message) = self.dequeue(slug, index, allow_notification) else {
            return Ok(false);
        };
        let was_attempted = message.steer_attempted;
        let track_in_flight = steer && message.notification;
        if track_in_flight {
            message.steer_attempted = true;
            let list = self
                .state
                .in_flight_notifications
                .entry(slug.to_owned())
                .or_default();
            list.retain(|entry| entry.message.id != message.id);
            list.push(InFlightNotification {
                message: message.clone(),
                after,
            });
        } else if message.notification
            && let Some(list) = self.state.in_flight_notifications.get_mut(slug)
        {
            list.retain(|entry| entry.message.id != message.id);
            if list.is_empty() {
                self.state.in_flight_notifications.remove(slug);
            }
        }
        let scheduled_head = if index == 0 {
            self.state.scheduled_heads.remove(slug)
        } else {
            None
        };

        // Commit the dequeue before handing the message to the runtime.
        let saved = self.persist(&self.state);
        if saved.is_ok() && send(&message) {
            return Ok(true);
        }

        if track_in_flight {
            message.steer_attempted = was_attempted;
            if let Some(list) = self.state.in_flight_notifications.get_mut(slug) {
                list.retain(|entry| entry.message.id != message.id);
                if list.is_empty() {
                    self.state.in_flight_notifications.remove(slug);
                }
            }
        }
        self.state
            .by_session
            .entry(slug.to_owned())
            .or_default()
            .insert(index, message);
        if let Some(id) = scheduled_head {
            self.state.scheduled_heads.insert(slug.to_owned(), id);
        }
        saved?;
        self.persist(&self.state).context(t(
            "Send failed; message remains in the in-memory queue and failed to persist rollback",
            "发送失败，消息仍在内存队列中，恢复写入失败",
        ))?;
        Ok(false)
    }

    pub fn is_in_flight_notification(&self, slug: &str, id: Uuid) -> bool {
        self.state
            .in_flight_notifications
            .get(slug)
            .is_some_and(|list| list.iter().any(|entry| entry.message.id == id))
    }

    pub fn in_flight_notification_ids(&self, slug: &str) -> Vec<Uuid> {
        self.state
            .in_flight_notifications
            .get(slug)
            .map(|list| list.iter().map(|entry| entry.message.id).collect())
            .unwrap_or_default()
    }

    pub fn in_flight_sessions(&self) -> Vec<String> {
        self.state.in_flight_notifications.keys().cloned().collect()
    }

    pub fn confirm_notification(&mut self, slug: &str, id: Uuid) -> Result<bool> {
        if !self.is_in_flight_notification(slug, id) {
            return Ok(false);
        }
        let mut next = self.state.clone();
        if let Some(list) = next.in_flight_notifications.get_mut(slug) {
            list.retain(|entry| entry.message.id != id);
            if list.is_empty() {
                next.in_flight_notifications.remove(slug);
            }
        }
        self.save(next)?;
        Ok(true)
    }

    pub fn reject_notification(&mut self, slug: &str, id: Uuid) -> Result<bool> {
        if !self.is_in_flight_notification(slug, id) {
            return Ok(false);
        }
        let mut next = self.state.clone();
        let mut remove_list = false;
        let removed = next.in_flight_notifications.get_mut(slug).and_then(|list| {
            let pos = list.iter().position(|entry| entry.message.id == id)?;
            let item = list.remove(pos);
            remove_list = list.is_empty();
            Some(item)
        });
        if remove_list {
            next.in_flight_notifications.remove(slug);
        }
        let Some(mut entry) = removed else {
            return Ok(false);
        };
        entry.message.steer_attempted = true;
        let scheduled_head = next.scheduled_heads.get(slug).copied();
        let queue = next.by_session.entry(slug.to_owned()).or_default();
        if !queue.iter().any(|item| item.id == id) {
            let insert_at = if let Some(after) = entry.after
                && let Some(pos) = queue.iter().position(|item| item.id == after)
            {
                pos + 1
            } else if scheduled_head.is_some_and(|head| queue.front().is_some_and(|m| m.id == head))
            {
                1
            } else {
                0
            };
            queue.insert(insert_at, entry.message);
        }
        self.save(next)?;
        Ok(true)
    }

    fn dequeue(
        &mut self,
        slug: &str,
        index: usize,
        allow_notification: bool,
    ) -> Option<QueuedMessage> {
        let queue = self.state.by_session.get_mut(slug)?;
        if queue.get(index)?.notification && !allow_notification {
            return None;
        }
        let message = queue.remove(index);
        if queue.is_empty() {
            self.state.by_session.remove(slug);
        }
        message
    }

    pub fn replace(&mut self, slug: &str, queue: VecDeque<QueuedMessage>) -> Result<()> {
        let mut next = self.state.clone();
        if queue.is_empty() {
            next.by_session.remove(slug);
        } else {
            next.by_session.insert(slug.to_owned(), queue);
        }
        self.save(next)
    }

    pub fn remove_sessions(&mut self, slugs: &[&str]) -> Result<()> {
        if !slugs.iter().any(|slug| {
            self.get(slug).is_some()
                || self.state.in_flight_notifications.contains_key(*slug)
                || self.awaiting_callbacks(slug)
                || self.has_target(slug)
        }) {
            return Ok(());
        }
        let mut next = self.state.clone();
        for slug in slugs {
            next.by_session.remove(*slug);
            next.in_flight_notifications.remove(*slug);
            next.callbacks.retain(|batch| batch.source != *slug);
            next.cancel_target(slug);
        }
        next.publish_ready();
        self.save(next)
    }

    fn persist(&self, state: &QueueState) -> Result<()> {
        save_json(&self.dir, QUEUES_FILE, state).context(t(
            "Failed to save pending message queue",
            "无法保存待发消息队列",
        ))
    }

    fn save(&mut self, mut next: QueueState) -> Result<()> {
        next.retain_scheduled_heads();
        self.persist(&next)?;
        self.state = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_dequeue_write_keeps_message_and_skips_worker() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut queues = MessageQueues::load(temp.path(), |_| true)?;
        let (id, _) = queues.dispatch("target", "任务".into(), Default::default(), None)?;
        queues.dir = temp.path().join("missing");
        let result = queues.send_queued("target", 0, false, true, |_| panic!("出队写入失败仍分发"));
        assert!(result.is_err());
        assert_eq!(queues.get("target").unwrap()[0].id, id);
        Ok(())
    }

    #[test]
    fn worker_rejection_restores_original_position_and_retry_commits() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let load = || MessageQueues::load(temp.path(), |_| true);
        let mut queues = load()?;
        let (first, _) = queues.dispatch("target", "甲".into(), Default::default(), None)?;
        let (middle, _) = queues.dispatch("target", "乙".into(), Default::default(), None)?;
        let (last, _) = queues.dispatch("target", "丙".into(), Default::default(), None)?;
        let ids = |queues: &MessageQueues| {
            queues
                .get("target")
                .unwrap()
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>()
        };
        let mut attempts = Vec::new();
        let mut worker = |message: &QueuedMessage| {
            assert_eq!(ids(&load().unwrap()), [first, last]);
            attempts.push(message.id);
            attempts.len() == 2
        };

        assert!(!queues.send_queued("target", 1, true, false, &mut worker)?);
        assert_eq!(ids(&queues), [first, middle, last]);
        assert_eq!(ids(&load()?), [first, middle, last]);
        assert!(queues.send_queued("target", 1, true, false, worker)?);
        assert_eq!(attempts, [middle, middle]);
        assert_eq!(ids(&queues), [first, last]);
        assert_eq!(ids(&load()?), [first, last]);
        Ok(())
    }

    #[test]
    fn notifications_require_ready_receiver_for_prompt_and_persist_in_flight_steer() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut queues = MessageQueues::load(temp.path(), |_| true)?;
        let turn = Uuid::new_v4();
        let (user_id, _) =
            queues.dispatch("source", "普通提问".into(), Default::default(), None)?;
        let id = Uuid::new_v4();
        let notification = QueuedMessage {
            id,
            text: "通知".into(),
            notification: true,
            origin_turn: Some(turn),
            steer_attempted: false,
            attachments: Default::default(),
        };
        let mut initial = queues.get("source").cloned().unwrap_or_default();
        initial.push_back(notification);
        queues.replace("source", initial)?;

        assert!(!queues.send_queued("source", 1, false, false, |_| panic!("通知被错误分发"))?);
        assert_eq!(
            queues.steerable_notification("source", Some(turn)),
            Some(id)
        );
        assert_eq!(
            queues.steerable_notification("source", Some(Uuid::new_v4())),
            None
        );

        // Steer moves notification to persisted in-flight storage without losing it.
        assert!(queues.send_queued("source", 1, true, false, |message| {
            assert_eq!(message.id, id);
            assert!(message.steer_attempted);
            message.notification
        })?);
        assert_eq!(queues.get("source").unwrap().len(), 1);
        assert!(queues.is_in_flight_notification("source", id));
        assert!(
            MessageQueues::load(temp.path(), |_| true)?.is_in_flight_notification("source", id)
        );

        // Rejecting restores original order behind `user_id` and suppresses duplicate auto-steer.
        assert!(queues.reject_notification("source", id)?);
        assert!(!queues.is_in_flight_notification("source", id));
        let restored: Vec<Uuid> = queues.get("source").unwrap().iter().map(|m| m.id).collect();
        assert_eq!(restored, [user_id, id]);
        assert_eq!(queues.steerable_notification("source", Some(turn)), None);

        // Normal idle prompt delivery still works after user message drains.
        queues.remove("source", user_id)?;
        assert!(queues.notification_first("source"));
        assert!(queues.send_queued("source", 0, false, true, |message| {
            assert_eq!(message.id, id);
            message.notification
        })?);
        assert!(queues.get("source").is_none());
        assert!(
            MessageQueues::load(temp.path(), |_| true)?
                .get("source")
                .is_none()
        );
        Ok(())
    }
}
