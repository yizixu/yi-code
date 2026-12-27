use crate::{Completion, ReplyOutcome, short};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

struct TurnReply {
    outcome: ReplyOutcome,
    replies: Vec<String>,
    truncated: bool,
}

struct MessageReply {
    steered: bool,
    awaiting_steer: bool,
    result: Option<Arc<TurnReply>>,
}

#[derive(Default)]
pub struct MessageReplies {
    messages: HashMap<Uuid, MessageReply>,
    pending_steers: HashMap<usize, Uuid>,
}

impl MessageReplies {
    pub fn contains(&self, id: Uuid) -> bool {
        self.messages.contains_key(&id)
    }

    pub fn completion(&self, id: Uuid, model: Option<&str>) -> Option<Completion> {
        let message = self.messages.get(&id)?;
        if message.awaiting_steer {
            return None;
        }
        let result = message.result.as_ref()?;
        let (state, error) = result.outcome.status();
        let text = error
            .or_else(|| result.replies.last().map(String::as_str))
            .unwrap_or_default();
        Some(Completion {
            state,
            summary: short(text, 1200),
            model: model.map(str::to_owned),
        })
    }

    pub fn has_pending(&self) -> bool {
        self.messages
            .values()
            .any(|message| message.awaiting_steer || message.result.is_none())
    }

    pub fn has_pending_steers(&self) -> bool {
        !self.pending_steers.is_empty()
    }

    pub fn is_awaiting_steer(&self, id: Uuid) -> bool {
        self.messages
            .get(&id)
            .is_some_and(|message| message.awaiting_steer)
    }

    pub fn is_failed_steer(&self, id: Uuid) -> bool {
        self.messages.get(&id).is_some_and(|message| {
            message.steered
                && !message.awaiting_steer
                && message
                    .result
                    .as_ref()
                    .is_some_and(|r| matches!(r.outcome, ReplyOutcome::Failed(_)))
        })
    }

    pub fn discard_steer_attempt(&mut self, id: Uuid) {
        self.messages.remove(&id);
        self.pending_steers.retain(|_, pending| *pending != id);
    }

    pub fn completed_results(&self, slug: &str) -> Option<HashMap<Uuid, Value>> {
        if self.has_pending() {
            return None;
        }
        self.messages
            .keys()
            .map(|&id| Some((id, self.status(slug, id, None)?)))
            .collect()
    }

    pub fn start(&mut self, id: Uuid, steer_entry: Option<usize>) {
        if let Some(entry) = steer_entry {
            self.pending_steers.insert(entry, id);
        }
        self.messages.insert(
            id,
            MessageReply {
                steered: steer_entry.is_some(),
                awaiting_steer: steer_entry.is_some(),
                result: None,
            },
        );
    }

    pub fn finish<'a>(
        &mut self,
        ids: Vec<Uuid>,
        replies: impl IntoIterator<Item = &'a str>,
        outcome: ReplyOutcome,
    ) {
        if ids.is_empty() {
            return;
        }
        let mut texts = Vec::new();
        let mut remaining = 25_000;
        let mut truncated = false;
        for text in replies {
            if text.trim().is_empty() {
                continue;
            }
            if let Some((end, _)) = text.char_indices().nth(remaining) {
                if end > 0 {
                    texts.push(text[..end].to_owned());
                }
                truncated = true;
                break;
            }
            remaining -= text.chars().count();
            texts.push(text.to_owned());
        }
        let result = Arc::new(TurnReply {
            outcome,
            replies: texts,
            truncated,
        });
        for id in ids {
            if let Some(message) = self.messages.get_mut(&id) {
                // A rejected steer may already have recorded its own outcome.
                message.result.get_or_insert_with(|| result.clone());
            }
        }
    }

    pub fn confirm_steer(&mut self, entry: usize, error: Option<&str>) -> Option<Uuid> {
        let id = self.pending_steers.remove(&entry)?;
        if let Some(message) = self.messages.get_mut(&id) {
            message.awaiting_steer = false;
            if let Some(error) = error {
                message.result = Some(Arc::new(TurnReply {
                    outcome: ReplyOutcome::Failed(error.to_owned()),
                    replies: Vec::new(),
                    truncated: false,
                }));
            }
        }
        Some(id)
    }

    pub fn confirm_steer_by_id(&mut self, id: Uuid) -> bool {
        self.pending_steers.retain(|_, pending| *pending != id);
        if let Some(message) = self.messages.get_mut(&id) {
            message.awaiting_steer = false;
            true
        } else {
            false
        }
    }

    pub fn disconnect(&mut self, error: &str) {
        for entry in self.pending_steers.keys().copied().collect::<Vec<_>>() {
            let _ = self.confirm_steer(entry, Some(error));
        }
    }

    pub fn status(&self, session: &str, id: Uuid, waiting: Option<&str>) -> Option<Value> {
        let message = self.messages.get(&id)?;
        let mut body = json!({
            "session_id": session,
            "message_id": id,
            "state": waiting.unwrap_or("running"),
            "steered": message.steered,
        });
        if let Some(result) = &message.result
            && !message.awaiting_steer
        {
            let (state, error) = result.outcome.status();
            body["state"] = json!(state);
            if let Some(error) = error {
                body["error"] = json!(error);
            }
            body["replies"] = json!(result.replies);
            body["truncated"] = json!(result.truncated);
        }
        Some(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TaskState;

    #[test]
    fn steer_rejection_wins_before_or_after_turn_finish() {
        let mut replies = MessageReplies::default();
        let [main, early, late] = [1, 2, 3].map(Uuid::from_u128);
        replies.start(main, None);
        replies.start(early, Some(1));
        replies.start(late, Some(2));
        replies.confirm_steer(1, Some("拒绝插话"));
        replies.finish(vec![main, early, late], ["完成"], ReplyOutcome::Completed);

        assert!(replies.completion(late, None).is_none());
        assert!(replies.completed_results("s").is_none());
        replies.confirm_steer(2, Some("拒绝插话"));
        let results = replies.completed_results("s").unwrap();
        assert_eq!(results[&main]["replies"], json!(["完成"]));
        for id in [early, late] {
            assert_eq!(results[&id]["state"], "failed");
            assert_eq!(results[&id]["error"], "拒绝插话");
            assert_eq!(results[&id]["replies"], json!([]));
        }
    }

    #[test]
    fn truncation_counts_characters_across_replies() {
        let mut replies = MessageReplies::default();
        let id = Uuid::nil();
        let first = "字".repeat(24_999);
        replies.start(id, None);
        replies.finish(vec![id], [first.as_str(), "你好"], ReplyOutcome::Completed);

        let status = replies.status("s", id, None).unwrap();
        assert_eq!(status["truncated"], true);
        assert_eq!(status["replies"], json!([first, "你"]));
    }

    #[test]
    fn disconnect_fails_only_unconfirmed_steers() {
        let mut replies = MessageReplies::default();
        let [confirmed, pending] = [1, 2].map(Uuid::from_u128);
        replies.start(confirmed, Some(1));
        replies.start(pending, Some(2));
        replies.confirm_steer(1, None);
        replies.finish(vec![confirmed, pending], ["完成"], ReplyOutcome::Completed);
        replies.disconnect("连接断开");

        assert!(!replies.has_pending());
        let done = replies.completion(confirmed, None).unwrap();
        assert_eq!(done.state, TaskState::Completed);
        let failed = replies.completion(pending, None).unwrap();
        assert_eq!(failed.state, TaskState::Failed);
        assert_eq!(failed.summary, "连接断开");
    }
}
