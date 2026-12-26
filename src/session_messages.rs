use crate::store::session_file_name;
use agent_client_protocol::v1::schema::SessionId;
use chrono::{DateTime, Local};
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::{Value, json};
use std::{collections::HashMap, fs, path::Path};

pub(crate) struct RawMessage<'a> {
    pub(crate) is_user: bool,
    pub(crate) text: &'a str,
    pub(crate) timestamp: Option<DateTime<Local>>,
}

pub(crate) fn format_recent_messages(
    messages: Vec<RawMessage<'_>>,
    limit: usize,
    since: Option<DateTime<Local>>,
) -> Vec<Value> {
    let mut resolved: Vec<(&RawMessage<'_>, Option<DateTime<Local>>)> =
        Vec::with_capacity(messages.len());
    let mut start = 0;
    while start < messages.len() {
        let mut end = start + 1;
        while end < messages.len() && !messages[end].is_user {
            end += 1;
        }
        let group = &messages[start..end];
        let user_ts = group
            .first()
            .filter(|msg| msg.is_user)
            .and_then(|msg| msg.timestamp);
        let agent_ts = group
            .iter()
            .rev()
            .filter(|msg| !msg.is_user)
            .find_map(|msg| msg.timestamp);
        for msg in group {
            let effective_ts = msg.timestamp.or(agent_ts).or(user_ts);
            resolved.push((msg, effective_ts));
        }
        start = end;
    }

    let limit = limit.clamp(1, 100);
    let mut formatted: Vec<Value> = resolved
        .into_iter()
        .rev()
        .filter(|(_, ts)| match since {
            Some(cutoff) => ts.is_some_and(|time| time >= cutoff),
            None => true,
        })
        .take(limit)
        .map(|(msg, ts)| {
            let truncated = msg.text.chars().nth(25_000).is_some();
            let text = if truncated {
                msg.text.chars().take(25_000).collect::<String>()
            } else {
                msg.text.to_owned()
            };
            let mut item = json!({
                "role": if msg.is_user { "user" } else { "assistant" },
                "text": text,
                "truncated": truncated,
            });
            if let Some(time) = ts {
                item["timestamp"] = json!(time.to_rfc3339());
            }
            item
        })
        .collect();
    formatted.reverse();
    formatted
}

pub(crate) fn filter_saved_messages(
    messages: Vec<Value>,
    limit: usize,
    since: Option<DateTime<Local>>,
) -> Vec<Value> {
    let mut filtered: Vec<Value> = match since {
        Some(cutoff) => messages
            .into_iter()
            .filter(|item| {
                item.get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                    .map(|time| time.with_timezone(&Local))
                    .is_some_and(|time| time >= cutoff)
            })
            .collect(),
        None => messages,
    };
    let start = filtered.len().saturating_sub(limit.clamp(1, 100));
    filtered.split_off(start)
}

pub(crate) const CACHE_VERSION: u32 = 1;
pub(crate) const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;

pub(crate) fn cache_file_size(path: &Path) -> Option<u64> {
    let len = fs::metadata(path).ok()?.len();
    (len <= MAX_CACHE_BYTES as u64).then_some(len)
}

pub(crate) fn read_cache<T: DeserializeOwned>(dir: &Path, slug: &str) -> Option<T> {
    let path = dir.join(session_file_name(slug));
    cache_file_size(&path)?;
    yi_session::storage::read_json(&path).ok()
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum CachedRole {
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

pub(crate) fn read_cached_messages(
    cache_dir: &Path,
    slug: &str,
    expected_session: Option<&SessionId>,
    limit: usize,
    since: Option<DateTime<Local>>,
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
        })
        .collect();
    Some(Value::Array(format_recent_messages(raw, limit, since)))
}
