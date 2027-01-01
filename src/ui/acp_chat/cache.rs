use super::{
    Chat, Entry, ForkSeed, MessageDetails, RoleInChat, SteerStatus, Tool, attachments,
    plan::StoredPlan,
    transcript::{self, ToolResult},
};
use crate::session_messages::{
    CACHE_VERSION, CachedRole, MAX_CACHE_BYTES, cache_file_size, read_cache,
};
use crate::store::session_file_name as file_name;
use crate::ui::t;
use crate::{acp, attachment::ImageAttachment, store::ReplyTimings};
use agent_client_protocol::v1::schema::{SessionId, ToolCallId, ToolCallStatus, ToolKind};
use anyhow::Result;
use gpui::RenderImage;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Duration,
};

/// Budget for full tool `content`/`input`/`output` payloads in cache (prioritizing newest tools).
/// Older collapsed tools keep their summary fields (`title`, `status`, `locations`, `edit_stats`),
/// preventing huge sessions (thousands of tools) from bloating cache files or hitting `MAX_CACHE_BYTES`.
const MAX_TOOL_DETAILS_BYTES: usize = 1024 * 1024;
const SMALL_TOOL_FIELD_BYTES: usize = 2 * 1024;

impl From<RoleInChat> for CachedRole {
    fn from(role: RoleInChat) -> Self {
        match role {
            RoleInChat::User => Self::User,
            RoleInChat::Agent => Self::Agent,
            RoleInChat::Thought => Self::Thought,
        }
    }
}

