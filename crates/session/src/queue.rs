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
    #[serde(flatten)]
    pub attachments: crate::attachment::Attachments,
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
                attachments,
            });
    }
}

impl MessageQueues {
    pub fn load(dir: &Path, session_exists: impl Fn(&str) -> bool) -> Result<Self> {
        let path = dir.join(QUEUES_FILE);
        let mut state: QueueState = if path.try_exists()? {
            read_json(&path).context("无法读取待发消息队列")?
        } else {
            QueueState::default()
        };
        state
            .by_session
            .retain(|slug, queue| !queue.is_empty() && session_exists(slug));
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
            .context("此会话没有待发消息")?
            .iter()
            .position(|item| item.id == id)
            .context("消息已发出或移除")
    }

    pub fn remove(&mut self, slug: &str, id: Uuid) -> Result<QueuedMessage> {
        let index = self.position(slug, id)?;
        let mut next = self.state.clone();
        let queue = next
            .by_session
            .get_mut(slug)
            .context("此会话没有待发消息")?;
        let message = queue.remove(index).context("消息已发出或移除")?;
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
            .context("此会话没有待发消息")?;
        anyhow::ensure!(to < queue.len(), "目标位置已变化");
        let message = queue.remove(index).context("消息已发出或移除")?;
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
        let allow_notification = !steer && can_receive_notification;
        let Some(message) = self.dequeue(slug, index, allow_notification) else {
            return Ok(false);
        };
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

        self.state
            .by_session
            .entry(slug.to_owned())
            .or_default()
            .insert(index, message);
        if let Some(id) = scheduled_head {
            self.state.scheduled_heads.insert(slug.to_owned(), id);
        }
        saved?;
        self.persist(&self.state)
            .context("发送失败，消息仍在内存队列中，恢复写入失败")?;
        Ok(false)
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
            self.get(slug).is_some() || self.awaiting_callbacks(slug) || self.has_target(slug)
        }) {
            return Ok(());
        }
        let mut next = self.state.clone();
        for slug in slugs {
            next.by_session.remove(*slug);
            next.callbacks.retain(|batch| batch.source != *slug);
            next.cancel_target(slug);
        }
        next.publish_ready();
        self.save(next)
    }

    fn persist(&self, state: &QueueState) -> Result<()> {
        save_json(&self.dir, QUEUES_FILE, state).context("无法保存待发消息队列")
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
    fn notifications_require_a_ready_receiver_and_cannot_steer() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut queues = MessageQueues::load(temp.path(), |_| true)?;
        let id = Uuid::new_v4();
        let notification = QueuedMessage {
            id,
            text: "通知".into(),
            notification: true,
            attachments: Default::default(),
        };
        queues.replace("source", VecDeque::from([notification]))?;
        for (steer, ready) in [(true, true), (false, false)] {
            assert!(!queues.send_queued("source", 0, steer, ready, |_| panic!("通知被错误分发"))?);
            assert!(queues.notification_first("source"));
        }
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
