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

pub(super) fn turn_outcome(reason: StopReason, entries: &[Entry]) -> ReplyOutcome {
    if reason == StopReason::EndTurn
        && let Some(error) = detect_network_interruption(entries)
    {
        return ReplyOutcome::Failed(error);
    }
    ReplyOutcome::from(reason)
}

pub(super) fn detect_network_interruption(entries: &[Entry]) -> Option<String> {
    let text = entries.iter().rev().find_map(|entry| match entry {
        Entry::Message(RoleInChat::Agent, _, text, _) if !text.trim().is_empty() => {
            Some(text.as_str())
        }
        _ => None,
    })?;
    detect_network_interruption_text(text)
}

fn strip_warning_prefix(line: &str) -> Option<&str> {
    let rest = line
        .strip_prefix('⚠')
        .or_else(|| line.strip_prefix('❌'))
        .or_else(|| line.strip_prefix('✖'))
        .or_else(|| line.strip_prefix('❗'))?;
    let rest = rest.strip_prefix('\u{fe0f}').unwrap_or(rest).trim();
    (!rest.is_empty()).then_some(rest)
}

fn is_network_interruption_message(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const ENGLISH_PATTERNS: &[&str] = &[
        "network issue",
        "network error",
        "connecting to the server",
        "connection reset",
        "connection closed",
        "connection lost",
        "connection refused",
        "connection timed out",
        "connection error",
        "connection aborted",
        "connection interrupted",
        "connection terminated",
        "connection dropped",
        "failed to connect",
        "unable to connect",
        "could not connect",
        "cannot connect",
        "socket hang up",
        "broken pipe",
        "unexpected eof",
        "econnreset",
        "etimedout",
        "econnrefused",
        "enotfound",
        "eai_again",
        "ehostunreach",
        "enetunreach",
        "fetch failed",
        "request timed out",
        "response timed out",
        "gateway timeout",
        "bad gateway",
        "service unavailable",
        "stream disconnected",
        "stream interrupted",
        "stream closed",
        "stream error",
        "upstream connect",
        "tls handshake",
        "ssl handshake",
        "server unreachable",
        "server disconnected",
        "lost connection",
    ];
    if ENGLISH_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
    {
        return true;
    }
    const ZH_SUBJECTS: &[&str] = &["网络", "连接", "服务器", "请求", "流式"];
    const ZH_FAILURES: &[&str] = &[
        "中断",
        "断开",
        "超时",
        "失败",
        "异常",
        "错误",
        "重置",
        "不可用",
        "无法连接",
    ];
    ZH_SUBJECTS.iter().any(|s| text.contains(s)) && ZH_FAILURES.iter().any(|f| text.contains(f))
}

fn has_standalone_error_prefix(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "there was a network issue",
        "network issue",
        "network error",
        "connection error",
        "connection reset",
        "connection lost",
        "connection closed",
        "failed to connect",
        "request failed",
        "api error",
        "error:",
        "fetch failed",
        "stream disconnected",
        "网络连接",
        "网络异常",
        "网络中断",
        "连接已断开",
        "请求超时",
    ];
    PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
}

fn detect_network_interruption_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let last_line = trimmed
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    if let Some(body) = strip_warning_prefix(last_line)
        && body.chars().count() <= 300
        && !body.contains("```")
        && is_network_interruption_message(body)
    {
        return Some(body.to_owned());
    }
    let non_empty_lines = trimmed
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    if non_empty_lines <= 2
        && trimmed.chars().count() <= 240
        && !trimmed.contains("```")
        && has_standalone_error_prefix(trimmed)
        && is_network_interruption_message(trimmed)
    {
        return Some(trimmed.to_owned());
    }
    None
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

#[cfg(test)]
mod tests {
    use super::{Entry, ReplyOutcome, RoleInChat, StopReason, turn_outcome};

    fn agent_entry(text: &str) -> Entry {
        Entry::Message(RoleInChat::Agent, None, text.to_owned(), None)
    }

    #[test]
    fn detects_warning_prefixed_network_interruption_on_end_turn() {
        let entries = vec![agent_entry(
            "⚠ There was a network issue connecting to the server, please try again.",
        )];
        let outcome = turn_outcome(StopReason::EndTurn, &entries);
        assert!(matches!(
            outcome,
            ReplyOutcome::Failed(msg)
                if msg == "There was a network issue connecting to the server, please try again."
        ));

        let with_prefix_text = vec![agent_entry(
            "我先排查一下配置文件。\n\n⚠️ Connection reset by peer, please try again.",
        )];
        assert!(matches!(
            turn_outcome(StopReason::EndTurn, &with_prefix_text),
            ReplyOutcome::Failed(_)
        ));
    }

    #[test]
    fn detects_standalone_network_error_without_warning_symbol() {
        let entries = vec![agent_entry("Error: fetch failed (ECONNRESET)")];
        assert!(matches!(
            turn_outcome(StopReason::EndTurn, &entries),
            ReplyOutcome::Failed(_)
        ));

        let zh_entries = vec![agent_entry("网络连接中断，请稍后重试。")];
        assert!(matches!(
            turn_outcome(StopReason::EndTurn, &zh_entries),
            ReplyOutcome::Failed(_)
        ));
    }

    #[test]
    fn ignores_normal_replies_discussing_network_errors() {
        for text in [
            "你遇到的报错是 There was a network issue connecting to the server，原因通常是代理断开了。",
            "⚠ 注意：修改配置后需要重启生效。",
            "修复已完成，现在出现 network error 也能正确处理。",
            "```text\n⚠ There was a network issue connecting to the server\n```",
        ] {
            let entries = vec![agent_entry(text)];
            assert!(
                matches!(
                    turn_outcome(StopReason::EndTurn, &entries),
                    ReplyOutcome::Completed
                ),
                "unexpectedly flagged normal reply: {text}"
            );
        }
    }
}
