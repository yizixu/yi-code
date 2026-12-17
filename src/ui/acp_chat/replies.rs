use super::*;
use crate::store::{Completion, TaskState};
use serde_json::{Value, json};

pub(super) enum ReplyOutcome {
    Completed,
    Cancelled,
    Failed(String),
}

impl ReplyOutcome {
    pub(super) fn status(&self) -> (TaskState, Option<&str>) {
        match self {
            Self::Completed => (TaskState::Completed, None),
            Self::Cancelled => (TaskState::Cancelled, None),
            Self::Failed(error) => (TaskState::Failed, Some(error)),
        }
    }
}

impl From<StopReason> for ReplyOutcome {
    fn from(reason: StopReason) -> Self {
        match reason {
            StopReason::EndTurn => Self::Completed,
            StopReason::Cancelled => Self::Cancelled,
            StopReason::Refusal => Self::Failed("运行时拒绝继续".into()),
            StopReason::MaxTokens => Self::Failed("回复达到长度上限".into()),
            StopReason::MaxTurnRequests => Self::Failed("本轮达到请求次数上限".into()),
            _ => Self::Failed("运行时报告了未知结束原因".into()),
        }
    }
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
    pub(super) fn contains(&self, id: Uuid) -> bool {
        self.messages.contains_key(&id)
    }

    pub(super) fn completion(&self, id: Uuid, model: Option<&str>) -> Option<Completion> {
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

    pub(super) fn has_pending(&self) -> bool {
        self.messages
            .values()
            .any(|message| message.awaiting_steer || message.result.is_none())
    }

    pub(super) fn completed_results(&self, slug: &str) -> Option<HashMap<Uuid, Value>> {
        if self.has_pending() {
            return None;
        }
        self.messages
            .keys()
            .map(|&id| Some((id, self.status(slug, id, None)?)))
            .collect()
    }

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
