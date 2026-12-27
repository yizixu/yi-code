use crate::session_messages::{MAX_CACHE_BYTES, MAX_MESSAGES, RawMessage};
use agent_client_protocol::v1::schema::{ContentBlock, MessageId, SessionUpdate};
use chrono::{DateTime, Local};
use std::collections::VecDeque;

struct Message {
    is_user: bool,
    text: String,
    timestamp: Option<DateTime<Local>>,
    id: Option<MessageId>,
}

impl Message {
    fn bytes(&self) -> usize {
        size_of::<Self>() + self.text.capacity() + self.id.as_ref().map_or(0, |id| id.0.len())
    }
}

#[derive(Default)]
pub(super) struct History {
    entries: VecDeque<Message>,
    bytes: usize,
    interrupted: bool,
}

impl History {
    pub(super) fn messages(&self) -> impl DoubleEndedIterator<Item = RawMessage<'_>> + Clone {
        self.entries.iter().map(|msg| RawMessage {
            is_user: msg.is_user,
            text: if msg.is_user {
                crate::cli::user_text(&msg.text)
            } else {
                &msg.text
            },
            timestamp: msg.timestamp,
        })
    }

    pub(super) fn push(
        &mut self,
        is_user: bool,
        text: String,
        timestamp: Option<DateTime<Local>>,
        id: Option<MessageId>,
    ) {
        let message = Message {
            is_user,
            text,
            timestamp,
            id,
        };
        self.bytes += message.bytes();
        self.entries.push_back(message);
        self.trim();
    }

    fn trim(&mut self) {
        // 保留原有的最近 100 条，其余可搜索历史与磁盘缓存共用相同的容量上限。
        while self.bytes > MAX_CACHE_BYTES && self.entries.len() > MAX_MESSAGES {
            self.bytes -= self.entries.pop_front().unwrap().bytes();
        }
    }

    pub(super) fn set_reply_time(&mut self, id: &str, time: DateTime<Local>) {
        if let Some(msg) = self
            .entries
            .iter_mut()
            .rev()
            .find(|msg| !msg.is_user && msg.id.as_ref().is_some_and(|key| key.0.as_ref() == id))
        {
            msg.timestamp = Some(time);
        }
    }

    pub(super) fn remove_user_notification(&mut self, slug: &str, notification_id: uuid::Uuid) {
        if let Some(pos) = self.entries.iter().rposition(|msg| {
            msg.is_user
                && yi_session::Batch::from_notification(slug, &msg.text)
                    .is_some_and(|batch| batch.id == notification_id)
        }) && let Some(removed) = self.entries.remove(pos)
        {
            self.bytes = self.bytes.saturating_sub(removed.bytes());
        }
    }

    // Ready 前的历史分片不经过 Turn 的实时回复收集器。
    pub(super) fn replay(&mut self, update: &SessionUpdate) {
        let (is_user, chunk) = match update {
            SessionUpdate::UserMessageChunk(chunk) => (true, chunk),
            SessionUpdate::AgentMessageChunk(chunk) => (false, chunk),
            SessionUpdate::AgentThoughtChunk(_)
            | SessionUpdate::ToolCall(_)
            | SessionUpdate::ToolCallUpdate(_) => {
                self.interrupted = true;
                return;
            }
            _ => return,
        };
        let ContentBlock::Text(text) = &chunk.content else {
            return;
        };
        let text = &text.text;
        if text.is_empty() && !is_user {
            return;
        }
        let id = &chunk.message_id;
        let previous = if !is_user && id.is_some() {
            self.entries
                .iter_mut()
                .rev()
                .take_while(|msg| !msg.is_user)
                .find(|msg| &msg.id == id)
        } else if self.interrupted {
            None
        } else {
            self.entries.back_mut().filter(|msg| {
                msg.is_user == is_user
                    && &msg.id == id
                    && !(is_user
                        && id.is_none()
                        && crate::session_messages::starts_user_message(&msg.text, text))
            })
        };
        self.interrupted = false;
        if let Some(msg) = previous {
            let capacity = msg.text.capacity();
            msg.text.push_str(text);
            self.bytes += msg.text.capacity() - capacity;
            self.trim();
        } else {
            self.push(is_user, text.clone(), None, id.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::ContentChunk;

    #[test]
    fn replay_joins_chunks_before_search_and_keeps_turn_boundaries() {
        let mut history = History::default();
        let user =
            |text: &'static str| SessionUpdate::UserMessageChunk(ContentChunk::new(text.into()));
        let reply = |text: &'static str| {
            SessionUpdate::AgentMessageChunk(ContentChunk::new(text.into()).message_id("answer"))
        };
        history.replay(&user("/compact"));
        history.replay(&user("[yi-code CLI]\n内部说明\n[/yi-code CLI]\n\n正文"));
        history.replay(&user("后半段"));
        history.replay(&reply("合成"));
        history.replay(&SessionUpdate::AgentThoughtChunk(ContentChunk::new(
            "思考".into(),
        )));
        history.replay(&reply("回复"));
        let at = Local::now();
        history.set_reply_time("answer", at);
        history.replay(&user("新问题"));
        history.replay(&reply("新回复"));
        let rows: Vec<_> = history.messages().collect();
        assert_eq!(
            rows.iter().map(|msg| msg.text).collect::<Vec<_>>(),
            ["/compact", "正文后半段", "合成回复", "新问题", "新回复"]
        );
        assert_eq!(rows[2].timestamp, Some(at));
        assert_eq!(rows[4].timestamp, None);
    }
}
