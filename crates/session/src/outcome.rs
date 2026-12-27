use crate::TaskState;
use crate::i18n::t;
use agent_client_protocol::v1::schema::StopReason;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyOutcome {
    Completed,
    Cancelled,
    Failed(String),
    Disconnected(String),
    NetworkInterrupted(String),
}

impl ReplyOutcome {
    pub fn from_stop(reason: StopReason, cancelling: bool, last_reply: Option<&str>) -> Self {
        match reason {
            StopReason::EndTurn if cancelling => Self::Cancelled,
            StopReason::EndTurn => last_reply
                .and_then(network_interruption)
                .map_or(Self::Completed, Self::NetworkInterrupted),
            StopReason::Cancelled => Self::Cancelled,
            StopReason::Refusal => {
                Self::Failed(t("Runtime refused to continue", "运行时拒绝继续").into())
            }
            StopReason::MaxTokens => {
                Self::Failed(t("Reply reached length limit", "回复达到长度上限").into())
            }
            StopReason::MaxTurnRequests => {
                Self::Failed(t("Turn reached request limit", "本轮达到请求次数上限").into())
            }
            _ => Self::Failed(
                t(
                    "Runtime reported an unknown stop reason",
                    "运行时报告了未知结束原因",
                )
                .into(),
            ),
        }
    }

    pub fn status(&self) -> (TaskState, Option<&str>) {
        match self {
            Self::Completed => (TaskState::Completed, None),
            Self::Cancelled => (TaskState::Cancelled, None),
            Self::Failed(error) | Self::Disconnected(error) | Self::NetworkInterrupted(error) => {
                (TaskState::Failed, Some(error))
            }
        }
    }

    pub fn should_advance_queue(&self, provider_available: bool, notification_first: bool) -> bool {
        matches!(self, Self::Completed) && provider_available && !notification_first
    }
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

pub fn network_interruption(text: &str) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_success_can_advance_an_ordinary_queue() {
        let completed = ReplyOutcome::from_stop(StopReason::EndTurn, false, None);
        assert!(completed.should_advance_queue(true, false));
        assert!(!completed.should_advance_queue(false, false));
        assert!(!completed.should_advance_queue(true, true));
        for reason in [
            StopReason::Refusal,
            StopReason::MaxTokens,
            StopReason::MaxTurnRequests,
        ] {
            let outcome = ReplyOutcome::from_stop(reason, false, None);
            assert_eq!(outcome.status().0, TaskState::Failed);
            assert!(!outcome.should_advance_queue(true, false));
        }
        let interrupted = ReplyOutcome::from_stop(StopReason::EndTurn, false, Some("网络中断"));
        assert_eq!(interrupted.status().0, TaskState::Failed);
        assert!(!interrupted.should_advance_queue(true, false));
        for (reason, cancelling) in [(StopReason::Cancelled, false), (StopReason::EndTurn, true)] {
            let outcome = ReplyOutcome::from_stop(reason, cancelling, Some("网络中断"));
            assert_eq!(outcome, ReplyOutcome::Cancelled);
            assert!(!outcome.should_advance_queue(true, false));
        }
    }

    #[test]
    fn detects_warning_prefixed_network_interruption_on_end_turn() {
        let text = "⚠ There was a network issue connecting to the server, please try again.";
        let outcome = ReplyOutcome::from_stop(StopReason::EndTurn, false, Some(text));
        assert!(matches!(
            outcome,
            ReplyOutcome::NetworkInterrupted(msg)
                if msg == "There was a network issue connecting to the server, please try again."
        ));

        let with_prefix_text =
            "我先排查一下配置文件。\n\n⚠️ Connection reset by peer, please try again.";
        assert!(matches!(
            ReplyOutcome::from_stop(StopReason::EndTurn, false, Some(with_prefix_text)),
            ReplyOutcome::NetworkInterrupted(_)
        ));
    }

    #[test]
    fn detects_standalone_network_error_without_warning_symbol() {
        let text = "Error: fetch failed (ECONNRESET)";
        assert!(matches!(
            ReplyOutcome::from_stop(StopReason::EndTurn, false, Some(text)),
            ReplyOutcome::NetworkInterrupted(_)
        ));

        let zh_text = "网络连接中断，请稍后重试。";
        assert!(matches!(
            ReplyOutcome::from_stop(StopReason::EndTurn, false, Some(zh_text)),
            ReplyOutcome::NetworkInterrupted(_)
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
            assert!(
                matches!(
                    ReplyOutcome::from_stop(StopReason::EndTurn, false, Some(text)),
                    ReplyOutcome::Completed
                ),
                "unexpectedly flagged normal reply: {text}"
            );
        }
    }
}
