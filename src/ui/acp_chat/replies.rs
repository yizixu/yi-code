use super::{Entry, ReplyOutcome, RoleInChat};

pub(super) fn interrupt_label(outcome: &ReplyOutcome) -> &'static str {
    match outcome {
        ReplyOutcome::Cancelled => "本轮已取消",
        ReplyOutcome::NetworkInterrupted(_) => "网络中断，结果待核对",
        ReplyOutcome::Disconnected(_) => "连接已断开，结果待核对",
        ReplyOutcome::Failed(_) => "请求失败，结果待核对",
        ReplyOutcome::Completed => "已中断",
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