impl From<CachedRole> for RoleInChat {
    fn from(role: CachedRole) -> Self {
        match role {
            CachedRole::User => Self::User,
            CachedRole::Agent => Self::Agent,
            CachedRole::Thought => Self::Thought,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum CachedSteerStatus {
    Pending,
    Confirmed,
    Unconfirmed,
}

impl From<SteerStatus> for CachedSteerStatus {
    fn from(status: SteerStatus) -> Self {
        match status {
            SteerStatus::Pending => Self::Pending,
            SteerStatus::Confirmed => Self::Confirmed,
            SteerStatus::Unconfirmed => Self::Unconfirmed,
        }
    }
}

impl From<CachedSteerStatus> for SteerStatus {
    fn from(status: CachedSteerStatus) -> Self {
        match status {
            CachedSteerStatus::Confirmed => Self::Confirmed,
            // A pending steer from a previous run can no longer be confirmed in-flight.
            CachedSteerStatus::Pending | CachedSteerStatus::Unconfirmed => Self::Unconfirmed,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedMessageDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notification: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    elapsed: Option<Duration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avg_tokens_per_sec: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    steer: Option<CachedSteerStatus>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    suppressed: bool,
}

impl From<&MessageDetails> for CachedMessageDetails {
    fn from(details: &MessageDetails) -> Self {
        Self {
            notification: details.notification.map(|id| id.to_string()),
            ended_at_ms: details.ended_at.map(|t| t.timestamp_millis()),
            elapsed: details.elapsed,
            avg_tokens_per_sec: details.avg_tokens_per_sec,
            steer: details.steer.map(Into::into),
            suppressed: details.suppressed,
        }
    }
}

impl From<CachedMessageDetails> for MessageDetails {
    fn from(details: CachedMessageDetails) -> Self {
        Self {
            notification: details.notification.as_deref().and_then(|s| s.parse().ok()),
            ended_at: details
                .ended_at_ms
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|time| time.with_timezone(&chrono::Local)),
            elapsed: details.elapsed,
            avg_tokens_per_sec: details.avg_tokens_per_sec,
            steer: details.steer.map(Into::into),
            suppressed: details.suppressed,
            images: Vec::new(),
            image_attachments: Vec::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum CachedEntry {
    Message {
        role: CachedRole,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<CachedMessageDetails>,
    },
    Thought {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        text: String,
    },
    Tools {
        ids: Vec<ToolCallId>,
    },
}

impl From<&Entry> for CachedEntry {
    fn from(entry: &Entry) -> Self {
        match entry {
            Entry::Message(role, id, text, details) => Self::Message {
                role: (*role).into(),
                id: id.clone(),
                text: text.clone(),
                details: details.as_ref().map(Into::into),
            },
            Entry::Thought { id, text, .. } => Self::Thought {
                id: id.clone(),
                text: text.clone(),
            },
            Entry::Tools { ids } => Self::Tools { ids: ids.clone() },
        }
    }
}

impl From<CachedEntry> for Entry {
    fn from(entry: CachedEntry) -> Self {
        match entry {
            CachedEntry::Message {
                role,
                id,
                text,
                details,
            } => Self::Message(role.into(), id, text, details.map(Into::into)),
            CachedEntry::Thought { id, text } => Self::Thought {
                id,
                text,
                expanded: false,
            },
            CachedEntry::Tools { ids } => Self::Tools { ids },
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum CachedToolResult {
    Text {
        label: String,
        text: String,
    },
    Diff {
        path: String,
        patch: String,
        added: usize,
        removed: usize,
    },
}

impl From<&ToolResult> for CachedToolResult {
    fn from(result: &ToolResult) -> Self {
        match result {
            ToolResult::Text(label, text) => Self::Text {
                label: (*label).to_owned(),
                text: text.clone(),
            },
            ToolResult::Diff(path, patch, added, removed) => Self::Diff {
                path: path.clone(),
                patch: patch.clone(),
                added: *added,
                removed: *removed,
            },
        }
    }
}

impl From<CachedToolResult> for ToolResult {
    fn from(result: CachedToolResult) -> Self {
        match result {
            CachedToolResult::Text { label, text } => {
                let label = match label.as_str() {
                    "输出" | "Output" => t("Output", "输出"),
                    "终端" | "Terminal" => t("Terminal", "终端"),
                    "关联会话" | "Linked session" => t("Linked session", "关联会话"),
                    _ => t("Output", "输出"),
                };
                Self::Text(label, text)
            }
            CachedToolResult::Diff {
                path,
                patch,
                added,
                removed,
            } => Self::Diff(path, patch, added, removed),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedTool {
    title: String,
    kind: ToolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    status: ToolCallStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interrupted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    locations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    content: Vec<CachedToolResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edit_stats: Option<(usize, usize)>,
}

fn static_interrupted_label(text: &str) -> &'static str {
    match text {
        "本轮已取消" | "Turn cancelled" => t("Turn cancelled", "本轮已取消"),
        "网络中断，结果待核对" | "Network interrupted, check result" => {
            t("Network interrupted, check result", "网络中断，结果待核对")
        }
        "请求失败，结果待核对" | "Request failed, check result" => {
            t("Request failed, check result", "请求失败，结果待核对")
        }
        "连接已断开，结果待核对" | "Disconnected, check result" => {
            t("Disconnected, check result", "连接已断开，结果待核对")
        }
        _ => t("Interrupted", "已中断"),
    }
}

impl CachedTool {
    fn full(tool: &Tool) -> Self {
        Self {
            title: tool.title.clone(),
            kind: tool.kind,
            name: tool.name.clone(),
            status: tool.status,
            interrupted: tool.interrupted.map(str::to_owned),
            input: tool.input.clone(),
            locations: tool.locations.clone(),
            content: tool.content.iter().map(Into::into).collect(),
            output: tool.output.clone(),
            edit_stats: tool.edit_stats,
        }
    }

    fn compact(tool: &Tool) -> Self {
        // Keep small input/output (e.g., subagent description, helper receipts) and merge
        // diff paths into locations so details/touched-files stay accurate.
        let compact_field = |field: &Option<Value>, summary: fn(&Value) -> Option<Value>| {
            let value = field.as_ref()?;
            if estimate_value_bytes(value) <= SMALL_TOOL_FIELD_BYTES {
                Some(value.clone())
            } else if tool.name.as_deref() == Some("codex/subagent") {
                summary(value)
            } else {
                None
            }
        };
        Self {
            title: tool.title.clone(),
            kind: tool.kind,
            name: tool.name.clone(),
            status: tool.status,
            interrupted: tool.interrupted.map(str::to_owned),
            input: compact_field(&tool.input, codex_identity),
            locations: tool.paths(),
            content: Vec::new(),
            output: compact_field(&tool.output, codex_states),
            edit_stats: tool.edit_stats,
        }
    }
}

// A long prompt or reply must not erase the link between a launch and its completion.
fn codex_identity(input: &Value) -> Option<Value> {
    let mut fields = serde_json::Map::new();
    let mut remaining = SMALL_TOOL_FIELD_BYTES - 2;
    for key in ["agentThreadId", "kind", "agentPath", "model"] {
        if let Some(value) = input.get(key) {
            let cost = key.len() + 4 + estimate_value_bytes(value);
            if cost <= remaining {
                remaining -= cost;
                fields.insert(key.to_owned(), value.clone());
            }
        }
    }
    (!fields.is_empty()).then_some(Value::Object(fields))
}

fn codex_states(output: &Value) -> Option<Value> {
    let mut states = serde_json::Map::new();
    let mut remaining = SMALL_TOOL_FIELD_BYTES - 2;
    for (id, state) in output.as_object()? {
        let Some(status) = state.get("status").and_then(Value::as_str) else {
            continue;
        };
        if status.len() > remaining {
            continue;
        }
        let summary = serde_json::json!({"status": status});
        let cost = id.len() + 4 + estimate_value_bytes(&summary);
        if cost > remaining {
            break;
        }
        remaining -= cost;
        states.insert(id.clone(), summary);
    }
    (!states.is_empty()).then_some(Value::Object(states))
}

fn value_bytes_capped(value: &Value, cap: usize) -> usize {
    fn walk(value: &Value, acc: &mut usize, cap: usize) {
        if *acc > cap {
            return;
        }
        match value {
            Value::Null => *acc += 4,
            Value::Bool(_) => *acc += 5,
            Value::Number(_) => *acc += 12,
            Value::String(s) => *acc += s.len() + 2,
            Value::Array(items) => {
                *acc += 2;
                for item in items {
                    walk(item, acc, cap);
                    if *acc > cap {
                        return;
                    }
                }
            }
            Value::Object(map) => {
                *acc += 2;
                for (k, v) in map {
                    *acc += k.len() + 4;
                    walk(v, acc, cap);
                    if *acc > cap {
                        return;
                    }
                }
            }
        }
    }
    let mut acc = 0;
    walk(value, &mut acc, cap);
    acc
}

fn estimate_value_bytes(value: &Value) -> usize {
    value_bytes_capped(value, SMALL_TOOL_FIELD_BYTES)
}

fn estimate_tool_payload_bytes(tool: &Tool, cap: usize) -> usize {
    let mut total = 0usize;
    for item in &tool.content {
        total += match item {
            ToolResult::Text(_, text) => text.len() + 24,
            ToolResult::Diff(path, patch, ..) => path.len() + patch.len() + 48,
        };
        if total > cap {
            return total;
        }
    }
    if let Some(input) = &tool.input {
        total += value_bytes_capped(input, cap.saturating_sub(total));
        if total > cap {
            return total;
        }
    }
    if let Some(output) = &tool.output {
        total += value_bytes_capped(output, cap.saturating_sub(total));
    }
    total
}

impl From<CachedTool> for Tool {
    fn from(tool: CachedTool) -> Self {
        let interrupted = tool
            .interrupted
            .as_deref()
            .map(static_interrupted_label)
            .or_else(|| {
                matches!(
                    tool.status,
                    ToolCallStatus::Pending | ToolCallStatus::InProgress
                )
                .then(|| t("Interrupted", "已中断"))
            });
        Self {
            title: tool.title,
            kind: tool.kind,
            name: tool.name,
            status: tool.status,
            interrupted,
            expanded: false,
            input: tool.input,
            locations: tool.locations,
            content: tool.content.into_iter().map(Into::into).collect(),
            output: tool.output,
            edit_stats: tool.edit_stats,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CachedSession {
    version: u32,
    session: SessionId,
    entries: Vec<CachedEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tools: Vec<(ToolCallId, CachedTool)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    turn_timings: Vec<(usize, CachedMessageDetails)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plans: Vec<StoredPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan_anchor: Option<usize>,
    #[serde(default)]
    usage: acp::ContextUsage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fork_context: Option<ForkSeed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_activity_at_ms: Option<i64>,
}

impl CachedSession {
    pub(super) fn from_chat(session: SessionId, chat: &Chat) -> Option<Self> {
        if chat.entries.is_empty() {
            return None;
        }
        let entries: Vec<CachedEntry> = chat.entries.iter().map(Into::into).collect();
        // Order tools chronologically by entry order, then budget full payloads from newest
        // backwards so recent tools keep full diffs/outputs while huge old histories stay fast.
        let mut ordered_ids: Vec<&ToolCallId> = Vec::with_capacity(chat.tools.len());
        let mut seen = std::collections::HashSet::with_capacity(chat.tools.len());
        for entry in &chat.entries {
            if let Entry::Tools { ids } = entry {
                for id in ids {
                    if chat.tools.contains_key(id) && seen.insert(id) {
                        ordered_ids.push(id);
                    }
                }
            }
        }
        for id in chat.tools.keys() {
            if seen.insert(id) {
                ordered_ids.push(id);
            }
        }
        let mut remaining_budget = MAX_TOOL_DETAILS_BYTES;
        let mut keep_full = vec![false; ordered_ids.len()];
        for (idx, id) in ordered_ids.iter().enumerate().rev() {
            if remaining_budget == 0 {
                break;
            }
            let tool = &chat.tools[*id];
            let cost = estimate_tool_payload_bytes(tool, remaining_budget);
            if cost <= remaining_budget {
                remaining_budget -= cost;
                keep_full[idx] = true;
            }
        }
        let mut tools = Vec::with_capacity(ordered_ids.len());
        for (idx, id) in ordered_ids.into_iter().enumerate() {
            let tool = &chat.tools[id];
            let cached = if keep_full[idx] {
                CachedTool::full(tool)
            } else {
                CachedTool::compact(tool)
            };
            tools.push((id.clone(), cached));
        }
        let mut turn_timings: Vec<(usize, CachedMessageDetails)> = chat
            .turn_timings
            .iter()
            .map(|(idx, details)| (*idx, details.into()))
            .collect();
        turn_timings.sort_by_key(|(idx, _)| *idx);
        Some(Self {
            version: CACHE_VERSION,
            session,
            entries,
            tools,
            turn_timings,
            plans: chat.plan.plans.clone(),
            plan_anchor: chat.plan.anchor_entry,
            usage: chat.usage.clone(),
            fork_context: chat.fork_context.clone(),
            last_activity_at_ms: chat.last_activity_at.map(|t| t.timestamp_millis()),
        })
    }

    pub(super) fn hydrate(self, reply_timing_dir: Option<&Path>, slug: &str) -> HydratedCache {
        let session = self.session;
        let mut entries: Vec<Entry> = self.entries.into_iter().map(Into::into).collect();
        let tools: HashMap<ToolCallId, Tool> = self
            .tools
            .into_iter()
            .map(|(id, tool)| (id, tool.into()))
            .collect();
        let turn_timings: HashMap<usize, MessageDetails> = self
            .turn_timings
            .into_iter()
            .map(|(idx, details)| (idx, details.into()))
            .collect();
        let plan_anchor = self
            .plan_anchor
            .map(|anchor| anchor.min(entries.len()))
            .or_else(|| infer_plan_anchor(&entries, &tools));
        let mut plan = super::plan::PlanState::default();
        plan.restore_plans_at(self.plans, plan_anchor);
        let last_activity_at = self
            .last_activity_at_ms
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|time| time.with_timezone(&chrono::Local));
        // Decode persisted user image thumbnails off the UI thread when called from background.
        if let Some(dir) = reply_timing_dir
            && let Ok(timings) = ReplyTimings::load(dir, slug, &session)
        {
            transcript::restore_user_images_into(&mut entries, &timings);
        }
        HydratedCache {
            session,
            entries,
            tools,
            turn_timings,
            plan,
            usage: self.usage,
            fork_context: self.fork_context,
            last_activity_at,
        }
    }

    #[cfg(test)]
    pub(super) fn apply_to(self, chat: &mut Chat, reply_timing_dir: Option<&Path>, slug: &str) {
        self.hydrate(reply_timing_dir, slug).apply_to(chat);
    }
}

pub(super) struct HydratedCache {
    pub(super) session: SessionId,
    pub(super) entries: Vec<Entry>,
    pub(super) tools: HashMap<ToolCallId, Tool>,
    pub(super) turn_timings: HashMap<usize, MessageDetails>,
    pub(super) plan: super::plan::PlanState,
    pub(super) usage: acp::ContextUsage,
    pub(super) fork_context: Option<ForkSeed>,
    pub(super) last_activity_at: Option<chrono::DateTime<chrono::Local>>,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<HydratedCache>();
};

impl HydratedCache {
    pub(super) fn apply_to(self, chat: &mut Chat) {
        chat.entries = self.entries;
        chat.tools = self.tools;
        chat.turn_timings = self.turn_timings;
        chat.plan = self.plan;
        chat.usage = self.usage;
        chat.fork_context = self.fork_context;
        chat.last_activity_at = self.last_activity_at;
        chat.showing_cache = true;
        chat.cache_session = Some(self.session);
        chat.sync_transcript_running(false);
    }
}

fn infer_plan_anchor(entries: &[Entry], tools: &HashMap<ToolCallId, Tool>) -> Option<usize> {
    entries
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, entry)| match entry {
            Entry::Tools { ids }
                if ids
                    .iter()
                    .any(|id| tools.get(id).is_some_and(Tool::updates_steps)) =>
            {
                Some(idx + 1)
            }
            _ => None,
        })
        .or_else(|| (!entries.is_empty()).then_some(entries.len()))
}

pub(super) const SYNC_LOAD_MAX_BYTES: u64 = 512 * 1024;

pub(super) fn file_size(dir: &Path, slug: &str) -> Option<u64> {
    cache_file_size(&dir.join(file_name(slug)))
}

pub(super) fn has_user_images(reply_timing_dir: Option<&Path>, slug: &str) -> bool {
    let Some(dir) = reply_timing_dir else {
        return false;
    };
    let stem = format!("{:x}", Sha256::digest(slug.as_bytes()));
    let images_dir = dir.join(format!("{stem}.images"));
    fs::read_dir(images_dir)
        .ok()
        .is_some_and(|mut entries| entries.next().is_some())
}

pub(super) struct UserImageRequest {
    pub(super) entry_index: usize,
    pub(super) key: String,
    pub(super) text_hash: [u8; 32],
}

pub(super) struct LoadedUserImage {
    pub(super) entry_index: usize,
    pub(super) text_hash: [u8; 32],
    pub(super) images: Vec<Arc<RenderImage>>,
    pub(super) image_attachments: Vec<ImageAttachment>,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<UserImageRequest>();
    assert_send::<LoadedUserImage>();
};

pub(super) fn extract_user_image_requests(entries: &[Entry]) -> Vec<UserImageRequest> {
    let mut occurrences: HashMap<[u8; 32], usize> = HashMap::new();
    let mut requests = Vec::new();
    for (entry_index, entry) in entries.iter().enumerate() {
        if let Entry::Message(RoleInChat::User, _, text, details) = entry {
            let text_hash: [u8; 32] = Sha256::digest(text.trim().as_bytes()).into();
            let key = transcript::user_image_key(text, &mut occurrences);
            if details.as_ref().is_none_or(|d| d.images.is_empty()) {
                requests.push(UserImageRequest {
                    entry_index,
                    key,
                    text_hash,
                });
            }
        }
    }
    requests
}

pub(super) fn load_user_images(
    reply_timing_dir: &Path,
    slug: &str,
    session: &SessionId,
    requests: Vec<UserImageRequest>,
) -> Vec<LoadedUserImage> {
    if requests.is_empty() {
        return Vec::new();
    }
    let Ok(timings) = ReplyTimings::load(reply_timing_dir, slug, session) else {
        return Vec::new();
    };
    let mut loaded = Vec::new();
    for req in requests {
        let paths = timings.user_image_paths(&req.key);
        if paths.is_empty() {
            continue;
        }
        let (image_attachments, images): (Vec<_>, Vec<_>) = paths
            .iter()
            .filter_map(|path| attachments::load_message_image(path))
            .unzip();
        if !images.is_empty() {
            loaded.push(LoadedUserImage {
                entry_index: req.entry_index,
                text_hash: req.text_hash,
                images,
                image_attachments,
            });
        }
    }
    loaded
}

/// Applies background-decoded user images into matching `User` entries in-place and returns
/// the entry indices that actually gained images (for targeted row remeasurement).
pub(super) fn apply_loaded_user_images(
    entries: &mut [Entry],
    loaded: Vec<LoadedUserImage>,
) -> Vec<usize> {
    let mut updated = Vec::new();
    for item in loaded {
        let Some(Entry::Message(RoleInChat::User, _, text, details)) =
            entries.get_mut(item.entry_index)
        else {
            continue;
        };
        if Sha256::digest(text.trim().as_bytes()).as_slice() != item.text_hash {
            continue;
        }
        if details.as_ref().is_some_and(|d| !d.images.is_empty()) {
            continue;
        }
        let target = details.get_or_insert_with(MessageDetails::default);
        target.images = item.images;
        target.image_attachments = item.image_attachments;
        updated.push(item.entry_index);
    }
    updated
}

pub(super) fn load_hydrated(
    cache_dir: &Path,
    reply_timing_dir: Option<&Path>,
    slug: &str,
    session: &SessionId,
) -> Option<HydratedCache> {
    load(cache_dir, slug, session).map(|cached| cached.hydrate(reply_timing_dir, slug))
}

pub(super) fn load(dir: &Path, slug: &str, session: &SessionId) -> Option<CachedSession> {
    let cached: CachedSession = read_cache(dir, slug)?;
    if cached.version != CACHE_VERSION || cached.entries.is_empty() || cached.session != *session {
        return None;
    }
    Some(cached)
}

pub(super) fn save(dir: &Path, slug: &str, snapshot: &CachedSession) -> Result<()> {
    let bytes = serde_json::to_vec(snapshot)?;
    if bytes.len() > MAX_CACHE_BYTES {
        let _ = remove(dir, slug);
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&bytes)?;
    file.flush()?;
    if let Some(ms) = snapshot.last_activity_at_ms
        && let Ok(ms_u64) = u64::try_from(ms)
        && let Some(modified) = std::time::UNIX_EPOCH.checked_add(Duration::from_millis(ms_u64))
    {
        let _ = file.as_file().set_modified(modified);
    }
    file.persist(dir.join(file_name(slug)))?;
    Ok(())
}

pub(super) fn remove(dir: &Path, slug: &str) -> Result<()> {
    match fs::remove_file(dir.join(file_name(slug))) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

enum CacheWriteOp {
    Save(String, Box<CachedSession>),
    Remove(String),
    Flush(mpsc::Sender<()>),
}

pub(super) struct CacheWriter {
    dir: PathBuf,
    tx: mpsc::Sender<CacheWriteOp>,
}

impl CacheWriter {
    pub(super) fn new(dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel::<CacheWriteOp>();
        let worker_dir = dir.clone();
        let _ = std::thread::Builder::new()
            .name("session-cache-writer".into())
            .spawn(move || {
                while let Ok(op) = rx.recv() {
                    match op {
                        CacheWriteOp::Save(slug, snapshot) => {
                            let _ = save(&worker_dir, &slug, &snapshot);
                        }
                        CacheWriteOp::Remove(slug) => {
                            let _ = remove(&worker_dir, &slug);
                        }
                        CacheWriteOp::Flush(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            });
        Self { dir, tx }
    }

    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(super) fn save_async(&self, slug: String, snapshot: CachedSession) {
        let _ = self.tx.send(CacheWriteOp::Save(slug, Box::new(snapshot)));
    }

    pub(super) fn save_chat(
        &self,
        slug: &str,
        chat: &Chat,
        fallback_session: Option<&acp::SavedSession>,
    ) {
        if chat.showing_cache || chat.restore == Some(acp::Restore::Unavailable) {
            return;
        }
        let Some(session) = chat.session.as_ref().or(fallback_session) else {
            return;
        };
        if let Some(snapshot) = CachedSession::from_chat(session.id.clone(), chat) {
            self.save_async(slug.to_owned(), snapshot);
        } else {
            self.remove_async(slug.to_owned());
        }
    }

    pub(super) fn remove_async(&self, slug: String) {
        let _ = self.tx.send(CacheWriteOp::Remove(slug));
    }

    pub(super) fn flush(&self, timeout: Duration) {
        let (ack_tx, ack_rx) = mpsc::channel();
        if self.tx.send(CacheWriteOp::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }

    pub(super) fn flush_handle(&self) -> Option<mpsc::Receiver<()>> {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.tx.send(CacheWriteOp::Flush(ack_tx)).ok()?;
        Some(ack_rx)
    }
}

fn same_tool(a: &Tool, b: &Tool) -> bool {
    a.title == b.title
        && a.kind == b.kind
        && a.name == b.name
        && a.status == b.status
        && a.interrupted == b.interrupted
        && a.edit_stats == b.edit_stats
        && (a.name.as_deref() != Some("codex/subagent")
            || (a.input.as_ref().and_then(codex_identity)
                == b.input.as_ref().and_then(codex_identity)
                && a.output.as_ref().and_then(codex_states)
                    == b.output.as_ref().and_then(codex_states)))
}

fn details_ended_ms(details: Option<&MessageDetails>) -> Option<i64> {
    details
        .and_then(|d| d.ended_at)
        .map(|t| t.timestamp_millis())
}

fn details_elapsed(details: Option<&MessageDetails>) -> Option<Duration> {
    details.and_then(|d| d.elapsed)
}

fn details_avg_tps_bits(details: Option<&MessageDetails>) -> Option<u32> {
    details
        .and_then(|d| d.avg_tokens_per_sec)
        .filter(|v| v.is_finite())
        .map(f32::to_bits)
}

fn details_steer(details: Option<&MessageDetails>) -> Option<SteerStatus> {
    details.and_then(|d| d.steer)
}

fn details_images_len(details: Option<&MessageDetails>) -> usize {
    details.map_or(0, |d| d.image_attachments.len())
}

#[cfg(test)]
fn same_entry(
    a: &Entry,
    b: &Entry,
    a_tools: &HashMap<ToolCallId, Tool>,
    b_tools: &HashMap<ToolCallId, Tool>,
) -> bool {
    match (a, b) {
        (
            Entry::Message(role_a, id_a, text_a, det_a),
            Entry::Message(role_b, id_b, text_b, det_b),
        ) => {
            if role_a != role_b || text_a != text_b {
                return false;
            }
            match role_a {
                RoleInChat::User => {
                    // Live user messages record local send timestamp and confirmed steer status
                    // while replayed user messages omit them; keep cache without flicker when
                    // text, steer status, and image count match.
                    let steer_matches = matches!(
                        (details_steer(det_a.as_ref()), details_steer(det_b.as_ref())),
                        (a, b) if a == b
                    ) || matches!(
                        (details_steer(det_a.as_ref()), details_steer(det_b.as_ref())),
                        (Some(SteerStatus::Confirmed), None)
                    );
                    steer_matches
                        && details_images_len(det_a.as_ref()) == details_images_len(det_b.as_ref())
                }
                RoleInChat::Agent => {
                    id_a == id_b
                        && details_ended_ms(det_a.as_ref()) == details_ended_ms(det_b.as_ref())
                        && details_elapsed(det_a.as_ref()) == details_elapsed(det_b.as_ref())
                }
                RoleInChat::Thought => id_a == id_b,
            }
        }
        (
            Entry::Thought {
                id: id_a,
                text: text_a,
                ..
            },
            Entry::Thought {
                id: id_b,
                text: text_b,
                ..
            },
        ) => id_a == id_b && text_a == text_b,
        (Entry::Tools { ids: ids_a }, Entry::Tools { ids: ids_b }) => {
            ids_a == ids_b
                && ids_a
                    .iter()
                    .all(|id| match (a_tools.get(id), b_tools.get(id)) {
                        (Some(ta), Some(tb)) => same_tool(ta, tb),
                        (None, None) => true,
                        _ => false,
                    })
        }
        _ => false,
    }
}

pub(super) fn same_structure_entry(a: &Entry, b: &Entry) -> bool {
    match (a, b) {
        (Entry::Message(role_a, _, text_a, _), Entry::Message(role_b, _, text_b, _)) => {
            role_a == role_b && text_a == text_b
        }
        (
            Entry::Thought {
                id: id_a,
                text: text_a,
                ..
            },
            Entry::Thought {
                id: id_b,
                text: text_b,
                ..
            },
        ) => id_a == id_b && text_a == text_b,
        (Entry::Tools { ids: ids_a }, Entry::Tools { ids: ids_b }) => ids_a == ids_b,
        _ => false,
    }
}

pub(super) fn same_structure_entries(cached: &[Entry], live: &[Entry]) -> bool {
    cached.len() == live.len()
        && cached
            .iter()
            .zip(live)
            .all(|(a, b)| same_structure_entry(a, b))
}

pub(super) struct PatchOutcome {
    pub(super) remeasure_entries: Vec<usize>,
    pub(super) meaningful_change: bool,
}

/// Patches metadata, images, and tool summary changes in-place across a structurally
/// identical prefix so the live `Transcript`, parsed `MarkdownCache`, and user scroll
/// position stay completely undisturbed.
pub(super) fn patch_matching_prefix(
    cached_entries: &mut [Entry],
    cached_tools: &HashMap<ToolCallId, Tool>,
    cached_turn_timings: &mut HashMap<usize, MessageDetails>,
    live_entries: &mut [Entry],
    live_tools: &HashMap<ToolCallId, Tool>,
    live_turn_timings: HashMap<usize, MessageDetails>,
) -> PatchOutcome {
    let mut remeasure_entries = Vec::new();
    let mut meaningful_change = false;
    let count = cached_entries.len().min(live_entries.len());
    for idx in 0..count {
        match (&mut cached_entries[idx], &mut live_entries[idx]) {
            (
                Entry::Message(RoleInChat::User, id_a, _, det_a),
                Entry::Message(RoleInChat::User, id_b, _, det_b),
            ) => {
                if id_a != id_b {
                    *id_a = id_b.clone();
                }
                let steer_a = details_steer(det_a.as_ref());
                let steer_b = details_steer(det_b.as_ref());
                let steer_changed = steer_a != steer_b
                    && !matches!((steer_a, steer_b), (Some(SteerStatus::Confirmed), None));
                if steer_changed {
                    det_a.get_or_insert_with(MessageDetails::default).steer = steer_b;
                    remeasure_entries.push(idx);
                    meaningful_change = true;
                }
                if let Some(live_det) = det_b.as_mut() {
                    if let Some(notification) = live_det.notification
                        && det_a.as_ref().and_then(|d| d.notification) != Some(notification)
                    {
                        det_a
                            .get_or_insert_with(MessageDetails::default)
                            .notification = Some(notification);
                        meaningful_change = true;
                    }
                    if !live_det.images.is_empty()
                        && details_images_len(det_a.as_ref()) != live_det.image_attachments.len()
                    {
                        let target = det_a.get_or_insert_with(MessageDetails::default);
                        target.images = std::mem::take(&mut live_det.images);
                        target.image_attachments = std::mem::take(&mut live_det.image_attachments);
                        remeasure_entries.push(idx);
                        meaningful_change = true;
                    }
                }
            }
            (
                Entry::Message(RoleInChat::Agent, id_a, _, det_a),
                Entry::Message(RoleInChat::Agent, id_b, _, det_b),
            ) => {
                if id_a != id_b {
                    *id_a = id_b.clone();
                    meaningful_change = true;
                }
                let live_has_timing = det_b.as_ref().is_some_and(|d| {
                    d.ended_at.is_some()
                        || d.elapsed.is_some()
                        || d.avg_tokens_per_sec.is_some()
                });
                if live_has_timing
                    && (details_ended_ms(det_a.as_ref()) != details_ended_ms(det_b.as_ref())
                        || details_elapsed(det_a.as_ref()) != details_elapsed(det_b.as_ref())
                        || details_avg_tps_bits(det_a.as_ref())
                            != details_avg_tps_bits(det_b.as_ref()))
                {
                    let live_det = det_b.as_ref().unwrap();
                    let target = det_a.get_or_insert_with(MessageDetails::default);
                    if live_det.ended_at.is_some() {
                        target.ended_at = live_det.ended_at;
                    }
                    if live_det.elapsed.is_some() {
                        target.elapsed = live_det.elapsed;
                    }
                    if live_det.avg_tokens_per_sec.is_some() {
                        target.avg_tokens_per_sec = live_det.avg_tokens_per_sec;
                    }
                    meaningful_change = true;
                }
            }
            (Entry::Tools { ids }, Entry::Tools { .. }) => {
                let summary_changed =
                    ids.iter()
                        .any(|id| match (cached_tools.get(id), live_tools.get(id)) {
                            (Some(ta), Some(tb)) => !same_tool(ta, tb),
                            (None, None) => false,
                            _ => true,
                        });
                if summary_changed {
                    remeasure_entries.push(idx);
                    meaningful_change = true;
                }
            }
            _ => {}
        }
    }
    // Merge restored disk turn_timings without wiping live in-memory turn_timings that
    // were never persisted as `turn:{key}` (normal turns persist by reply key instead).
    for (idx, live_det) in live_turn_timings {
        let differs = cached_turn_timings.get(&idx).is_none_or(|cached_det| {
            details_ended_ms(Some(cached_det)) != details_ended_ms(Some(&live_det))
                || cached_det.elapsed != live_det.elapsed
        });
        if differs {
            cached_turn_timings.insert(idx, live_det);
            meaningful_change = true;
        }
    }
    PatchOutcome {
        remeasure_entries,
        meaningful_change,
    }
}

pub(super) enum AnchorSignature {
    Message {
        role: RoleInChat,
        text_hash: [u8; 32],
    },
    Thought {
        id: Option<String>,
        text_hash: [u8; 32],
    },
    Tools {
        first_id: Option<ToolCallId>,
    },
}

pub(super) fn capture_anchor(entry: &Entry) -> AnchorSignature {
    match entry {
        Entry::Message(role, _, text, _) => AnchorSignature::Message {
            role: *role,
            text_hash: Sha256::digest(text.as_bytes()).into(),
        },
        Entry::Thought { id, text, .. } => AnchorSignature::Thought {
            id: id.clone(),
            text_hash: Sha256::digest(text.as_bytes()).into(),
        },
        Entry::Tools { ids } => AnchorSignature::Tools {
            first_id: ids.first().cloned(),
        },
    }
}

fn entry_matches_anchor(entry: &Entry, anchor: &AnchorSignature) -> bool {
    match (entry, anchor) {
        (
            Entry::Message(role, _, text, _),
            AnchorSignature::Message {
                role: a_role,
                text_hash,
            },
        ) => role == a_role && Sha256::digest(text.as_bytes()).as_slice() == text_hash,
        (
            Entry::Thought { id, text, .. },
            AnchorSignature::Thought {
                id: a_id,
                text_hash,
            },
        ) => id == a_id && Sha256::digest(text.as_bytes()).as_slice() == text_hash,
        (Entry::Tools { ids }, AnchorSignature::Tools { first_id }) => {
            first_id.as_ref().is_some_and(|id| ids.contains(id))
        }
        _ => false,
    }
}

/// Finds the entry index in `next_entries` that best corresponds to the viewport's previous
/// anchor entry so mid-history divergence still preserves the user's reading position.
pub(super) fn find_anchor_entry(
    next_entries: &[Entry],
    prev_index: usize,
    anchor: &AnchorSignature,
) -> Option<usize> {
    if next_entries.is_empty() {
        return None;
    }
    next_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry_matches_anchor(entry, anchor))
        .min_by_key(|(idx, _)| idx.abs_diff(prev_index))
        .map(|(idx, _)| idx)
        .or_else(|| Some(prev_index.min(next_entries.len().saturating_sub(1))))
}

#[cfg(test)]
fn same_transcript(cached: &Chat, live: &Chat) -> bool {
    if cached.entries.len() != live.entries.len()
        || cached.fork_context != live.fork_context
        || cached.turn_timings.len() != live.turn_timings.len()
    {
        return false;
    }
    for (idx, live_det) in &live.turn_timings {
        let Some(cached_det) = cached.turn_timings.get(idx) else {
            return false;
        };
        if details_ended_ms(Some(cached_det)) != details_ended_ms(Some(live_det))
            || cached_det.elapsed != live_det.elapsed
        {
            return false;
        }
    }
    cached
        .entries
        .iter()
        .zip(&live.entries)
        .all(|(a, b)| same_entry(a, b, &cached.tools, &live.tools))
}

pub(super) fn preserve_ui_state_parts(
    previous: &Chat,
    next_entries: &mut [Entry],
    next_tools: &mut HashMap<ToolCallId, Tool>,
    next_activity_expanded: &mut HashMap<usize, bool>,
) -> bool {
    for (id, prev_tool) in &previous.tools {
        if prev_tool.expanded
            && let Some(next_tool) = next_tools.get_mut(id)
        {
            next_tool.expanded = true;
        }
    }
    let expanded_thought_ids: HashMap<&str, bool> = previous
        .entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Thought {
                id: Some(id),
                expanded: true,
                ..
            } => Some((id.as_str(), true)),
            _ => None,
        })
        .collect();
    for (index, entry) in next_entries.iter_mut().enumerate() {
        match entry {
            Entry::Thought { id, text, expanded } => {
                let matched_id = id
                    .as_deref()
                    .is_some_and(|key| expanded_thought_ids.contains_key(key));
                let matched_pos = matches!(
                    previous.entries.get(index),
                    Some(Entry::Thought { text: prev_text, expanded: true, .. }) if prev_text == text
                );
                if matched_id || matched_pos {
                    *expanded = true;
                }
            }
            Entry::Message(RoleInChat::User, _, text, details) => {
                if let Some(Entry::Message(RoleInChat::User, _, prev_text, Some(prev_details))) =
                    previous.entries.get(index)
                    && prev_text == text
                {
                    if details_steer(details.as_ref()).is_none()
                        && let Some(steer @ SteerStatus::Confirmed) = prev_details.steer
                    {
                        details.get_or_insert_with(MessageDetails::default).steer = Some(steer);
                    }
                    if let Some(notification) = prev_details.notification
                        && details.as_ref().and_then(|d| d.notification).is_none()
                    {
                        details
                            .get_or_insert_with(MessageDetails::default)
                            .notification = Some(notification);
                    }
                }
            }
            _ => {}
        }
    }
    for (&index, &open) in &previous.activity_expanded {
        if next_entries
            .get(index)
            .is_some_and(|entry| !matches!(entry, Entry::Message(..)))
        {
            next_activity_expanded.insert(index, open);
        }
    }
    previous.fork_expanded
}

#[cfg(test)]
pub(super) fn preserve_ui_state(previous: &Chat, next: &mut Chat) {
    next.fork_expanded = preserve_ui_state_parts(
        previous,
        &mut next.entries,
        &mut next.tools,
        &mut next.activity_expanded,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent::Agent,
        store::Library,
        ui::acp_chat::{ForkTurn, Phase, ReadingState, plan::PlanContent},
    };
    use agent_client_protocol::v1::schema::{PlanEntry, PlanEntryPriority, PlanEntryStatus};
    use serde_json::json;

    fn sample_chat() -> Chat {
        let now = chrono::DateTime::from_timestamp_millis(1_734_400_000_000)
            .unwrap()
            .with_timezone(&chrono::Local);
        let mut chat = Chat::default();
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "帮我检查缓存逻辑".into(),
            Some(MessageDetails {
                ended_at: Some(now),
                ..MessageDetails::default()
            }),
        ));
        chat.entries.push(Entry::Thought {
            id: Some("thought-1".into()),
            text: "先核对数据结构".into(),
            expanded: false,
        });
        let tool_id = ToolCallId::new("tool-1");
        chat.entries.push(Entry::Tools {
            ids: vec![tool_id.clone()],
        });
        chat.tools.insert(
            tool_id,
            Tool {
                title: "读取文件".into(),
                kind: ToolKind::Read,
                name: Some("read_file".into()),
                status: ToolCallStatus::Completed,
                interrupted: None,
                expanded: false,
                input: Some(json!({"path": "src/main.rs"})),
                locations: vec!["src/main.rs".into()],
                content: vec![
                    ToolResult::Text("输出", "ok".into()),
                    ToolResult::Diff("src/main.rs".into(), "@@ -1 +1 @@\n-a\n+b\n".into(), 1, 1),
                ],
                output: Some(json!({"ok": true})),
                edit_stats: Some((1, 1)),
            },
        );
        chat.entries.push(Entry::Message(
            RoleInChat::Agent,
            Some("msg-1".into()),
            "检查完成，一切正常。".into(),
            Some(MessageDetails {
                ended_at: Some(now),
                elapsed: Some(Duration::from_millis(1250)),
                ..MessageDetails::default()
            }),
        ));
        chat.turn_timings.insert(
            0,
            MessageDetails {
                ended_at: Some(now),
                elapsed: Some(Duration::from_millis(1500)),
                ..MessageDetails::default()
            },
        );
        chat.plan.restore_plans(vec![StoredPlan {
            id: "__default__".into(),
            explanation: Some("计划".into()),
            content: PlanContent::Checklist(vec![PlanEntry::new(
                "实现缓存",
                PlanEntryPriority::High,
                PlanEntryStatus::Completed,
            )]),
        }]);
        chat.usage = acp::ContextUsage {
            context_used: Some(1200),
            context_size: Some(200_000),
            ..acp::ContextUsage::default()
        };
        chat.fork_context = Some(ForkSeed {
            origin_name: "原会话".into(),
            origin_slug: Some("origin".into()),
            message_count: 2,
            omitted_count: 0,
            context_prompt: "ctx".into(),
            turns: vec![ForkTurn {
                speaker: "用户".into(),
                body: "hello".into(),
            }],
        });
        chat.last_activity_at = Some(now);
        chat
    }

    #[test]
    fn cache_roundtrip_and_session_validation() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionId::new("sess-1");
        let original = sample_chat();
        let snapshot = CachedSession::from_chat(session.clone(), &original).unwrap();
        save(dir.path(), "slug-1", &snapshot).unwrap();

        assert!(load(dir.path(), "slug-1", &SessionId::new("other")).is_none());

        let loaded = load(dir.path(), "slug-1", &session).unwrap();
        let mut restored = Chat::default();
        loaded.apply_to(&mut restored, None, "slug-1");

        assert!(restored.showing_cache);
        assert_eq!(restored.cache_session.as_ref(), Some(&session));
        assert!(same_transcript(&restored, &original));
        assert_eq!(restored.plan.plans, original.plan.plans);
        assert_eq!(restored.usage, original.usage);
        assert_eq!(restored.fork_context, original.fork_context);

        remove(dir.path(), "slug-1").unwrap();
        assert!(load(dir.path(), "slug-1", &session).is_none());
    }

    #[test]
    fn reconcile_load_matching_replay_keeps_cache_and_user_toggles() {
        let dir = tempfile::tempdir().unwrap();
        let session_id = SessionId::new("sess-match");
        let saved = acp::SavedSession {
            id: session_id.clone(),
            cwd: PathBuf::from("."),
        };
        let original = sample_chat();
        save(
            dir.path(),
            "slug-match",
            &CachedSession::from_chat(session_id.clone(), &original).unwrap(),
        )
        .unwrap();

        let mut chat = Chat {
            core: yi_session::Session::new(Phase::Connecting),
            ..Chat::default()
        };
        load(dir.path(), "slug-match", &session_id)
            .unwrap()
            .apply_to(&mut chat, None, "slug-match");
        // User interacts with cached transcript while connecting.
        chat.reading = ReadingState::History;
        if let Entry::Thought { expanded, .. } = &mut chat.entries[1] {
            *expanded = true;
        }
        chat.tools
            .get_mut(&ToolCallId::new("tool-1"))
            .unwrap()
            .expanded = true;

        // Live replay produces matching entries (with User details omitted, as providers do).
        let mut staging = sample_chat();
        staging.core.phase = Phase::Connecting;
        if let Entry::Message(RoleInChat::User, _, _, details) = &mut staging.entries[0] {
            *details = None;
        }
        // Clear turn_timings to match no ReplyTimings dir.
        chat.turn_timings.clear();
        staging.turn_timings.clear();
        chat.replay_staging = Some(Box::new(staging));

        let outcome = chat.reconcile_replay_staging(
            "slug-match",
            &saved,
            acp::Restore::Load,
            Some(Agent::CodexChat),
            &Library::default(),
            None,
        );

        assert!(!outcome.transcript_replaced);
        assert!(!outcome.should_save_cache);
        assert!(!chat.showing_cache);
        assert_eq!(chat.reading, ReadingState::History);
        assert!(matches!(
            chat.entries[1],
            Entry::Thought { expanded: true, .. }
        ));
        assert!(chat.tools[&ToolCallId::new("tool-1")].expanded);
    }

    #[test]
    fn reconcile_load_divergent_replay_replaces_and_preserves_toggles() {
        let session_id = SessionId::new("sess-diff");
        let saved = acp::SavedSession {
            id: session_id.clone(),
            cwd: PathBuf::from("."),
        };
        let mut chat = sample_chat();
        chat.core.phase = Phase::Connecting;
        chat.showing_cache = true;
        chat.cache_session = Some(session_id.clone());
        chat.tools
            .get_mut(&ToolCallId::new("tool-1"))
            .unwrap()
            .expanded = true;

        let mut staging = sample_chat();
        staging.core.phase = Phase::Connecting;
        if let Some(Entry::Message(RoleInChat::Agent, _, text, _)) = staging.entries.last_mut() {
            *text = "在外部 CLI 里改写后的回复".into();
        }
        staging.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "在外部 CLI 里继续聊的新问题".into(),
            None,
        ));
        chat.replay_staging = Some(Box::new(staging));

        let outcome = chat.reconcile_replay_staging(
            "slug-diff",
            &saved,
            acp::Restore::Load,
            Some(Agent::CodexChat),
            &Library::default(),
            None,
        );

        assert!(outcome.transcript_replaced);
        assert!(outcome.should_save_cache);
        assert!(!chat.showing_cache);
        assert_eq!(chat.entries.len(), 5);
        assert!(chat.tools[&ToolCallId::new("tool-1")].expanded);
    }

    #[test]
    fn reconcile_load_updates_usage_without_replacing_matching_transcript() {
        let session_id = SessionId::new("sess-meta");
        let saved = acp::SavedSession {
            id: session_id.clone(),
            cwd: PathBuf::from("."),
        };
        let mut chat = sample_chat();
        chat.turn_timings.clear();
        chat.core.phase = Phase::Connecting;
        chat.showing_cache = true;
        chat.cache_session = Some(session_id.clone());

        let mut staging = sample_chat();
        staging.turn_timings.clear();
        staging.core.phase = Phase::Connecting;
        staging.usage.context_used = Some(2400);
        chat.replay_staging = Some(Box::new(staging));

        let outcome = chat.reconcile_replay_staging(
            "slug-meta",
            &saved,
            acp::Restore::Load,
            Some(Agent::CodexChat),
            &Library::default(),
            None,
        );

        assert!(!outcome.transcript_replaced);
        assert!(outcome.should_save_cache);
        assert!(!chat.showing_cache);
        assert_eq!(chat.usage.context_used, Some(2400));
    }

    #[test]
    fn reconcile_resume_without_replay_keeps_cached_history() {
        let session_id = SessionId::new("sess-resume");
        let saved = acp::SavedSession {
            id: session_id.clone(),
            cwd: PathBuf::from("."),
        };
        let mut chat = sample_chat();
        chat.core.phase = Phase::Connecting;
        chat.showing_cache = true;
        chat.cache_session = Some(session_id.clone());
        chat.replay_staging = Some(Box::new(Chat {
            core: yi_session::Session::new(Phase::Connecting),
            ..Chat::default()
        }));

        let outcome = chat.reconcile_replay_staging(
            "slug-resume",
            &saved,
            acp::Restore::Resume,
            Some(Agent::AntigravityChat),
            &Library::default(),
            None,
        );

        assert!(!outcome.transcript_replaced);
        assert!(!chat.showing_cache);
        assert_eq!(chat.entries.len(), 4);
    }

    #[test]
    fn reconcile_resume_mismatched_session_discards_stale_cache() {
        let saved = acp::SavedSession {
            id: SessionId::new("sess-new"),
            cwd: PathBuf::from("."),
        };
        let mut chat = sample_chat();
        chat.core.phase = Phase::Connecting;
        chat.showing_cache = true;
        chat.cache_session = Some(SessionId::new("sess-old"));
        chat.replay_staging = Some(Box::new(Chat {
            core: yi_session::Session::new(Phase::Connecting),
            ..Chat::default()
        }));

        let outcome = chat.reconcile_replay_staging(
            "slug-stale",
            &saved,
            acp::Restore::Resume,
            Some(Agent::AntigravityChat),
            &Library::default(),
            None,
        );

        assert!(outcome.transcript_replaced);
        assert!(!chat.showing_cache);
        assert!(chat.entries.is_empty());
    }

    #[test]
    fn disconnect_while_opening_preserves_cache_and_clears_uncached() {
        let mut cached = sample_chat();
        cached.core.phase = Phase::Connecting;
        cached.showing_cache = true;
        cached.replay_staging = Some(Box::new(Chat::default()));
        cached.disconnect("连接失败".into());
        assert_eq!(cached.core.phase, Phase::Offline);
        assert!(cached.replay_staging.is_none());
        assert_eq!(cached.entries.len(), 4);

        let mut uncached = sample_chat();
        uncached.core.phase = Phase::Connecting;
        uncached.showing_cache = false;
        uncached.disconnect("连接失败".into());
        assert_eq!(uncached.core.phase, Phase::Offline);
        assert!(uncached.entries.is_empty());
    }

    #[test]
    fn cache_writer_orders_save_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let writer = CacheWriter::new(dir.path().to_path_buf());
        let session = SessionId::new("sess-async");
        let snapshot = CachedSession::from_chat(session.clone(), &sample_chat()).unwrap();
        writer.save_async("slug-async".into(), snapshot);
        writer.flush(Duration::from_secs(2));
        assert!(load(dir.path(), "slug-async", &session).is_some());

        writer.remove_async("slug-async".into());
        writer.flush(Duration::from_secs(2));
        assert!(load(dir.path(), "slug-async", &session).is_none());
    }

    #[test]
    fn compact_codex_tools_keep_identity_and_notice_only_state_changes() {
        let mut live = Tool {
            name: Some("codex/subagent".into()),
            status: ToolCallStatus::Completed,
            input: Some(json!({
                "agentThreadId": "child", "kind": "started", "agentPath": "/review",
                "model": "small", "prompt": "p".repeat(SMALL_TOOL_FIELD_BYTES)
            })),
            output: Some(json!({
                "child": {"status": "running", "message": "r".repeat(SMALL_TOOL_FIELD_BYTES)},
                "peer": {"status": "completed"}
            })),
            ..Tool::default()
        };
        let cached: Tool = CachedTool::compact(&live).into();
        assert_eq!(
            cached.input,
            Some(json!({
                "agentThreadId": "child", "kind": "started", "agentPath": "/review", "model": "small"
            }))
        );
        assert_eq!(
            cached.output,
            Some(json!({
                "child": {"status": "running"}, "peer": {"status": "completed"}
            }))
        );
        assert!(same_tool(&cached, &live));
        live.output.as_mut().unwrap()["child"]["status"] = json!("completed");
        assert!(!same_tool(&cached, &live));
        let completed: Tool = CachedTool::compact(&live).into();
        live.input.as_mut().unwrap()["agentThreadId"] = json!("other");
        assert!(!same_tool(&completed, &live));
    }

    #[test]
    fn tool_payload_budget_compacts_older_tools_and_upgrades_on_reconcile() {
        let session_id = SessionId::new("sess-budget");
        let saved = acp::SavedSession {
            id: session_id.clone(),
            cwd: PathBuf::from("."),
        };
        let mut live = Chat::default();
        let old_id = ToolCallId::new("tool-old");
        let new_id = ToolCallId::new("tool-new");
        live.entries.push(Entry::Tools {
            ids: vec![old_id.clone(), new_id.clone()],
        });
        live.tools.insert(
            old_id.clone(),
            Tool {
                title: "旧大输出".into(),
                kind: ToolKind::Edit,
                name: Some("edit_file".into()),
                status: ToolCallStatus::Completed,
                content: vec![ToolResult::Diff(
                    "src/old.rs".into(),
                    "x".repeat(MAX_TOOL_DETAILS_BYTES + 1024),
                    10,
                    5,
                )],
                edit_stats: Some((10, 5)),
                ..Tool::default()
            },
        );
        live.tools.insert(
            new_id.clone(),
            Tool {
                title: "最新工具".into(),
                kind: ToolKind::Read,
                name: Some("read_file".into()),
                status: ToolCallStatus::Completed,
                content: vec![ToolResult::Text("输出", "recent ok".into())],
                ..Tool::default()
            },
        );

        let snapshot = CachedSession::from_chat(session_id.clone(), &live).unwrap();
        let mut restored = Chat {
            core: yi_session::Session::new(Phase::Connecting),
            ..Chat::default()
        };
        snapshot.apply_to(&mut restored, None, "slug-budget");

        // Older oversized tool was compacted while keeping summary + diff path in locations;
        // newest tool kept full content.
        assert!(restored.tools[&old_id].content.is_empty());
        assert_eq!(restored.tools[&old_id].locations, vec!["src/old.rs"]);
        assert_eq!(restored.tools[&old_id].edit_stats, Some((10, 5)));
        assert_eq!(restored.tools[&new_id].content.len(), 1);

        // User expands the older tool while connecting; reconcile matches without rebuilding
        // transcript and upgrades `restored.tools` with full live content.
        restored.tools.get_mut(&old_id).unwrap().expanded = true;
        live.core.phase = Phase::Connecting;
        restored.replay_staging = Some(Box::new(live));

        let outcome = restored.reconcile_replay_staging(
            "slug-budget",
            &saved,
            acp::Restore::Load,
            Some(Agent::CodexChat),
            &Library::default(),
            None,
        );
        assert!(!outcome.transcript_replaced);
        assert_eq!(restored.tools[&old_id].content.len(), 1);
        assert!(restored.tools[&old_id].expanded);
    }

    #[gpui::test]
    fn cached_large_reply_is_not_blank_on_first_frame_before_async_parse(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ui::Workspace;
        use crate::ui::acp_chat::Phase;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = crate::store::Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::CodexChat).unwrap();
        let test_slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let big_reply = format!(
            "{}\n\n```mermaid\nflowchart TB\n    A[\"阶段一\"] --> B[\"阶段二\"]\n```\n\n**总结结论。**\n",
            (0..80)
                .map(|i| format!(
                    "### 章节 {i}\n\n这是一段用于验证超过 4KB 异步解析阈值的大段回复在缓存首帧就能立即呈现的文本内容。"
                ))
                .collect::<Vec<_>>()
                .join("\n\n")
        );
        assert!(big_reply.len() > 8 * 1024);

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(std::path::Path::to_path_buf);
            workspace
        });

        workspace.update(cx, |ws, cx| {
            let chat = ws.chats.tasks.entry(test_slug.clone()).or_default();
            chat.core.phase = Phase::Connecting;
            chat.showing_cache = true;
            chat.entries.push(Entry::Message(
                RoleInChat::User,
                None,
                "现在的原理是什么".into(),
                None,
            ));
            chat.entries.push(Entry::Message(
                RoleInChat::Agent,
                Some("msg-big".into()),
                big_reply.clone(),
                None,
            ));
            chat.entries.push(Entry::Message(
                RoleInChat::User,
                None,
                "测试响应，无需处理".into(),
                None,
            ));
            chat.entries.push(Entry::Message(
                RoleInChat::Agent,
                Some("msg-tail".into()),
                "收到，响应正常。".into(),
                None,
            ));
            chat.transcript.sync(&chat.entries, false);
            cx.notify();
        });

        // Frame 0 BEFORE background async Markdown parse finishes: row 1 must render its
        // fallback text with real height so FollowMode::Tail lands inside row 1 (not collapsed
        // to an empty gap revealing row 0 right above row 2).
        cx.update(|w, cx| w.draw(cx).clear(cx));
        let frame0_top = workspace.read_with(cx, |ws, _| {
            ws.chats.tasks[&test_slug]
                .transcript
                .list
                .logical_scroll_top()
        });
        assert_eq!(
            frame0_top.item_ix, 1,
            "large cached reply should fill the viewport on frame 0 instead of collapsing past row 1, got {frame0_top:?}"
        );
        assert!(
            frame0_top.offset_in_item > gpui::px(200.),
            "large cached reply should have real fallback height on frame 0, got {frame0_top:?}"
        );

        // After async parse + Mermaid layout settles, row 1 is marked ready with full rich height.
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        let settled_h1 = workspace.read_with(cx, |ws, _| {
            ws.chats.tasks[&test_slug]
                .transcript
                .list
                .bounds_for_item(1)
                .map(|b| f32::from(b.size.height))
        });
        assert!(
            settled_h1.is_some_and(|h| h > 1000.0),
            "settled rich Markdown + Mermaid reply should have full height, got {settled_h1:?}"
        );
    }

    #[test]
    fn replay_buffer_reconciles_matching_and_divergent_and_resume() {
        use super::super::replay::ReplayBuffer;
        use agent_client_protocol::v1::schema::{
            ContentChunk, SessionUpdate, ToolCall, ToolCallId, ToolCallStatus,
        };

        let dir = tempfile::tempdir().unwrap();
        let saved = acp::SavedSession {
            id: SessionId::new("sess-replay-buf"),
            cwd: dir.path().to_path_buf(),
        };
        let tool_id = ToolCallId::new("tool-rb-1");

        let mut source = Chat::default();
        source.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "帮我检查一下".into(),
            None,
        ));
        source.entries.push(Entry::Tools {
            ids: vec![tool_id.clone()],
        });
        source.tools.insert(
            tool_id.clone(),
            Tool {
                title: "检查文件".into(),
                kind: ToolKind::Read,
                name: None,
                status: ToolCallStatus::Completed,
                interrupted: None,
                expanded: false,
                input: None,
                locations: vec!["src/main.rs".into()],
                content: vec![ToolResult::Text("输出", "ok".into())],
                output: None,
                edit_stats: None,
            },
        );
        source.entries.push(Entry::Message(
            RoleInChat::Agent,
            Some("reply-1".into()),
            "检查完成。".into(),
            None,
        ));

        let snap = CachedSession::from_chat(saved.id.clone(), &source).unwrap();
        save(dir.path(), "slug-rb", &snap).unwrap();

        // 1) Matching ReplayBuffer upgrades tools while keeping scroll/transcript & user expansion.
        let mut cached_chat = Chat::default();
        load_hydrated(dir.path(), None, "slug-rb", &saved.id)
            .unwrap()
            .apply_to(&mut cached_chat);
        cached_chat.reading = ReadingState::History;
        cached_chat.tools.get_mut(&tool_id).unwrap().expanded = true;

        let mut matching = ReplayBuffer::default();
        matching.apply_update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "帮我检查一下".into(),
        )));
        matching.apply_update(SessionUpdate::ToolCall(
            ToolCall::new(tool_id.clone(), "检查文件")
                .kind(ToolKind::Read)
                .status(ToolCallStatus::Completed),
        ));
        matching.apply_update(SessionUpdate::AgentMessageChunk(
            ContentChunk::new("检查完成。".into()).message_id("reply-1"),
        ));
        matching.finalize_ready(
            "slug-rb",
            &saved,
            acp::Restore::Load,
            Agent::CodexChat,
            None,
        );

        let outcome = cached_chat.reconcile_replay_buffer(
            "slug-rb",
            &saved,
            acp::Restore::Load,
            &Library::default(),
            matching,
        );
        assert!(!outcome.transcript_replaced);
        assert!(!cached_chat.showing_cache);
        assert_eq!(cached_chat.reading, ReadingState::History);
        assert!(cached_chat.tools[&tool_id].expanded);

        // 2) Restore::Resume with empty ReplayBuffer preserves cached history for same session.
        let mut resume_chat = Chat::default();
        load_hydrated(dir.path(), None, "slug-rb", &saved.id)
            .unwrap()
            .apply_to(&mut resume_chat);
        let mut empty_buf = ReplayBuffer::default();
        empty_buf.finalize_ready(
            "slug-rb",
            &saved,
            acp::Restore::Resume,
            Agent::CodexChat,
            None,
        );
        let outcome = resume_chat.reconcile_replay_buffer(
            "slug-rb",
            &saved,
            acp::Restore::Resume,
            &Library::default(),
            empty_buf,
        );
        assert!(!outcome.transcript_replaced);
        assert!(!outcome.should_save_cache);
        assert!(!resume_chat.showing_cache);
        assert_eq!(resume_chat.entries.len(), 3);

        // 3) Uncached cold open moves ReplayBuffer directly into Chat.
        let mut cold_chat = Chat::default();
        let mut cold_buf = ReplayBuffer::default();
        cold_buf.apply_update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "冷启动问题".into(),
        )));
        cold_buf.apply_update(SessionUpdate::AgentMessageChunk(
            ContentChunk::new("冷启动回复".into()).message_id("cold-1"),
        ));
        cold_buf.finalize_ready(
            "slug-cold",
            &saved,
            acp::Restore::Load,
            Agent::CodexChat,
            None,
        );
        let outcome = cold_chat.reconcile_replay_buffer(
            "slug-cold",
            &saved,
            acp::Restore::Load,
            &Library::default(),
            cold_buf,
        );
        assert!(!outcome.transcript_replaced);
        assert!(outcome.should_save_cache);
        assert_eq!(cold_chat.entries.len(), 2);

        // 4) Divergent ReplayBuffer replaces transcript and preserves tool expansion.
        let mut div_chat = Chat::default();
        load_hydrated(dir.path(), None, "slug-rb", &saved.id)
            .unwrap()
            .apply_to(&mut div_chat);
        div_chat.tools.get_mut(&tool_id).unwrap().expanded = true;
        let mut div_buf = ReplayBuffer::default();
        div_buf.apply_update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "帮我检查一下".into(),
        )));
        div_buf.apply_update(SessionUpdate::ToolCall(
            ToolCall::new(tool_id.clone(), "检查文件")
                .kind(ToolKind::Read)
                .status(ToolCallStatus::Completed),
        ));
        div_buf.apply_update(SessionUpdate::AgentMessageChunk(
            ContentChunk::new("新版本回复。".into()).message_id("reply-1"),
        ));
        div_buf.finalize_ready(
            "slug-rb",
            &saved,
            acp::Restore::Load,
            Agent::CodexChat,
            None,
        );
        let outcome = div_chat.reconcile_replay_buffer(
            "slug-rb",
            &saved,
            acp::Restore::Load,
            &Library::default(),
            div_buf,
        );
        assert!(outcome.transcript_replaced);
        assert!(outcome.should_save_cache);
        assert!(div_chat.tools[&tool_id].expanded);
        assert!(matches!(
            div_chat.entries.last(),
            Some(Entry::Message(RoleInChat::Agent, _, text, _)) if text == "新版本回复。"
        ));
    }

    #[test]
    fn hydrated_cache_restores_persisted_user_images() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("session-cache");
        let timing_dir = dir.path().join("reply-timings");
        let saved = acp::SavedSession {
            id: SessionId::new("sess-img"),
            cwd: dir.path().to_path_buf(),
        };
        let slug = "slug-img";

        // Encode a valid 1x1 PNG on disk via ReplyTimings.
        let mut png_bytes = Vec::new();
        let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .unwrap();

        let mut timings = ReplyTimings::load(&timing_dir, slug, &saved.id).unwrap();
        let mut occurrences = HashMap::new();
        let key = transcript::user_image_key("带图消息", &mut occurrences);
        timings
            .record_user_images(key, &[("png", png_bytes)])
            .unwrap();
        assert!(has_user_images(Some(&timing_dir), slug));
        assert!(!has_user_images(Some(&timing_dir), "slug-without-images"));

        let mut source = Chat::default();
        source.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "带图消息".into(),
            None,
        ));
        let snap = CachedSession::from_chat(saved.id.clone(), &source).unwrap();
        save(&cache_dir, slug, &snap).unwrap();

        let hydrated = load_hydrated(&cache_dir, Some(&timing_dir), slug, &saved.id).unwrap();
        let mut restored = Chat::default();
        hydrated.apply_to(&mut restored);
        match &restored.entries[0] {
            Entry::Message(RoleInChat::User, _, _, Some(details)) => {
                assert_eq!(details.images.len(), 1);
                assert_eq!(details.image_attachments.len(), 1);
            }
            _ => panic!("expected user message with restored image"),
        }
    }

    #[test]
    fn confirmed_steer_status_persists_through_cache_and_replay() {
        let dir = tempfile::tempdir().unwrap();
        let saved = acp::SavedSession {
            id: SessionId::new("sess-steer"),
            cwd: dir.path().to_path_buf(),
        };
        let mut source = Chat::default();
        source.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "第一条".into(),
            Some(MessageDetails {
                steer: Some(SteerStatus::Confirmed),
                ..MessageDetails::default()
            }),
        ));
        source.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "未完插话".into(),
            Some(MessageDetails {
                steer: Some(SteerStatus::Pending),
                ..MessageDetails::default()
            }),
        ));

        let snap = CachedSession::from_chat(saved.id.clone(), &source).unwrap();
        save(dir.path(), "slug-steer", &snap).unwrap();
        let loaded = load(dir.path(), "slug-steer", &saved.id).unwrap();
        let mut restored = Chat::default();
        loaded.apply_to(&mut restored, None, "slug-steer");

        assert_eq!(
            details_steer(match &restored.entries[0] {
                Entry::Message(_, _, _, d) => d.as_ref(),
                _ => None,
            }),
            Some(SteerStatus::Confirmed)
        );
        assert_eq!(
            details_steer(match &restored.entries[1] {
                Entry::Message(_, _, _, d) => d.as_ref(),
                _ => None,
            }),
            Some(SteerStatus::Unconfirmed)
        );

        let mut replayed = Chat::default();
        replayed.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "第一条".into(),
            None,
        ));
        let mut confirmed_only = Chat::default();
        confirmed_only.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "第一条".into(),
            Some(MessageDetails {
                steer: Some(SteerStatus::Confirmed),
                ..MessageDetails::default()
            }),
        ));
        assert!(same_transcript(&confirmed_only, &replayed));

        preserve_ui_state(&confirmed_only, &mut replayed);
        assert_eq!(
            details_steer(match &replayed.entries[0] {
                Entry::Message(_, _, _, d) => d.as_ref(),
                _ => None,
            }),
            Some(SteerStatus::Confirmed)
        );

        // Steered collaboration notification preserves both steer status and notification ID across replay.
        let notif_id = uuid::Uuid::new_v4();
        let mut live_notif = Chat::default();
        live_notif.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "[yi-code 异步协作结果]\n测试".into(),
            Some(MessageDetails {
                notification: Some(notif_id),
                steer: Some(SteerStatus::Confirmed),
                ..MessageDetails::default()
            }),
        ));
        let mut replayed_notif = Chat::default();
        replayed_notif.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "[yi-code 异步协作结果]\n测试".into(),
            None,
        ));
        preserve_ui_state(&live_notif, &mut replayed_notif);
        let Entry::Message(_, _, _, Some(restored_det)) = &replayed_notif.entries[0] else {
            panic!("缺少恢复后的通知详情");
        };
        assert_eq!(restored_det.steer, Some(SteerStatus::Confirmed));
        assert_eq!(restored_det.notification, Some(notif_id));
    }

    #[test]
    fn save_aligns_mtime_and_reads_offline_messages_with_since() {
        use chrono::TimeZone;

        let dir = tempfile::tempdir().unwrap();
        let saved = acp::SavedSession {
            id: SessionId::new("sess-offline-read"),
            cwd: dir.path().to_path_buf(),
        };
        let old_time = chrono::Local
            .with_ymd_and_hms(2026, 12, 10, 9, 0, 0)
            .single()
            .unwrap();
        let recent_user_time = chrono::Local
            .with_ymd_and_hms(2026, 12, 18, 10, 0, 0)
            .single()
            .unwrap();
        let recent_agent_time = chrono::Local
            .with_ymd_and_hms(2026, 12, 18, 10, 2, 0)
            .single()
            .unwrap();

        let mut chat = Chat {
            last_activity_at: Some(recent_agent_time),
            ..Chat::default()
        };
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "上周问题".into(),
            Some(MessageDetails {
                ended_at: Some(old_time),
                ..MessageDetails::default()
            }),
        ));
        chat.entries.push(Entry::Message(
            RoleInChat::Agent,
            None,
            "上周回答".into(),
            None,
        ));
        chat.entries.push(Entry::Thought {
            id: None,
            text: "内部思考不应出现在消息列表".into(),
            expanded: false,
        });
        chat.entries.push(Entry::Tools {
            ids: vec![ToolCallId::new("tool-offline")],
        });
        chat.entries.push(Entry::Message(
            RoleInChat::Thought,
            None,
            "思考消息".into(),
            None,
        ));
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "本周问题".into(),
            Some(MessageDetails {
                ended_at: Some(recent_user_time),
                ..MessageDetails::default()
            }),
        ));
        chat.entries.push(Entry::Message(
            RoleInChat::Agent,
            None,
            "本周前半段回答".into(),
            None,
        ));
        let last_idx = chat.entries.len();
        chat.entries.push(Entry::Message(
            RoleInChat::Agent,
            None,
            "本周总结回答".into(),
            None,
        ));
        chat.turn_timings.insert(
            last_idx,
            MessageDetails {
                ended_at: Some(recent_agent_time),
                ..MessageDetails::default()
            },
        );

        let snap = CachedSession::from_chat(saved.id.clone(), &chat).unwrap();
        save(dir.path(), "slug-offline", &snap).unwrap();

        let mtime = crate::store::session_cache_modified_at(dir.path(), "slug-offline").unwrap();
        assert!((mtime.timestamp() - recent_agent_time.timestamp()).abs() <= 2);

        let read = |expected: Option<&SessionId>, since| {
            crate::session_messages::read_cached_messages(
                dir.path(),
                "slug-offline",
                expected,
                20,
                since,
                None,
            )
        };
        let all = read(Some(&saved.id), None).unwrap();
        assert_eq!(all.as_array().unwrap().len(), 5);
        assert_eq!(all[0]["role"], "user");
        assert_eq!(all[0]["text"], "上周问题");
        assert_eq!(all[1]["role"], "assistant");
        assert_eq!(all[1]["text"], "上周回答");
        assert_eq!(all[1]["timestamp"], old_time.to_rfc3339());
        assert_eq!(all[3]["text"], "本周前半段回答");
        assert_eq!(all[3]["timestamp"], recent_agent_time.to_rfc3339());

        let cutoff = chrono::Local
            .with_ymd_and_hms(2026, 12, 14, 0, 0, 0)
            .single()
            .unwrap();
        let recent = read(Some(&saved.id), Some(cutoff)).unwrap();
        assert_eq!(recent.as_array().unwrap().len(), 3);
        assert_eq!(recent[0]["text"], "本周问题");
        assert_eq!(recent[1]["text"], "本周前半段回答");
        assert_eq!(recent[2]["text"], "本周总结回答");

        assert!(read(Some(&SessionId::new("other-session")), None).is_none());
        assert_eq!(read(None, None).unwrap(), all);
    }

    #[test]
    fn reconcile_live_turn_timings_and_clock_skew_keep_transcript_and_scroll() {
        use super::super::replay::ReplayBuffer;
        use agent_client_protocol::v1::schema::{
            ContentChunk, SessionUpdate, ToolCall, ToolCallId, ToolCallStatus,
        };

        let saved = acp::SavedSession {
            id: SessionId::new("sess-timing-skew"),
            cwd: PathBuf::from("."),
        };
        let tool_id = ToolCallId::new("tool-1");
        let mut chat = sample_chat();
        // `sample_chat` has `turn_timings[0]` (just like live `finish_turn` inserts without
        // writing `turn:{key}` to disk). Simulate user scrolling up before recovery completes.
        chat.core.phase = Phase::Connecting;
        chat.showing_cache = true;
        chat.cache_session = Some(saved.id.clone());
        chat.sync_transcript_running(false);
        chat.reading = ReadingState::History;
        chat.transcript.scroll_to_row(0);
        assert_eq!(chat.transcript.list.logical_scroll_top().item_ix, 0);

        let mut buffer = ReplayBuffer::default();
        buffer.apply_update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "帮我检查缓存逻辑".into(),
        )));
        buffer.apply_update(SessionUpdate::AgentThoughtChunk(
            ContentChunk::new("先核对数据结构".into()).message_id("thought-1"),
        ));
        buffer.apply_update(SessionUpdate::ToolCall(
            ToolCall::new(tool_id.clone(), "读取文件")
                .kind(ToolKind::Read)
                .status(ToolCallStatus::Completed),
        ));
        buffer.apply_update(SessionUpdate::AgentMessageChunk(
            ContentChunk::new("检查完成，一切正常。".into()).message_id("msg-1"),
        ));
        // Codex server timestamp rounded to whole seconds & slightly different durationMs,
        // and NO `turn_timings` on disk.
        buffer.apply_history_reply(
            "msg-1".into(),
            chrono::DateTime::from_timestamp_secs(1_765_000_000),
            Some(Duration::from_millis(3200)),
        );
        buffer.finalize_ready(
            "slug-skew",
            &saved,
            acp::Restore::Load,
            Agent::CodexChat,
            None,
        );
        assert!(buffer.turn_timings.is_empty());

        let outcome = chat.reconcile_replay_buffer(
            "slug-skew",
            &saved,
            acp::Restore::Load,
            &Library::default(),
            buffer,
        );
        assert!(!outcome.transcript_replaced);
        assert!(!chat.showing_cache);
        assert_eq!(chat.reading, ReadingState::History);
        assert_eq!(chat.transcript.list.logical_scroll_top().item_ix, 0);
        assert!(chat.turn_timings.contains_key(&0));
    }

    #[test]
    fn reconcile_appended_tail_and_mid_divergence_preserve_user_scroll_position() {
        use super::super::replay::ReplayBuffer;
        use agent_client_protocol::v1::schema::{
            ContentChunk, SessionUpdate, ToolCall, ToolCallId, ToolCallStatus,
        };

        let saved = acp::SavedSession {
            id: SessionId::new("sess-scroll-keep"),
            cwd: PathBuf::from("."),
        };
        let tool_id = ToolCallId::new("tool-1");

        // 1) Appended tail while user scrolled up: keeps Transcript, stays at row 0, marks UnreadReply.
        let mut chat = sample_chat();
        chat.core.phase = Phase::Connecting;
        chat.showing_cache = true;
        chat.cache_session = Some(saved.id.clone());
        chat.sync_transcript_running(false);
        chat.reading = ReadingState::History;
        chat.transcript.scroll_to_row(0);

        let mut appended = ReplayBuffer::default();
        appended.apply_update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "帮我检查缓存逻辑".into(),
        )));
        appended.apply_update(SessionUpdate::AgentThoughtChunk(
            ContentChunk::new("先核对数据结构".into()).message_id("thought-1"),
        ));
        appended.apply_update(SessionUpdate::ToolCall(
            ToolCall::new(tool_id.clone(), "读取文件")
                .kind(ToolKind::Read)
                .status(ToolCallStatus::Completed),
        ));
        appended.apply_update(SessionUpdate::AgentMessageChunk(
            ContentChunk::new("检查完成，一切正常。".into()).message_id("msg-1"),
        ));
        appended.apply_update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "后续补充问题".into(),
        )));
        appended.apply_update(SessionUpdate::AgentMessageChunk(
            ContentChunk::new("后续补充回答".into()).message_id("reply-2"),
        ));
        appended.finalize_ready(
            "slug-append",
            &saved,
            acp::Restore::Load,
            Agent::CodexChat,
            None,
        );

        let outcome = chat.reconcile_replay_buffer(
            "slug-append",
            &saved,
            acp::Restore::Load,
            &Library::default(),
            appended,
        );
        chat.sync_transcript_running(false);
        assert!(!outcome.transcript_replaced);
        assert!(outcome.should_save_cache);
        assert_eq!(chat.entries.len(), 6);
        assert_eq!(chat.reading, ReadingState::UnreadReply);
        assert!(!chat.transcript.list.is_following_tail());
        assert_eq!(chat.transcript.list.logical_scroll_top().item_ix, 0);

        // 2) True mid-history divergence while user scrolled to row 1: re-anchors instead of snapping to bottom.
        let mut div_chat = sample_chat();
        div_chat.core.phase = Phase::Connecting;
        div_chat.showing_cache = true;
        div_chat.cache_session = Some(saved.id.clone());
        div_chat.sync_transcript_running(false);
        div_chat.reading = ReadingState::History;
        div_chat.transcript.scroll_to_row(1);
        assert_eq!(div_chat.transcript.list.logical_scroll_top().item_ix, 1);

        let mut divergent = ReplayBuffer::default();
        divergent.apply_update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "新增的最早一条消息".into(),
        )));
        divergent.apply_update(SessionUpdate::AgentMessageChunk(
            ContentChunk::new("新增的最早一条回复".into()).message_id("msg-0"),
        ));
        divergent.apply_update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "帮我检查缓存逻辑".into(),
        )));
        divergent.apply_update(SessionUpdate::AgentThoughtChunk(
            ContentChunk::new("先核对数据结构".into()).message_id("thought-1"),
        ));
        divergent.apply_update(SessionUpdate::ToolCall(
            ToolCall::new(tool_id, "读取文件")
                .kind(ToolKind::Read)
                .status(ToolCallStatus::Completed),
        ));
        divergent.apply_update(SessionUpdate::AgentMessageChunk(
            ContentChunk::new("检查完成，一切正常。".into()).message_id("msg-1"),
        ));
        divergent.finalize_ready(
            "slug-div",
            &saved,
            acp::Restore::Load,
            Agent::CodexChat,
            None,
        );

        let outcome = div_chat.reconcile_replay_buffer(
            "slug-div",
            &saved,
            acp::Restore::Load,
            &Library::default(),
            divergent,
        );
        assert!(outcome.transcript_replaced);
        assert_eq!(div_chat.reading, ReadingState::History);
        assert!(!div_chat.transcript.list.is_following_tail());
        // Row 1 (thought/tools group) shifted to row 3 after prepending 1 user + 1 agent row.
        assert_eq!(div_chat.transcript.list.logical_scroll_top().item_ix, 3);
    }

    #[test]
    fn async_user_image_patch_restores_images_without_resetting_scroll() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("session-cache");
        let timing_dir = dir.path().join("reply-timings");
        let saved = acp::SavedSession {
            id: SessionId::new("sess-async-img"),
            cwd: dir.path().to_path_buf(),
        };
        let slug = "slug-async-img";

        let mut png_bytes = Vec::new();
        let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 128, 255, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let mut timings = ReplyTimings::load(&timing_dir, slug, &saved.id).unwrap();
        let mut occurrences = HashMap::new();
        let key = transcript::user_image_key("带图的提问", &mut occurrences);
        timings
            .record_user_images(key, &[("png", png_bytes)])
            .unwrap();

        let mut source = Chat::default();
        source.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "带图的提问".into(),
            None,
        ));
        source.entries.push(Entry::Message(
            RoleInChat::Agent,
            Some("r1".into()),
            "收到图片。".into(),
            None,
        ));
        let snap = CachedSession::from_chat(saved.id.clone(), &source).unwrap();
        save(&cache_dir, slug, &snap).unwrap();

        // Sync Frame-0 hydrate without images, then user scrolls up.
        let mut restored = Chat::default();
        load_hydrated(&cache_dir, None, slug, &saved.id)
            .unwrap()
            .apply_to(&mut restored);
        restored.reading = ReadingState::History;
        restored.transcript.scroll_to_row(0);

        let requests = extract_user_image_requests(&restored.entries);
        assert_eq!(requests.len(), 1);
        let loaded = load_user_images(&timing_dir, slug, &saved.id, requests);
        let updated = apply_loaded_user_images(&mut restored.entries, loaded);
        assert_eq!(updated, vec![0]);
        assert_eq!(restored.reading, ReadingState::History);
        assert_eq!(restored.transcript.list.logical_scroll_top().item_ix, 0);
        match &restored.entries[0] {
            Entry::Message(RoleInChat::User, _, _, Some(details)) => {
                assert_eq!(details.images.len(), 1);
            }
            _ => panic!("expected patched user image"),
        }
    }
}
