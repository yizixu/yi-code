use super::*;
use serde_json::{Value, json};

pub(super) enum ReplyOutcome {
    Completed,
    Cancelled,
    Failed(String),
}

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
pub(super) struct MessageReplies {
    messages: HashMap<Uuid, MessageReply>,
    pending_steers: HashMap<usize, Uuid>,
}

impl MessageReplies {
    pub(super) fn start(&mut self, id: Uuid, steer_entry: Option<usize>) {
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

    pub(super) fn finish(&mut self, ids: Vec<Uuid>, entries: &[Entry], outcome: ReplyOutcome) {
        if ids.is_empty() {
            return;
        }
        let mut replies = Vec::new();
        let mut remaining = 25_000;
        let mut truncated = false;
        for entry in entries {
            let Entry::Message(RoleInChat::Agent, _, text, _) = entry else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            if let Some((end, _)) = text.char_indices().nth(remaining) {
                if end > 0 {
                    replies.push(text[..end].to_owned());
                }
                truncated = true;
                break;
            }
            remaining -= text.chars().count();
            replies.push(text.clone());
        }
        let result = Arc::new(TurnReply {
            outcome,
            replies,
            truncated,
        });
        for id in ids {
            if let Some(message) = self.messages.get_mut(&id) {
                // A rejected steer may already have recorded its own outcome.
                message.result.get_or_insert_with(|| result.clone());
            }
        }
    }

    pub(super) fn confirm_steer(&mut self, entry: usize, error: Option<&str>) {
        if let Some(id) = self.pending_steers.remove(&entry)
            && let Some(message) = self.messages.get_mut(&id)
        {
            message.awaiting_steer = false;
            if let Some(error) = error {
                message.result = Some(Arc::new(TurnReply {
                    outcome: ReplyOutcome::Failed(error.to_owned()),
                    replies: Vec::new(),
                    truncated: false,
                }));
            }
        }
    }

    pub(super) fn disconnect(&mut self, error: &str) {
        for entry in self.pending_steers.keys().copied().collect::<Vec<_>>() {
            self.confirm_steer(entry, Some(error));
        }
    }

    pub(super) fn status(&self, session: &str, id: Uuid, waiting: Option<&str>) -> Option<Value> {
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
            body["state"] = json!(match &result.outcome {
                ReplyOutcome::Completed => "completed",
                ReplyOutcome::Cancelled => "cancelled",
                ReplyOutcome::Failed(error) => {
                    body["error"] = json!(error);
                    "failed"
                }
            });
            body["replies"] = json!(result.replies);
            body["truncated"] = json!(result.truncated);
        }
        Some(body)
    }
}
