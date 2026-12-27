use super::{Entry, ReplyOutcome, RoleInChat};
use crate::ui::t;

pub(super) fn interrupt_label(outcome: &ReplyOutcome) -> &'static str {
    match outcome {
        ReplyOutcome::Cancelled => t("Turn cancelled", "本轮已取消"),
        ReplyOutcome::NetworkInterrupted(_) => {
            t("Network interrupted, check result", "网络中断，结果待核对")
        }
        ReplyOutcome::Disconnected(_) => t("Disconnected, check result", "连接已断开，结果待核对"),
        ReplyOutcome::Failed(_) => t("Request failed, check result", "请求失败，结果待核对"),
        ReplyOutcome::Completed => t("Interrupted", "已中断"),
    }
}

pub(super) fn agent_replies(entries: &[Entry]) -> impl DoubleEndedIterator<Item = &str> + Clone {
    entries.iter().filter_map(|entry| match entry {
        Entry::Message(RoleInChat::Agent, _, text, _) if !text.trim().is_empty() => {
            Some(text.as_str())
        }
        _ => None,
    })
}

pub(super) fn last_agent_reply(entries: &[Entry]) -> Option<&str> {
    agent_replies(entries).next_back()
}
