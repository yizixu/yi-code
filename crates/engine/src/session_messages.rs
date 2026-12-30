use crate::store::session_file_name;
use agent_client_protocol::v1::schema::SessionId;
use chrono::{DateTime, Local};
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::{Value, json};
use std::{collections::HashMap, fs, path::Path};

pub const MAX_MESSAGES: usize = 100;
const MAX_TEXT_CHARS: usize = 25_000;

pub const FORK_PROMPT_DELIMITER: &str = "\n\n[分叉后的新消息]\n";
pub const FORK_PROMPT_DELIMITER_EN: &str = "\n\n[New Message After Fork]\n";

pub fn after_fork(text: &str) -> &str {
    text.rsplit_once(FORK_PROMPT_DELIMITER)
        .or_else(|| text.rsplit_once(FORK_PROMPT_DELIMITER_EN))
        .map_or(text, |(_, message)| message)
}

pub struct RawMessage<'a> {
    pub is_user: bool,
    pub text: &'a str,
    pub timestamp: Option<DateTime<Local>>,
}

pub fn starts_user_message(previous: &str, text: &str) -> bool {
    if text.starts_with("[yi-code CLI]\n")
        || text.starts_with("[yi-code CLI]\r\n")
        || yi_session::Batch::is_notification_text(text)
    {
        return true;
    }
    if crate::acp::is_compact_command(previous) {
        return !text.starts_with(char::is_whitespace);
    }
    crate::acp::parse_slash_command_name(previous).is_some_and(|cmd| {
        previous.trim().len() == cmd.len() + 1
            && (previous.ends_with(char::is_whitespace)
                || text.starts_with(|ch: char| {
                    !ch.is_whitespace()
                        && !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':'))
                }))
    })
}

pub fn matcher(query: &str) -> Option<regex::Regex> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    regex::RegexBuilder::new(&regex::escape(query))
        .case_insensitive(true)
        .build()
        .ok()
}

fn text_matcher(search: Option<&str>) -> impl Fn(&str) -> Option<usize> {
    let query = search.unwrap_or_default().trim();
    let pattern = matcher(query);
    move |text| {
        if query.is_empty() {
            return Some(0);
        }
        pattern.as_ref()?.find(text).map(|hit| hit.end())
    }
}

pub fn format_recent_messages<'a>(
    messages: impl DoubleEndedIterator<Item = RawMessage<'a>> + Clone,
    limit: usize,
    since: Option<DateTime<Local>>,
    search: Option<&str>,
) -> Vec<Value> {
    let matches = text_matcher(search);
    let limit = limit.clamp(1, MAX_MESSAGES);
    let mut formatted = Vec::new();
    let mut messages = messages.rev();
    let mut turn_time = None;
    let mut new_turn = true;
    while let Some(msg) = messages.next() {
        // 倒序每轮只前瞻一次。时间来自最后一条有时间的回复，或本轮用户消息。
        if new_turn {
            turn_time = msg.timestamp;
            if !msg.is_user && turn_time.is_none() {
                turn_time = messages
                    .clone()
                    .find(|m| m.is_user || m.timestamp.is_some())
                    .and_then(|m| m.timestamp);
            }
        }
        new_turn = msg.is_user;
        let timestamp = msg.timestamp.or(turn_time);
        if timestamp < since {
            continue;
        }
        let Some(match_end) = matches(msg.text) else {
            continue;
        };
        let end = msg
            .text
            .char_indices()
            .nth(MAX_TEXT_CHARS)
            .map_or(msg.text.len(), |(idx, _)| idx);
        // 长回复中的命中位置可能在首段之后，向后移动窗口以包含匹配内容。
        let text = if match_end > end {
            let start = msg.text[..match_end]
                .char_indices()
                .rev()
                .nth(MAX_TEXT_CHARS - 1)
                .map_or(0, |(idx, _)| idx);
            &msg.text[start..match_end]
        } else {
            &msg.text[..end]
        };
        let mut item = json!({
            "role": if msg.is_user { "user" } else { "assistant" },
            "text": text,
            "truncated": text.len() < msg.text.len(),
        });
        if let Some(time) = timestamp {
            item["timestamp"] = json!(time.to_rfc3339());
        }
        formatted.push(item);
        if formatted.len() == limit {
            break;
        }
    }
    formatted.reverse();
    formatted
}

