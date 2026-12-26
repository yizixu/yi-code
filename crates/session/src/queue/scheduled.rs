use super::{MessageQueues, QueueState};
use anyhow::Result;
use uuid::Uuid;

impl QueueState {
    pub(super) fn retain_scheduled_heads(&mut self) {
        // 用户调整过队首后，即使原消息再次排到第一位，也由用户决定何时继续。
        self.scheduled_heads.retain(|slug, id| {
            self.by_session
                .get(slug)
                .and_then(|queue| queue.front())
                .is_some_and(|message| message.id == *id)
        });
    }
}

impl MessageQueues {
    pub fn dispatch_scheduled(&mut self, target: &str, text: String, run_id: Uuid) -> Result<()> {
        if self.scheduled_target(run_id).is_some() {
            return Ok(());
        }

        let mut next = self.state.clone();
        // 回执可能已清理，但消息仍在等待发送。重试时沿用首次分发的目标。
        let target = match self
            .state
            .by_session
            .iter()
            .find(|(_, queue)| queue.iter().any(|message| message.id == run_id))
        {
            Some((slug, _)) => slug.as_str(),
            None => {
                if self.get(target).is_none() {
                    next.scheduled_heads.insert(target.to_owned(), run_id);
                }
                next.enqueue(target, run_id, text, Default::default());
                target
            }
        };
        next.scheduled_receipts.insert(run_id, target.to_owned());
        self.save(next)
    }

    pub fn scheduled_target(&self, run_id: Uuid) -> Option<&str> {
        self.state
            .scheduled_receipts
            .get(&run_id)
            .map(String::as_str)
    }

    /// 调度记录落盘后可清理回执。待发送消息的启动唤醒标记跟随队首独立保存。
    pub fn retain_scheduled(&mut self, keep: impl Fn(Uuid) -> bool) -> Result<()> {
        if self.state.scheduled_receipts.is_empty() {
            return Ok(());
        }
        let mut next = self.state.clone();
        next.scheduled_receipts.retain(|id, _| keep(*id));
        if next.scheduled_receipts.len() == self.state.scheduled_receipts.len() {
            return Ok(());
        }
        self.save(next)
    }

    pub fn scheduled_heads(&self) -> Vec<String> {
        self.state.scheduled_heads.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_deduplicates_retries_before_and_after_dequeue() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let load = || MessageQueues::load(temp.path(), |_| true);
        let mut queues = load()?;
        let run = Uuid::new_v4();
        queues.dispatch_scheduled("target", "任务".into(), run)?;

        let mut queues = load()?;
        queues.dispatch_scheduled("other", "重试".into(), run)?;
        assert_eq!(queues.scheduled_target(run), Some("target"));
        assert!(queues.get("other").is_none());
        assert_eq!(queues.get("target").unwrap().len(), 1);
        assert!(queues.send_queued("target", 0, false, false, |message| {
            assert_eq!(serde_json::json!(message)["id"], run.to_string());
            assert_eq!(message.text, "任务");
            true
        })?);

        let mut queues = load()?;
        assert!(queues.scheduled_heads().is_empty());
        assert_eq!(queues.scheduled_target(run), Some("target"));
        queues.dispatch_scheduled("target", "重试".into(), run)?;
        assert!(queues.get("target").is_none());
        Ok(())
    }

    #[test]
    fn receipt_cleanup_preserves_only_the_original_wake_up() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let load = || MessageQueues::load(temp.path(), |_| true);
        let mut queues = load()?;
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        queues.dispatch_scheduled("target", "甲".into(), first)?;
        queues.dispatch_scheduled("target", "乙".into(), second)?;
        queues.retain_scheduled(|id| id == second)?;

        let mut queues = load()?;
        assert_eq!(queues.scheduled_target(first), None);
        assert_eq!(queues.scheduled_target(second), Some("target"));
        assert_eq!(queues.scheduled_heads(), ["target"]);
        assert!(!queues.send_queued("target", 0, false, false, |_| false)?);
        assert_eq!(load()?.scheduled_heads(), ["target"]);
        assert!(queues.send_queued("target", 0, false, false, |_| true)?);
        let queues = load()?;
        assert_eq!(queues.position("target", second)?, 0);
        assert!(queues.scheduled_heads().is_empty());
        Ok(())
    }

    #[test]
    fn retries_do_not_wake_paused_or_reordered_queues() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let load = || MessageQueues::load(temp.path(), |_| true);
        let mut queues = load()?;
        let (prior, _) = queues.dispatch("paused", "用户消息".into(), Default::default(), None)?;
        let run = Uuid::new_v4();
        queues.dispatch_scheduled("paused", "任务".into(), run)?;
        queues.remove("paused", prior)?;
        queues.retain_scheduled(|_| false)?;
        queues.dispatch_scheduled("other", "重试".into(), run)?;
        assert_eq!(queues.scheduled_target(run), Some("paused"));
        assert_eq!(queues.get("paused").unwrap().len(), 1);
        assert!(queues.get("other").is_none());

        queues.dispatch_scheduled("reordered", "任务".into(), Uuid::new_v4())?;
        let (user, _) =
            queues.dispatch("reordered", "用户消息".into(), Default::default(), None)?;
        queues.move_message("reordered", user, 0)?;
        queues.remove("reordered", user)?;
        assert!(load()?.scheduled_heads().is_empty());
        Ok(())
    }

    #[test]
    fn failed_writes_keep_enqueue_receipt_and_wake_up_consistent() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut queues = MessageQueues::load(temp.path(), |_| true)?;
        let run = Uuid::new_v4();
        queues.dir = temp.path().join("missing");
        assert!(
            queues
                .dispatch_scheduled("target", "任务".into(), run)
                .is_err()
        );
        assert_eq!(queues.scheduled_target(run), None);
        assert!(queues.scheduled_heads().is_empty());
        assert!(queues.get("target").is_none());

        queues.dir = temp.path().to_owned();
        queues.dispatch_scheduled("target", "任务".into(), run)?;
        queues.dir = temp.path().join("missing");
        assert!(queues.retain_scheduled(|_| false).is_err());
        assert!(
            queues
                .send_queued("target", 0, false, false, |_| unreachable!())
                .is_err()
        );
        assert_eq!(queues.scheduled_target(run), Some("target"));
        assert_eq!(queues.scheduled_heads(), ["target"]);
        assert_eq!(queues.position("target", run)?, 0);
        Ok(())
    }
}