pub fn filter_saved_messages(
    messages: Vec<Value>,
    limit: usize,
    since: Option<DateTime<Local>>,
    search: Option<&str>,
) -> Vec<Value> {
    let matches = text_matcher(search);
    let mut filtered: Vec<_> = messages
        .into_iter()
        .rev()
        .filter(|item| {
            since.is_none_or(|cutoff| {
                item.get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                    .is_some_and(|time| time >= cutoff)
            }) && matches(item["text"].as_str().unwrap_or_default()).is_some()
        })
        .take(limit.clamp(1, MAX_MESSAGES))
        .collect();
    filtered.reverse();
    filtered
}

pub const CACHE_VERSION: u32 = 1;
pub const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;

pub fn cache_file_size(path: &Path) -> Option<u64> {
    let len = fs::metadata(path).ok()?.len();
    (len <= MAX_CACHE_BYTES as u64).then_some(len)
}

pub fn read_cache<T: DeserializeOwned>(dir: &Path, slug: &str) -> Option<T> {
    let path = dir.join(session_file_name(slug));
    cache_file_size(&path)?;
    yi_session::storage::read_json(&path).ok()
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CachedRole {
    User,
    Agent,
    Thought,
}

#[derive(Deserialize)]
struct CachedMessages {
    version: u32,
    session: SessionId,
    entries: Vec<CachedEntry>,
    #[serde(default)]
    turn_timings: Vec<(usize, CachedTiming)>,
}

// Keep one slot per entry so turn_timings still indexes the original transcript.
#[derive(Deserialize)]
enum CachedEntry {
    Message {
        role: CachedRole,
        text: String,
        details: Option<CachedTiming>,
    },
    Thought(IgnoredAny),
    Tools(IgnoredAny),
}

#[derive(Deserialize)]
struct CachedTiming {
    ended_at_ms: Option<i64>,
}

pub fn read_cached_messages(
    cache_dir: &Path,
    slug: &str,
    expected_session: Option<&SessionId>,
    limit: usize,
    since: Option<DateTime<Local>>,
    search: Option<&str>,
) -> Option<Value> {
    let cached: CachedMessages = read_cache(cache_dir, slug)?;
    if cached.version != CACHE_VERSION
        || cached.entries.is_empty()
        || expected_session.is_some_and(|expected| cached.session != *expected)
    {
        return None;
    }
    let turn_times: HashMap<usize, i64> = cached
        .turn_timings
        .into_iter()
        .filter_map(|(idx, details)| details.ended_at_ms.map(|ms| (idx, ms)))
        .collect();
    let raw = cached
        .entries
        .iter()
        .enumerate()
        .filter_map(|(idx, entry)| match entry {
            CachedEntry::Message {
                role,
                text,
                details,
            } if *role != CachedRole::Thought => {
                let timestamp = details
                    .as_ref()
                    .and_then(|details| details.ended_at_ms)
                    .or_else(|| turn_times.get(&idx).copied())
                    .and_then(DateTime::from_timestamp_millis)
                    .map(|time| time.with_timezone(&Local));
                Some(RawMessage {
                    is_user: *role == CachedRole::User,
                    text,
                    timestamp,
                })
            }
            _ => None,
        });
    Some(Value::Array(format_recent_messages(
        raw, limit, since, search,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_uses_full_text_and_turn_time_before_limiting() {
        let cutoff = Local::now();
        let prefix = "界".repeat(MAX_TEXT_CHARS);
        let text = format!("{prefix}Ä.[x]");
        let messages = [
            (
                true,
                "旧 ä.[x]",
                Some(cutoff - chrono::Duration::seconds(1)),
            ),
            (true, "ä.[X] 问题", None),
            (false, text.as_str(), None),
            (false, "完成", Some(cutoff)),
            (true, "äAx", Some(cutoff)),
            (false, "ä.[x]", None),
        ];
        let raw = messages
            .iter()
            .map(|&(is_user, text, timestamp)| RawMessage {
                is_user,
                text,
                timestamp,
            });
        let found = format_recent_messages(raw.clone(), 2, Some(cutoff), Some("ä.[x]"));
        assert_eq!(found.len(), 2);
        let excerpt = found[0]["text"].as_str().unwrap();
        assert_eq!(excerpt.chars().count(), MAX_TEXT_CHARS);
        assert!(excerpt.ends_with(&text[prefix.len()..]));
        assert_eq!(found[0]["truncated"], true);
        assert_eq!(found[1]["text"], "ä.[x]");
        assert_eq!(found[1]["timestamp"], cutoff.to_rfc3339());
        let all = format_recent_messages(raw, 10, Some(cutoff), Some("Ä.[X]"));
        assert_eq!(all.len(), 3);
        assert_eq!(all[0]["role"], "user");
        assert_eq!(all[0]["timestamp"], cutoff.to_rfc3339());
    }

    #[test]
    fn saved_and_loaded_limit_the_latest_matches_in_chronological_order() {
        let text: Vec<_> = (0..205).map(|i| format!("{}|{i}", i % 2)).collect();
        let raw = text.iter().map(|text| RawMessage {
            is_user: true,
            text,
            timestamp: None,
        });
        let saved: Vec<_> = text
            .iter()
            .map(|text| json!({"role": "user", "text": text, "truncated": false}))
            .collect();
        let found = format_recent_messages(raw.clone(), usize::MAX, None, Some("1|"));
        assert_eq!(found.len(), MAX_MESSAGES);
        assert_eq!(found[0]["text"], "1|5");
        assert_eq!(found.last().unwrap()["text"], "1|203");
        assert_eq!(
            filter_saved_messages(saved.clone(), 200, None, Some("1|")),
            found
        );
        assert_eq!(filter_saved_messages(saved, 0, None, None).len(), 1);
        assert!(format_recent_messages(raw, 100, Some(Local::now()), None).is_empty());
    }

    #[test]
    fn cached_and_archived_search_respect_timing_and_message_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let cache = json!({
            "version": CACHE_VERSION,
            "session": "s",
            "entries": [
                {"Message": {"role": "User", "text": "旧 hit", "details": {"ended_at_ms": 1000}}},
                {"Message": {"role": "User", "text": "问题"}},
                {"Message": {"role": "Agent", "text": "命中 HIT"}},
                {"Tools": {"text": "hit"}},
                {"Thought": {"text": "hit"}},
                {"Message": {"role": "Thought", "text": "hit"}},
                {"Message": {"role": "Agent", "text": "完成"}}
            ],
            "turn_timings": [[6, {"ended_at_ms": 2000}]]
        });
        fs::write(
            dir.path().join(session_file_name("slug")),
            cache.to_string(),
        )
        .unwrap();
        let cutoff = DateTime::from_timestamp_millis(2000)
            .unwrap()
            .with_timezone(&Local);
        let read = |since, search| {
            read_cached_messages(
                dir.path(),
                "slug",
                Some(&SessionId::new("s")),
                20,
                since,
                search,
            )
            .unwrap()
        };
        let found = read(Some(cutoff), Some("hit"));
        assert_eq!(
            found,
            json!([{
                "role": "assistant", "text": "命中 HIT", "truncated": false,
                "timestamp": cutoff.to_rfc3339()
            }])
        );
        assert_eq!(read(None, Some("hit完成")), json!([]));
        let saved = read(None, None).as_array().unwrap().clone();
        assert_eq!(
            Value::Array(filter_saved_messages(saved, 1, Some(cutoff), Some("Hit"))),
            found
        );
    }
}
