use super::*;
use agent_client_protocol::v1::schema::{ToolCallUpdate, ToolKind};
use gpui::{
    base::motion::Easing,
    component::{
        clipboard::Clipboard,
        menu::ContextMenuExt,
        text::{RangeHighlight, RenderedText, TextView, TextViewState, TextViewStyle},
    },
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};

pub(super) mod search;
pub(super) mod subagents;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RoleInChat {
    User,
    Agent,
    Thought,
}

pub(super) enum Entry {
    Message(RoleInChat, Option<String>, String, Option<MessageDetails>),
    Thought {
        id: Option<String>,
        text: String,
        expanded: bool,
    },
    Tools {
        ids: Vec<ToolCallId>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum MarkdownSlot {
    Message,
    Thought,
    ForkTurn,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MarkdownKey {
    entry_index: usize,
    slot: MarkdownSlot,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkdownFormat {
    Streaming,
    Message,
    Links,
}

impl MarkdownFormat {
    fn prepare(self, text: &SharedString) -> SharedString {
        let formatted = match self {
            // Preserve the exact prefix for TextViewState's incremental parser.
            Self::Streaming => return text.clone(),
            Self::Message => format_chat_markdown(text),
            Self::Links => delimit_bare_urls(text),
        };
        match formatted {
            std::borrow::Cow::Borrowed(_) => text.clone(),
            std::borrow::Cow::Owned(source) => source.into(),
        }
    }
}

struct CachedMarkdown {
    row_index: usize,
    state: Entity<TextViewState>,
    raw: SharedString,
    format: MarkdownFormat,
    expected_source: SharedString,
    last_committed_source: SharedString,
    last_rendered_len: usize,
    applied_search: Option<(AppliedSearchHighlight, Option<u64>)>,
    _subscription: Subscription,
}

#[derive(Default)]
struct MarkdownCache {
    entries: HashMap<MarkdownKey, CachedMarkdown>,
    row_keys: HashMap<usize, Vec<MarkdownKey>>,
}

impl MarkdownCache {
    fn shift_rows_from(&mut self, from_row: usize, delta: isize) {
        if delta == 0 || self.entries.is_empty() {
            return;
        }
        for entry in self.entries.values_mut() {
            if entry.row_index >= from_row {
                entry.row_index = entry.row_index.saturating_add_signed(delta);
            }
        }
        let old_keys = std::mem::take(&mut self.row_keys);
        self.row_keys.reserve(old_keys.len());
        for (row, keys) in old_keys {
            let next_row = if row >= from_row {
                row.saturating_add_signed(delta)
            } else {
                row
            };
            self.row_keys.entry(next_row).or_default().extend(keys);
        }
    }
}

enum TranscriptRow {
    Entries(std::ops::Range<usize>),
    Collaboration { id: Uuid, collapsed: bool },
    Plan,
}

pub(in crate::ui) struct Transcript {
    pub(in crate::ui) list: ListState,
    rows: Vec<TranscriptRow>,
    pending_cards: HashMap<Uuid, usize>,
    codex_outcomes: OnceCell<subagents::CodexOutcomes>,
    plan_row: Option<usize>,
    plan_revision: u64,
    indexed_entries: usize,
    // Number of rows still matching the active search snapshot.
    search_valid_rows: Option<usize>,
    markdown: Rc<RefCell<MarkdownCache>>,
    /// Entries appended during a live turn, keyed by entry index, used to
    /// play a one-off entrance animation for their row.
    fresh: HashMap<usize, std::time::Instant>,
}

impl Default for Transcript {
    fn default() -> Self {
        let markdown = Rc::new(RefCell::new(MarkdownCache::default()));
        // Use uniform height hints + generous overdraw + measurement readiness instead of
        // eager `measure_all()`, so opening a 400+ row session never freezes the UI thread
        // while upward scrolling across >4 KB replies still settles cleanly.
        let list =
            ListState::new(0, ListAlignment::Top, px(640.)).with_uniform_item_height(px(88.));
        list.set_follow_mode(FollowMode::Tail);
        let readiness = Rc::clone(&markdown);
        list.set_item_measurement_readiness(move |row_index, cx| {
            let cache = readiness.borrow();
            let Some(keys) = cache.row_keys.get(&row_index) else {
                return true;
            };
            keys.iter().all(|key| {
                cache.entries.get(key).is_none_or(|entry| {
                    entry.state.read(cx).rendered_text().source() == entry.expected_source.as_ref()
                })
            })
        });
        Self {
            list,
            rows: Vec::new(),
            pending_cards: HashMap::new(),
            codex_outcomes: OnceCell::new(),
            plan_row: None,
            plan_revision: 0,
            indexed_entries: 0,
            search_valid_rows: None,
            markdown,
            fresh: HashMap::new(),
        }
    }
}

const MESSAGE_FOOTER_HEIGHT: Pixels = px(28.);

fn tail_is_agent_message(entries: &[Entry]) -> bool {
    matches!(entries.last(), Some(Entry::Message(RoleInChat::Agent, ..)))
}

impl Chats {
    pub(in crate::ui) fn sync_collaboration_rows(&mut self, slug: &str) {
        let (Some(chat), Ok(queues)) = (self.tasks.get_mut(slug), &self.queues) else {
            return;
        };
        if chat.core.phase.is_opening() {
            return;
        }
        let active = queues
            .batches()
            .iter()
            .filter(|b| b.source == slug)
            .map(|b| b.id);
        let queued = queues
            .get(slug)
            .into_iter()
            .flatten()
            .filter(|m| m.notification)
            .map(|m| m.id);
        chat.transcript.sync_cards(active.chain(queued));
    }
}

impl Transcript {
    fn sync_cards(&mut self, ids: impl Iterator<Item = Uuid>) {
        let ids: Vec<_> = ids.collect();
        if self.pending_cards.keys().any(|id| !ids.contains(id)) {
            self.invalidate_search(0);
            let mut index = 0;
            self.rows.retain(|row| {
                if let TranscriptRow::Collaboration { id, .. } = row {
                    if !ids.contains(id) {
                        self.pending_cards.remove(id);
                        self.list.splice(index..index + 1, 0);
                        return false;
                    }
                    self.pending_cards.insert(*id, index);
                } else if matches!(row, TranscriptRow::Plan) {
                    self.plan_row = Some(index);
                }
                index += 1;
                true
            });
            *self.markdown.borrow_mut() = MarkdownCache::default();
            self.list.remeasure_items(0..self.rows.len());
        }
        let first = self.rows.len();
        for id in ids {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.pending_cards.entry(id) {
                slot.insert(self.rows.len());
                self.rows.push(TranscriptRow::Collaboration {
                    id,
                    collapsed: false,
                });
            }
        }
        if first < self.rows.len() {
            self.list.splice(first..first, self.rows.len() - first);
            self.list.remeasure_items(first..self.rows.len());
        }
    }

    pub(super) fn indexed_entries(&self) -> usize {
        self.indexed_entries
    }

    pub(super) fn invalidate_codex_outcomes(&mut self) {
        self.codex_outcomes.take();
    }

    /// Records `range` as appended just now so their rows can animate in.
    pub(super) fn mark_fresh(&mut self, range: std::ops::Range<usize>) {
        let now = std::time::Instant::now();
        self.fresh
            .retain(|_, at| now.saturating_duration_since(*at) < effects::FRESH_TTL);
        for index in range {
            self.fresh.entry(index).or_insert(now);
        }
    }

    fn fresh_at(&self, entry: usize) -> Option<std::time::Instant> {
        self.fresh.get(&entry).copied()
    }

    pub(super) fn toggle_card(&mut self, id: Uuid) {
        if let Some(&row) = self.pending_cards.get(&id)
            && let TranscriptRow::Collaboration { collapsed, .. } = &mut self.rows[row]
        {
            *collapsed = !*collapsed;
            self.list.remeasure_items(row..row + 1);
        }
    }

    pub(super) fn revert_notification_entry(&mut self, entry_index: usize, id: Uuid) {
        if let Some(row) = self.rows.iter().position(|row| {
            matches!(row, TranscriptRow::Entries(range) if *range == (entry_index..entry_index + 1))
        }) {
            self.rows[row] = TranscriptRow::Collaboration {
                id,
                collapsed: false,
            };
            self.pending_cards.insert(id, row);
            self.invalidate_search(row);
            self.list.remeasure_items(row..row + 1);
        }
    }

    #[cfg(test)]
    pub(super) fn sync(&mut self, entries: &[Entry], running: bool) {
        self.sync_with_plan(entries, running, false, None, 0);
    }

    #[cfg(test)]
    pub(super) fn plan_row_index(&self) -> Option<usize> {
        self.plan_row
    }

    pub(super) fn sync_with_plan(
        &mut self,
        entries: &[Entry],
        running: bool,
        plan_visible: bool,
        plan_anchor: Option<usize>,
        plan_revision: u64,
    ) {
        let old_rows = self.rows.len();
        let mut remeasure_rows: Vec<usize> = Vec::new();
        for index in self.indexed_entries..entries.len() {
            if matches!(
                &entries[index],
                Entry::Message(_, _, _, Some(details)) if details.suppressed
            ) {
                continue;
            }
            if let Entry::Message(RoleInChat::User, _, _, Some(details)) = &entries[index]
                && let Some(id) = details.notification
                && let Some(row) = self.pending_cards.remove(&id)
            {
                self.rows[row] = TranscriptRow::Entries(index..index + 1);
                remeasure_rows.push(row);
            } else if !matches!(entries[index], Entry::Message(..)) {
                let merge_idx = match self.rows.last() {
                    Some(TranscriptRow::Entries(range))
                        if range.end == index
                            && !matches!(entries[range.start], Entry::Message(..)) =>
                    {
                        Some(self.rows.len() - 1)
                    }
                    Some(TranscriptRow::Plan) if self.rows.len() >= 2 => {
                        match &self.rows[self.rows.len() - 2] {
                            TranscriptRow::Entries(range)
                                if range.end == index
                                    && !matches!(entries[range.start], Entry::Message(..)) =>
                            {
                                Some(self.rows.len() - 2)
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(idx) = merge_idx {
                    if let TranscriptRow::Entries(range) = &mut self.rows[idx] {
                        range.end += 1;
                    }
                    remeasure_rows.push(idx);
                } else {
                    self.rows.push(TranscriptRow::Entries(index..index + 1));
                }
            } else {
                self.rows.push(TranscriptRow::Entries(index..index + 1));
            }
        }
        self.indexed_entries = entries.len();
        if self.rows.len() > old_rows {
            self.invalidate_search(old_rows);
            self.list
                .splice(old_rows..old_rows, self.rows.len() - old_rows);
            self.list
                .remeasure_items(old_rows.saturating_sub(1)..self.rows.len());
        }
        for row in remeasure_rows {
            self.invalidate_search(row);
            if row < self.rows.len() {
                self.list.remeasure_items(row..row + 1);
            }
        }

        if !plan_visible {
            if let Some(old_idx) = self.plan_row.take() {
                self.remove_plan_row(old_idx);
            }
            self.plan_revision = plan_revision;
        } else {
            let desired_pos = self.desired_plan_row(plan_anchor);
            match self.plan_row {
                None => {
                    self.insert_plan_row(desired_pos);
                    self.plan_row = Some(desired_pos);
                    self.plan_revision = plan_revision;
                }
                Some(old_idx) if old_idx != desired_pos => {
                    self.remove_plan_row(old_idx);
                    let insert_at = self.desired_plan_row(plan_anchor);
                    self.insert_plan_row(insert_at);
                    self.plan_row = Some(insert_at);
                    self.plan_revision = plan_revision;
                }
                Some(idx) => {
                    if self.plan_revision != plan_revision {
                        self.plan_revision = plan_revision;
                        self.list.remeasure_items(idx..idx + 1);
                    }
                }
            }
        }

        // When the trailing entry is already an Agent message, the live thinking/replying
        // indicator renders inline inside that message's fixed-height footer slot so finishing
        // a turn causes zero row-count or vertical-height shift.
        let trailing_thinking = running && !tail_is_agent_message(entries);
        let target_count = self.rows.len() + usize::from(trailing_thinking);
        let current_count = self.list.item_count();
        if target_count > current_count {
            self.list
                .splice(current_count..current_count, target_count - current_count);
            self.list
                .remeasure_items(current_count.saturating_sub(1)..target_count);
        } else if target_count < current_count {
            self.list.splice(target_count..current_count, 0);
            if target_count > 0 {
                self.list.remeasure_items((target_count - 1)..target_count);
            }
        }
    }

    fn desired_plan_row(&self, anchor: Option<usize>) -> usize {
        let Some(anchor) = anchor else {
            return self
                .rows
                .iter()
                .filter(|r| !matches!(r, TranscriptRow::Plan))
                .count();
        };
        let mut pos = 0usize;
        for row in &self.rows {
            if matches!(row, TranscriptRow::Plan) {
                continue;
            }
            if let TranscriptRow::Entries(range) = row
                && range.start >= anchor
            {
                return pos;
            }
            pos += 1;
        }
        pos
    }

    fn remove_plan_row(&mut self, index: usize) {
        self.invalidate_search(index);
        self.rows.remove(index);
        for row_idx in self.pending_cards.values_mut() {
            if *row_idx > index {
                *row_idx -= 1;
            }
        }
        self.list.splice(index..index + 1, 0);
        if index < self.rows.len() {
            self.markdown.borrow_mut().shift_rows_from(index + 1, -1);
        }
    }

    fn insert_plan_row(&mut self, index: usize) {
        self.invalidate_search(index);
        self.rows.insert(index, TranscriptRow::Plan);
        for row_idx in self.pending_cards.values_mut() {
            if *row_idx >= index {
                *row_idx += 1;
            }
        }
        self.list.splice(index..index, 1);
        if index + 1 < self.rows.len() {
            self.markdown.borrow_mut().shift_rows_from(index, 1);
        }
        self.list.remeasure_items(index..index + 1);
    }

    pub(super) fn row_for_entry(&self, entry_index: usize) -> Option<usize> {
        self.rows.iter().rposition(|row| match row {
            TranscriptRow::Entries(range) => range.contains(&entry_index),
            _ => false,
        })
    }

    pub(super) fn entry_index_for_row(&self, row_index: usize) -> Option<usize> {
        match self.rows.get(row_index) {
            Some(TranscriptRow::Entries(range)) => Some(range.start),
            _ => self
                .rows
                .get(row_index..)
                .and_then(|tail| {
                    tail.iter().find_map(|row| match row {
                        TranscriptRow::Entries(range) => Some(range.start),
                        _ => None,
                    })
                })
                .or_else(|| {
                    self.rows.get(..row_index).and_then(|head| {
                        head.iter().rev().find_map(|row| match row {
                            TranscriptRow::Entries(range) => Some(range.start),
                            _ => None,
                        })
                    })
                }),
        }
    }

    pub(super) fn remeasure_rows(&self, rows: impl IntoIterator<Item = usize>) {
        let count = self.list.item_count();
        for row in rows {
            if row < count {
                self.list.remeasure_items(row..row + 1);
            }
        }
    }

    pub(super) fn restore_scroll_anchor(&self, row_index: usize, offset_in_item: Pixels) {
        let count = self.list.item_count();
        if count == 0 {
            return;
        }
        let clamped = row_index.min(count.saturating_sub(1));
        self.list.pause_following_tail();
        self.list.scroll_to(ListOffset {
            item_ix: clamped,
            offset_in_item,
        });
    }

    pub(super) fn scroll_to_row(&self, row_index: usize) {
        self.list.pause_following_tail();
        self.list.scroll_to(ListOffset {
            item_ix: row_index,
            offset_in_item: px(0.),
        });
    }

    pub(super) fn remeasure_diagram_rows(&mut self, entries: &[Entry]) {
        for (row_index, row) in self.rows.iter().enumerate() {
            let TranscriptRow::Entries(range) = row else {
                continue;
            };
            let has_diagram = entries.get(range.clone()).is_some_and(|slice| {
                slice.iter().any(|entry| match entry {
                    Entry::Message(_, _, text, _) => {
                        crate::ui::diagram::contains_diagram_fence(text)
                    }
                    _ => false,
                })
            });
            if has_diagram && row_index < self.list.item_count() {
                self.list.remeasure_items(row_index..row_index + 1);
            }
        }
    }

    pub(super) fn remeasure_markdown_image_rows(&mut self, entries: &[Entry]) {
        for (row_index, row) in self.rows.iter().enumerate() {
            let TranscriptRow::Entries(range) = row else {
                continue;
            };
            let has_image = entries.get(range.clone()).is_some_and(|slice| {
                slice.iter().any(|entry| match entry {
                    Entry::Message(_, _, text, _) | Entry::Thought { text, .. } => {
                        crate::ui::markdown_image::contains_markdown_image(text)
                    }
                    _ => false,
                })
            });
            if has_image && row_index < self.list.item_count() {
                self.list.remeasure_items(row_index..row_index + 1);
            }
        }
    }

    pub(super) fn rows_containing_tools(
        &self,
        entries: &[Entry],
        tool_ids: &HashSet<ToolCallId>,
    ) -> Vec<usize> {
        if tool_ids.is_empty() {
            return Vec::new();
        }
        let mut rows = Vec::new();
        for (row_index, row) in self.rows.iter().enumerate() {
            let TranscriptRow::Entries(range) = row else {
                continue;
            };
            let hit = entries[range.clone()].iter().any(|entry| match entry {
                Entry::Tools { ids } => ids.iter().any(|id| tool_ids.contains(id)),
                _ => false,
            });
            if hit {
                rows.push(row_index);
            }
        }
        rows
    }
}

#[derive(Default)]
pub(super) struct MessageDetails {
    pub(super) notification: Option<Uuid>,
    pub(super) ended_at: Option<chrono::DateTime<chrono::Local>>,
    pub(super) elapsed: Option<Duration>,
    pub(super) avg_tokens_per_sec: Option<f32>,
    pub(super) steer: Option<SteerStatus>,
    pub(super) suppressed: bool,
    pub(super) images: Vec<Arc<RenderImage>>,
    pub(super) image_attachments: Vec<ImageAttachment>,
}

impl From<ReplyTiming> for MessageDetails {
    fn from(timing: ReplyTiming) -> Self {
        Self {
            ended_at: chrono::DateTime::from_timestamp_millis(timing.completed_at_ms)
                .map(|time| time.with_timezone(&chrono::Local)),
            elapsed: Some(timing.elapsed),
            avg_tokens_per_sec: timing.avg_tokens_per_sec,
            steer: None,
            ..Self::default()
        }
    }
}

#[derive(Default)]
pub(super) enum ReplyKeys {
    #[default]
    MessageId,
    Content {
        prompt: Option<[u8; 32]>,
        occurrences: HashMap<[u8; 32], usize>,
    },
}

impl ReplyKeys {
    pub(super) fn antigravity() -> Self {
        Self::Content {
            prompt: None,
            occurrences: HashMap::new(),
        }
    }

    pub(super) fn key(&mut self, entry: &Entry) -> Option<String> {
        match (self, entry) {
            (Self::MessageId, Entry::Message(RoleInChat::Agent, id, _, _)) => id.clone(),
            (Self::Content { prompt, .. }, Entry::Message(RoleInChat::User, _, text, details))
                if details
                    .as_ref()
                    .is_none_or(|details| details.steer.is_none()) =>
            {
                *prompt = Some(Sha256::digest(text.trim().as_bytes()).into());
                None
            }
            (
                Self::Content {
                    prompt: Some(prompt),
                    occurrences,
                },
                Entry::Message(RoleInChat::Agent, _, text, _),
            ) if !text.trim().is_empty() => {
                // ACP can replay messages without IDs. Distinguish repeated prompt/reply pairs by occurrence.
                let mut hash = Sha256::new();
                hash.update(prompt);
                hash.update(text.trim().as_bytes());
                let digest = hash.finalize();
                let occurrence = occurrences.entry(digest.into()).or_default();
                *occurrence += 1;
                Some(format!("{digest:x}:{occurrence}"))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SteerStatus {
    Pending,
    Confirmed,
    Unconfirmed,
}

impl SteerStatus {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Pending => t("Steer pending", "插话待确认"),
            Self::Confirmed => t("Injected into turn", "已插入当前轮"),
            Self::Unconfirmed => t("Steer unconfirmed", "插话未确认"),
        }
    }

    pub(super) fn tooltip(self) -> &'static str {
        match self {
            Self::Pending => t(
                "Steer message sent, awaiting agent confirmation",
                "已发送插话，等待智能体确认",
            ),
            Self::Confirmed => t(
                "Agent received this steer message and injected it into the current turn",
                "智能体已接收此条插话并插入当前轮",
            ),
            Self::Unconfirmed => t(
                "Agent did not confirm this steer message",
                "智能体未确认此条插话",
            ),
        }
    }
}

#[derive(Default)]
pub(super) struct Tool {
    pub title: String,
    pub kind: ToolKind,
    pub(super) name: Option<String>,
    pub status: ToolCallStatus,
    pub interrupted: Option<&'static str>,
    pub expanded: bool,
    pub input: Option<Value>,
    pub(super) locations: Vec<String>,
    pub(super) content: Vec<ToolResult>,
    pub(super) output: Option<Value>,
    pub edit_stats: Option<(usize, usize)>,
}

impl Tool {
    fn subagent_action(&self) -> Option<&str> {
        match self.canonical_tool_name()? {
            "codex/subagent" => Some(&self.title),
            "spawn_agent" | "run_subagent" | "subagent" | "delegate_to_agent" => Some(
                self.input
                    .as_ref()
                    .and_then(|args| args["description"].as_str())
                    .unwrap_or_else(|| t("Run task", "执行任务")),
            ),
            "invoke_subagent" => Some(
                self.input
                    .as_ref()
                    .and_then(|args| {
                        args.get("Role")
                            .or_else(|| args.get("role"))
                            .or_else(|| args.get("TypeName"))
                            .or_else(|| args.get("type_name"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| t("Launch subagent", "启动子代理")),
            ),
            "define_subagent" => Some(
                self.input
                    .as_ref()
                    .and_then(|args| {
                        args.get("Name")
                            .or_else(|| args.get("name"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| t("Define subagent", "定义子代理")),
            ),
            "manage_subagents" => Some(
                match self.input.as_ref().and_then(|args| {
                    args.get("Action")
                        .or_else(|| args.get("action"))
                        .and_then(Value::as_str)
                }) {
                    Some("kill" | "kill_all") => t("Close subagent", "关闭子代理"),
                    Some("list") => t("List subagents", "查看子代理"),
                    _ => t("Manage subagents", "管理子代理"),
                },
            ),
            "send_message" => Some(t("Message subagent", "向子代理发消息")),
            "wait_agent" | "wait_for_agents" => Some(t("Wait for result", "等待结果")),
            "resume_agent" => Some(t("Resume", "恢复")),
            "close_agent" => Some(t("Close", "关闭")),
            _ => None,
        }
    }

    fn plan_tool_kind(&self) -> Option<PlanToolKind> {
        plan_tool_kind(self.name.as_deref().unwrap_or(&self.title))
    }

    fn is_code_mode_execute(&self) -> bool {
        let label = self.name.as_deref().unwrap_or(&self.title).trim();
        label.eq_ignore_ascii_case("execute") || label.eq_ignore_ascii_case("run execute")
    }

    fn embedded_todos_plan(&self) -> Option<agent_client_protocol::v1::schema::Plan> {
        if !self.is_code_mode_execute() {
            return None;
        }
        self.output.as_ref().and_then(plan::embedded_todos_plan)
    }

    pub(super) fn updates_steps(&self) -> bool {
        self.plan_tool_kind().is_some() || self.embedded_todos_plan().is_some()
    }

    fn plan_tool_title(&self) -> Option<String> {
        match self.plan_tool_kind()? {
            PlanToolKind::ReplaceSteps => Some(t("Update task plan", "更新任务计划").to_owned()),
            PlanToolKind::TaskCreate => {
                let subject = self.input.as_ref().and_then(|input| {
                    let text = input
                        .get("subject")
                        .or_else(|| input.get("content"))
                        .or_else(|| input.get("title"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    text.map(str::to_owned)
                });
                Some(match subject {
                    Some(subject) => tf!("Create task · {subject}", "创建任务 · {subject}"),
                    None => t("Create task plan", "创建任务计划").to_owned(),
                })
            }
            PlanToolKind::TaskUpdate => Some(t("Update task plan", "更新任务计划").to_owned()),
        }
    }

    fn yi_tool_name(&self) -> Option<&str> {
        let name = self
            .name
            .as_deref()
            .or_else(|| (self.kind == ToolKind::Other).then_some(self.title.as_str()))?;
        Some(
            name.strip_prefix("mcp__yi-code__")
                .or_else(|| name.strip_prefix("yi-code_"))
                .or_else(|| name.strip_prefix("yi-code / "))
                .unwrap_or(name),
        )
    }

    fn yi_action(&self) -> Option<&'static str> {
        yi_tool_action(self.yi_tool_name()?)
    }

    fn helper_receipt(&self, source: &str) -> Option<(&str, Option<Uuid>)> {
        if self.status != ToolCallStatus::Completed
            || !matches!(self.yi_tool_name()?, "yi_session_create" | "yi_bot_run")
        {
            return None;
        }
        let output = self.output.as_ref()?;
        let receipt = output.get("structuredContent").unwrap_or(output);
        if receipt["helper_for"] != source || receipt["notify_registered"] != false {
            return None;
        }
        let id = receipt["session_id"].as_str()?.trim();
        let message = receipt["message_id"].as_str().and_then(|s| s.parse().ok());
        (!id.is_empty()).then_some((id, message))
    }

    pub(super) fn paths(&self) -> Vec<String> {
        let mut paths = self.locations.clone();
        for result in &self.content {
            if let ToolResult::Diff(path, ..) = result
                && !paths.contains(path)
            {
                paths.push(path.clone());
            }
        }
        paths
    }
    fn has_details(&self) -> bool {
        self.input.is_some()
            || self.output.is_some()
            || !self.locations.is_empty()
            || !self.content.is_empty()
    }
    fn recompute_edit_stats(&mut self) {
        self.edit_stats = compute_tool_edit_stats(self);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlanToolKind {
    ReplaceSteps,
    TaskCreate,
    TaskUpdate,
}

impl PlanToolKind {
    fn canonical_name(self) -> &'static str {
        match self {
            Self::ReplaceSteps => "update_steps",
            Self::TaskCreate => "TaskCreate",
            Self::TaskUpdate => "TaskUpdate",
        }
    }
}

fn is_todos_title(label: &str) -> bool {
    let Some((count, unit)) = label.split_once(' ') else {
        return false;
    };
    !count.is_empty()
        && count.bytes().all(|b| b.is_ascii_digit())
        && matches!(unit.trim(), "todo" | "todos")
}

fn plan_tool_kind(label: &str) -> Option<PlanToolKind> {
    let label = label.trim();
    if label.eq_ignore_ascii_case("update_steps")
        || label.eq_ignore_ascii_case("run update_steps")
        || label.eq_ignore_ascii_case("todowrite")
        || label.eq_ignore_ascii_case("todo_write")
        || label.eq_ignore_ascii_case("run todowrite")
        || is_todos_title(label)
    {
        Some(PlanToolKind::ReplaceSteps)
    } else if label.eq_ignore_ascii_case("taskcreate")
        || label.eq_ignore_ascii_case("task_create")
        || label.eq_ignore_ascii_case("run taskcreate")
    {
        Some(PlanToolKind::TaskCreate)
    } else if label.eq_ignore_ascii_case("taskupdate")
        || label.eq_ignore_ascii_case("task_update")
        || label.eq_ignore_ascii_case("run taskupdate")
    {
        Some(PlanToolKind::TaskUpdate)
    } else {
        None
    }
}

fn yi_tool_action(name: &str) -> Option<&'static str> {
    Some(match name {
        "yi_catalog" => t("Browse workbench catalog", "查看工作台目录"),
        "yi_status" => t("Check workbench status", "查看工作台状态"),
        "yi_session_list" => t("List sessions", "列出会话"),
        "yi_session_create" => t("Create collaboration session", "创建协作会话"),
        "yi_session_send" => t("Send session message", "发送会话消息"),
        "yi_session_batch_close" => t("Close batch dispatch", "结束批次派发"),
        "yi_session_read" => t("Read session messages", "读取会话消息"),
        "yi_session_wait" => t("Wait for session reply", "等待会话回复"),
        "yi_bot_list" => t("List Bots", "列出 Bot"),
        "yi_bot_run" => t("Run Bot", "运行 Bot"),
        "yi_group_list" => t("List groups", "列出群聊"),
        "yi_group_create" => t("Create group", "创建群聊"),
        "yi_group_add" => t("Add group member", "添加群成员"),
        "yi_group_show" => t("View group members", "查看群成员"),
        "yi_group_read" => t("Read group messages", "读取群聊消息"),
        "yi_group_send" => t("Send group message", "发送群聊消息"),
        "yi_memory_search" => t("Search memory", "搜索记忆"),
        "yi_memory_write" => t("Write memory", "写入记忆"),
        "yi_provider_models" => t("View available models", "查看可用模型"),
        "yi_skill_list" => t("List workbench skills", "列出工作台技能"),
        "yi_skill_read" => t("Read workbench skill", "读取工作台技能"),
        _ => return None,
    })
}

pub(super) fn restore_user_images_into(entries: &mut [Entry], timings: &ReplyTimings) {
    let mut user_occurrences: HashMap<[u8; 32], usize> = HashMap::new();
    for entry in entries {
        if let Entry::Message(RoleInChat::User, _, text, details) = entry {
            let key = user_image_key(text, &mut user_occurrences);
            if details.as_ref().is_none_or(|d| d.images.is_empty()) {
                let (image_attachments, images): (Vec<_>, Vec<_>) = timings
                    .user_image_paths(&key)
                    .iter()
                    .filter_map(|path| attachments::load_message_image(path))
                    .unzip();
                if !images.is_empty() {
                    let details = details.get_or_insert_with(MessageDetails::default);
                    details.images = images;
                    details.image_attachments = image_attachments;
                }
            }
        }
    }
}

pub(super) fn apply_timings_into(
    entries: &mut [Entry],
    turn_timings: &mut HashMap<usize, MessageDetails>,
    reply_keys: &mut ReplyKeys,
    last_activity_at: &mut Option<chrono::DateTime<chrono::Local>>,
    timings: &ReplyTimings,
) {
    let mut latest = *last_activity_at;
    let mut user_occurrences: HashMap<[u8; 32], usize> = HashMap::new();
    for (index, entry) in entries.iter_mut().enumerate() {
        if let Entry::Message(RoleInChat::User, _, text, details) = entry {
            let key = user_image_key(text, &mut user_occurrences);
            if details.as_ref().is_none_or(|d| d.images.is_empty()) {
                let (image_attachments, images): (Vec<_>, Vec<_>) = timings
                    .user_image_paths(&key)
                    .iter()
                    .filter_map(|path| attachments::load_message_image(path))
                    .unzip();
                if !images.is_empty() {
                    let details = details.get_or_insert_with(MessageDetails::default);
                    details.images = images;
                    details.image_attachments = image_attachments;
                }
            }
            if let Some(timing) = timings.get(&format!("turn:{key}")) {
                let converted = MessageDetails::from(timing);
                if let Some(ended) = converted.ended_at
                    && latest.is_none_or(|prev| ended > prev)
                {
                    latest = Some(ended);
                }
                turn_timings.insert(index, converted);
            }
        }
        if let Some(key) = reply_keys.key(entry)
            && let Entry::Message(RoleInChat::Agent, _, _, details) = entry
            && let Some(timing) = timings.get(&key)
        {
            let converted = MessageDetails::from(timing);
            if let Some(ended) = converted.ended_at
                && latest.is_none_or(|prev| ended > prev)
            {
                latest = Some(ended);
            }
            *details = Some(converted);
        }
    }
    *last_activity_at = latest;
}

pub(super) fn apply_user_image(
    entries: &mut Vec<Entry>,
    id: Option<String>,
    attachment: ImageAttachment,
    image: Arc<RenderImage>,
) {
    apply_message_image(entries, RoleInChat::User, id, attachment, image);
}

pub(super) fn apply_message_image(
    entries: &mut Vec<Entry>,
    role: RoleInChat,
    id: Option<String>,
    attachment: ImageAttachment,
    image: Arc<RenderImage>,
) {
    if let Some(Entry::Message(existing_role, key, body, details)) = entries.last_mut()
        && *existing_role == role
        && *key == id
        && (role != RoleInChat::User
            || id.is_some()
            || acp::parse_slash_command_name(body).is_none())
    {
        let details = details.get_or_insert_with(MessageDetails::default);
        details.images.push(image);
        details.image_attachments.push(attachment);
        return;
    }
    entries.push(Entry::Message(
        role,
        id,
        String::new(),
        Some(MessageDetails {
            images: vec![image],
            image_attachments: vec![attachment],
            ..MessageDetails::default()
        }),
    ));
}

/// Returns `true` when the latest non-steer user turn in `entries` is `/compact`.
pub(super) fn last_turn_is_compact(entries: &[Entry]) -> bool {
    entries.iter().rev().find_map(|entry| match entry {
        Entry::Message(RoleInChat::User, _, text, details)
            if details.as_ref().is_none_or(|d| d.steer.is_none()) =>
        {
            Some(acp::is_compact_command(text))
        }
        _ => None,
    }) == Some(true)
}

/// Inserts a completion status message for replayed `/compact` turns that completed
/// silently on the backend (e.g. Antigravity's internal `CHECKPOINT` step) without
/// emitting an assistant text reply.
pub(super) fn insert_silent_compact_completions(entries: &mut Vec<Entry>) {
    let mut insertions = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let is_compact = matches!(
            &entries[i],
            Entry::Message(RoleInChat::User, _, text, details)
                if details.as_ref().is_none_or(|d| d.steer.is_none())
                    && acp::is_compact_command(text)
        );
        if !is_compact {
            i += 1;
            continue;
        }
        let mut next = i + 1;
        let mut has_agent_reply = false;
        while next < entries.len() && !is_turn_start_user(&entries[next]) {
            if matches!(
                &entries[next],
                Entry::Message(RoleInChat::Agent, _, text, _) if !text.trim().is_empty()
            ) {
                has_agent_reply = true;
            }
            next += 1;
        }
        if !has_agent_reply {
            insertions.push(next);
        }
        i = next;
    }
    for pos in insertions.into_iter().rev() {
        entries.insert(
            pos,
            Entry::Message(
                RoleInChat::Agent,
                None,
                acp::COMPACT_COMPLETED_MESSAGE.to_owned(),
                None,
            ),
        );
    }
}

pub(super) fn mark_history_replies(entries: &mut [Entry]) {
    let mut last_in_turn = true;
    for entry in entries.iter_mut().rev() {
        match entry {
            Entry::Message(RoleInChat::User, ..) => last_in_turn = true,
            Entry::Message(RoleInChat::Agent, _, text, details)
                if last_in_turn && !text.trim().is_empty() =>
            {
                *details = Some(MessageDetails::default());
                last_in_turn = false;
            }
            _ => {}
        }
    }
}

fn is_turn_start_user(entry: &Entry) -> bool {
    matches!(
        entry,
        Entry::Message(RoleInChat::User, _, _, details)
            if details.as_ref().is_none_or(|d| d.steer.is_none())
    )
}

pub(super) fn apply_message(
    entries: &mut Vec<Entry>,
    opening: bool,
    role: RoleInChat,
    id: Option<String>,
    text: String,
) -> Option<usize> {
    if text.is_empty() {
        if role == RoleInChat::User
            && opening
            && !matches!(entries.last(), Some(Entry::Message(RoleInChat::User, key, ..)) if *key == id)
        {
            entries.push(Entry::Message(role, id, text, None));
        }
        return None;
    }
    if role == RoleInChat::Thought {
        let previous = if id.is_some() {
            entries
                .iter_mut()
                .enumerate()
                .rev()
                .take_while(|(_, e)| !is_turn_start_user(e))
                .find(|(_, e)| matches!(e, Entry::Thought { id: key, .. } if *key == id))
        } else {
            let last_index = entries.len().saturating_sub(1);
            entries.last_mut().map(|entry| (last_index, entry))
        };
        if let Some((
            index,
            Entry::Thought {
                id: key,
                text: body,
                ..
            },
        )) = previous
            && id == *key
        {
            body.push_str(&text);
            return Some(index);
        } else {
            entries.push(Entry::Thought {
                id,
                text,
                expanded: false,
            });
            return None;
        }
    }
    // Explicit message IDs can span intervening tool notifications and mid-turn
    // steered user bubbles within one turn, so an in-flight reply finishes intact
    // above the steer bubble instead of being split mid-sentence.
    //
    // For `UserMessageChunk` without a `message_id`, split-chunk replays of a single
    // turn (e.g. image + text, or mid-sentence text streaming) must still merge,
    // while a standalone slash command (such as a silent `/compact` turn) followed
    // by the next user turn's text must start a new user bubble instead of fusing
    // into `/compact<next message>`.
    let starts_new_user = role == RoleInChat::User
        && id.is_none()
        && matches!(entries.last(),
            Some(Entry::Message(RoleInChat::User, None, body, details))
            if !(body.is_empty() && details.as_ref().is_some_and(|d| !d.images.is_empty()))
                && crate::session_messages::starts_user_message(body, &text));
    let previous = if starts_new_user {
        None
    } else if id.is_some() && role != RoleInChat::User {
        entries
            .iter_mut()
            .enumerate()
            .rev()
            .take_while(|(_, e)| !is_turn_start_user(e))
            .find(|(_, e)| matches!(e, Entry::Message(r, key, ..) if role == *r && *key == id))
    } else {
        let last_index = entries.len().saturating_sub(1);
        entries.last_mut().map(|entry| (last_index, entry))
    };
    if let Some((index, Entry::Message(r, key, body, _))) = previous
        && role == *r
        && id == *key
    {
        body.push_str(&text);
        if role == RoleInChat::User {
            format_replayed_user_prompt(body);
        }
        Some(index)
    } else {
        let mut text = text;
        if role == RoleInChat::User {
            format_replayed_user_prompt(&mut text);
        }
        entries.push(Entry::Message(role, id, text, None));
        None
    }
}

pub(super) fn apply_tool_update(
    entries: &mut Vec<Entry>,
    tools: &mut HashMap<ToolCallId, Tool>,
    plan: &mut plan::PlanState,
    update: ToolCallUpdate,
) {
    let tool = tools.entry(update.tool_call_id.clone()).or_insert_with(|| {
        if let Some(Entry::Tools { ids, .. }) = entries.last_mut() {
            ids.push(update.tool_call_id);
        } else {
            entries.push(Entry::Tools {
                ids: vec![update.tool_call_id],
            });
        }
        Tool::default()
    });
    let f = update.fields;
    let was_completed_plan = tool.status == ToolCallStatus::Completed && tool.updates_steps();
    if let Some(title) = f.title {
        tool.title = title;
    }
    if let Some(name) = f.name {
        tool.name = Some(name);
    } else if tool.name.is_none()
        && let Some(kind) = tool.plan_tool_kind()
    {
        tool.name = Some(kind.canonical_name().into());
    }
    if let Some(status) = f.status {
        tool.status = status;
        tool.interrupted = None;
    }
    if let Some(kind) = f.kind {
        tool.kind = kind;
    }
    if let Some(locations) = f.locations {
        tool.locations = file_locations(&locations);
    }
    if let Some(content) = f.content {
        tool.content = content
            .into_iter()
            .filter_map(ToolResult::from_content)
            .collect();
    }
    let plan_kind = tool.plan_tool_kind();
    let steps_ready = tool.status == ToolCallStatus::Completed
        && plan_kind.is_some()
        && (!was_completed_plan || (f.raw_input.is_some() && f.raw_input != tool.input));
    let embedded_output_changed =
        plan_kind.is_none() && f.raw_output.is_some() && f.raw_output != tool.output;
    if f.raw_input.is_some() {
        tool.input = f.raw_input;
    }
    if f.raw_output.is_some() {
        tool.output = f.raw_output;
    }
    tool.recompute_edit_stats();
    if steps_ready && let Some(input) = tool.input.as_ref() {
        let anchor = Some(entries.len());
        match plan_kind {
            Some(PlanToolKind::ReplaceSteps) => {
                if let Some(p) = plan::steps_plan(input) {
                    plan.apply_plan_at(p, anchor);
                }
            }
            Some(PlanToolKind::TaskCreate) => {
                if let Some(task) =
                    plan::parse_task_create(input, tool.output.as_ref(), &tool.content)
                {
                    plan.apply_task_create(task, anchor);
                }
            }
            Some(PlanToolKind::TaskUpdate) => {
                if let Some(action) = plan::parse_task_update(input) {
                    plan.apply_task_update(action, anchor);
                }
            }
            None => {}
        }
    } else if embedded_output_changed && let Some(p) = tool.embedded_todos_plan() {
        plan.apply_plan_at(p, Some(entries.len()));
    }
}

impl Chat {
    pub(super) fn restore_reply_timings(&mut self, timings: ReplyTimings) {
        self.turn_timings.clear();
        self.apply_reply_timings(timings);
    }

    pub(super) fn attach_reply_timings_preserving(&mut self, timings: ReplyTimings) {
        self.apply_reply_timings(timings);
    }

    fn apply_reply_timings(&mut self, timings: ReplyTimings) {
        apply_timings_into(
            &mut self.entries,
            &mut self.turn_timings,
            &mut self.reply_keys,
            &mut self.last_activity_at,
            &timings,
        );
        self.reply_timings = Some(timings);
    }

    pub(super) fn record_user_images(&mut self) {
        let (Some(timings), Some(Entry::Message(RoleInChat::User, _, text, Some(details)))) =
            (self.reply_timings.as_mut(), self.entries.last())
        else {
            return;
        };
        if details.image_attachments.is_empty() {
            return;
        }
        let target = text.trim();
        let occurrence = self
            .entries
            .iter()
            .filter(|entry| {
                matches!(entry, Entry::Message(RoleInChat::User, _, text, _) if text.trim() == target)
            })
            .count()
            .max(1);
        let key = format!("{:x}:{occurrence}", Sha256::digest(target.as_bytes()));
        let decoded: Vec<(&str, Vec<u8>)> = details
            .image_attachments
            .iter()
            .filter_map(attachments::decode_attachment_image_bytes)
            .collect();
        if !decoded.is_empty()
            && let Err(error) = timings.record_user_images(key, &decoded)
        {
            self.timing_error = Some(format!("{error:#}"));
        }
    }

    pub(super) fn user_image(
        &mut self,
        id: Option<String>,
        attachment: ImageAttachment,
        image: Arc<RenderImage>,
    ) {
        apply_user_image(&mut self.entries, id, attachment, image);
    }

    pub(super) fn agent_image(
        &mut self,
        id: Option<String>,
        attachment: ImageAttachment,
        image: Arc<RenderImage>,
    ) {
        apply_message_image(&mut self.entries, RoleInChat::Agent, id, attachment, image);
    }

    pub(super) fn mark_acp_history_replies(&mut self) {
        mark_history_replies(&mut self.entries);
    }

    pub(super) fn message(&mut self, role: RoleInChat, id: Option<String>, text: String) {
        if let Some(updated_index) = apply_message(
            &mut self.entries,
            self.core.phase.is_opening(),
            role,
            id,
            text,
        ) && !self.core.phase.is_opening()
            && updated_index < self.transcript.indexed_entries
        {
            let trailing = updated_index + 1 == self.entries.len();
            if (!trailing || self.transcript.search_valid_rows.is_some())
                && let Some(row) = self.transcript.row_for_entry(updated_index)
            {
                self.transcript.invalidate_search(row);
                if !trailing {
                    self.transcript.remeasure_rows([row]);
                }
            }
        }
    }

    pub(super) fn tool_update(&mut self, update: ToolCallUpdate) {
        if self.transcript.codex_outcomes.get().is_some()
            && (update.fields.name.as_deref() == Some("codex/subagent")
                || self
                    .tools
                    .get(&update.tool_call_id)
                    .is_some_and(|tool| tool.canonical_tool_name() == Some("codex/subagent")))
        {
            self.transcript.invalidate_codex_outcomes();
        }
        if self.transcript.search_valid_rows.is_some() {
            // New calls merge into the last tool group or append a fresh entry.
            let index = if self.tools.contains_key(&update.tool_call_id) {
                self.entries.iter().rposition(|entry| {
                    matches!(entry, Entry::Tools { ids } if ids.contains(&update.tool_call_id))
                })
            } else {
                self.entries
                    .len()
                    .checked_sub(1)
                    .filter(|&i| matches!(self.entries[i], Entry::Tools { .. }))
            };
            if let Some(index) = index
                && index < self.transcript.indexed_entries
                && let Some(row) = self.transcript.row_for_entry(index)
            {
                self.transcript.invalidate_search(row);
            }
        }
        apply_tool_update(&mut self.entries, &mut self.tools, &mut self.plan, update);
    }
}

impl Workspace {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn transcript_row_for(
        &self,
        slug: &str,
        chat: &Chat,
        row_index: usize,
        item_count: usize,
        surface: ChatSurface,
        transcript_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let current = chat.transcript.rows.get(row_index);
        let search_match = if surface == ChatSurface::Main {
            self.chats.search_match_state(row_index)
        } else {
            None
        };
        let content = chat_column_for(surface)
            .when(row_index > 0, |d| d.pt_2())
            .when(row_index == 0, |d| {
                d.when_some(chat.fork_context.as_ref(), |d, fork| {
                    d.child(self.fork_history_card(
                        slug,
                        fork,
                        chat.fork_expanded,
                        &chat.transcript,
                        cx,
                    ))
                })
            });
        let content = if let Some(TranscriptRow::Collaboration { id, collapsed }) = current {
            content.children(self.live_collaboration_card(slug, *id, *collapsed, cx))
        } else if let Some(TranscriptRow::Plan) = current {
            content.children(self.plan_card(chat, slug, cx))
        } else if let Some(TranscriptRow::Entries(range)) = current {
            let first = range.start;
            if let Entry::Message(role, _, text, timing) = &chat.entries[first] {
                let truncated = self
                    .connected_chat()
                    .and_then(|view| view.read(cx).snapshot.messages.get(first))
                    .is_some_and(|message| message.truncated);
                content
                    .when(truncated, |column| {
                        column.child(hint(t("Showing end of message only", "仅显示消息末尾"), cx))
                    })
                    .child(self.chat_message(
                        slug,
                        row_index,
                        first,
                        *role,
                        text,
                        timing.as_ref(),
                        chat,
                        search_match,
                        transcript_width,
                        window,
                        cx,
                    ))
            } else {
                content.child(self.chat_activity(
                    slug,
                    row_index,
                    first,
                    &chat.entries[range.clone()],
                    chat,
                    search_match,
                    window,
                    cx,
                ))
            }
        } else {
            content.when_some(chat.active_turn.as_ref(), |d, turn| {
                d.child(render_thinking_footer(chat, turn, cx))
            })
        };
        let is_last = row_index + 1 == item_count;
        let content = content.when(search_match == Some(true), |d| {
            d.rounded(px(12.))
                .border_1()
                .border_color(cx.theme().ring.opacity(0.45))
                .bg(cx.theme().ring.opacity(0.04))
        });
        // Rows appended during a live turn (and the live thinking row) ease in.
        let content = match current {
            Some(TranscriptRow::Entries(range)) => effects::enter_rise(
                content,
                ("transcript-enter", range.start),
                chat.transcript.fresh_at(range.start),
            ),
            None => effects::rise_in(content, "transcript-thinking-enter").into_any_element(),
            _ => content.into_any_element(),
        };
        div()
            .id(SharedString::from(format!(
                "transcript-row-{slug}-{row_index}"
            )))
            .w_full()
            .when(row_index == 0, |d| d.pt_4())
            .when(is_last, |d| d.pb_3())
            .child(content)
    }

    fn fork_history_card(
        &self,
        slug: &str,
        fork: &ForkSeed,
        expanded: bool,
        transcript: &Transcript,
        cx: &mut Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let toggle_slug = slug.to_owned();
        let origin_jump = fork
            .origin_slug
            .as_ref()
            .filter(|origin| notices::session_is_navigable(&self.view.library, origin));
        col()
            .w_full()
            .min_w_0()
            .pb_3()
            .gap_2p5()
            .child(
                col()
                    .id("fork-history-card")
                    .w_full()
                    .min_w_0()
                    .rounded(px(12.))
                    .bg(surfaces.over.opacity(0.42))
                    .border_1()
                    .border_color(surfaces.accent_edge)
                    .p_2()
                    .gap_2()
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .justify_between()
                            .gap_2()
                            .px_1()
                            .child(
                                row()
                                    .id("fork-history-toggle-head")
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1p5()
                                    .cursor_pointer()
                                    .tooltip({
                                        let tip = if is_zh() {
                                            format!(
                                                "分叉自「{}」· 继承 {} 条历史",
                                                fork.origin_name, fork.message_count
                                            )
                                        } else if fork.message_count == 1 {
                                            format!(
                                                "Forked from \"{}\" · 1 inherited message",
                                                fork.origin_name
                                            )
                                        } else {
                                            format!(
                                                "Forked from \"{}\" · {} inherited messages",
                                                fork.origin_name, fork.message_count
                                            )
                                        };
                                        move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                                    })
                                    .on_click(cx.listener({
                                        let slug = toggle_slug.clone();
                                        move |s, _, w, cx| {
                                            s.click(
                                                Click::Chat(ChatAction::ToggleForkHistory(
                                                    slug.clone(),
                                                )),
                                                w,
                                                cx,
                                            );
                                        }
                                    }))
                                    .child(
                                        Icon::new(gpui::assets::IconName::GitBranch)
                                            .with_size(px(14.))
                                            .text_color(cx.theme().ring)
                                            .flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(tf!(
                                                "Forked from \"{}\"",
                                                "分叉自「{}」",
                                                fork.origin_name
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded_full()
                                            .bg(surfaces.tint)
                                            .border_1()
                                            .border_color(surfaces.accent_edge)
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().ring)
                                            .child(if is_zh() {
                                                format!("继承 {} 条历史", fork.message_count)
                                            } else if fork.message_count == 1 {
                                                "1 inherited message".to_owned()
                                            } else {
                                                format!(
                                                    "{} inherited messages",
                                                    fork.message_count
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                row()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .when_some(origin_jump.cloned(), |r, origin_slug| {
                                        r.child(
                                            Button::new("fork-open-origin")
                                                .ghost()
                                                .xsmall()
                                                .h(px(22.))
                                                .px_1p5()
                                                .rounded(px(6.))
                                                .tooltip(t(
                                                    "Jump to original session",
                                                    "跳转到原会话",
                                                ))
                                                .accessibility_label(t(
                                                    "Jump to original session",
                                                    "跳转到原会话",
                                                ))
                                                .child(
                                                    row()
                                                        .gap_0p5()
                                                        .text_size(px(11.))
                                                        .text_color(surfaces.soft)
                                                        .child(t("Original", "原会话"))
                                                        .child(
                                                            Icon::new(
                                                                gpui::assets::IconName::ArrowUpRight,
                                                            )
                                                            .with_size(px(11.)),
                                                        ),
                                                )
                                                .on_click(cx.listener(move |s, _, w, cx| {
                                                    s.click(
                                                        Click::Chat(ChatAction::OpenForkOrigin(
                                                            origin_slug.clone(),
                                                        )),
                                                        w,
                                                        cx,
                                                    );
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new("fork-toggle-history")
                                            .ghost()
                                            .xsmall()
                                            .h(px(22.))
                                            .px_1p5()
                                            .rounded(px(6.))
                                            .tooltip(if expanded {
                                                t(
                                                    "Collapse inherited history",
                                                    "收起继承的历史对话",
                                                )
                                            } else {
                                                t(
                                                    "Expand inherited history",
                                                    "展开查看继承的历史对话",
                                                )
                                            })
                                            .accessibility_label(if expanded {
                                                t("Collapse fork history", "收起分叉历史")
                                            } else {
                                                t("Expand fork history", "展开分叉历史")
                                            })
                                            .child(
                                                row()
                                                    .gap_0p5()
                                                    .text_size(px(11.))
                                                    .text_color(cx.theme().ring)
                                                    .child(if expanded {
                                                        t("Collapse", "收起")
                                                    } else {
                                                        t("View history", "查看历史")
                                                    })
                                                    .child(
                                                        Icon::new(if expanded {
                                                            IconName::ChevronUp
                                                        } else {
                                                            IconName::ChevronDown
                                                        })
                                                        .with_size(px(12.)),
                                                    ),
                                            )
                                            .on_click(cx.listener(move |s, _, w, cx| {
                                                s.click(
                                                    Click::Chat(ChatAction::ToggleForkHistory(
                                                        toggle_slug.clone(),
                                                    )),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    )
                    .when(expanded, |card| {
                        let turns_list = col()
                            .w_full()
                            .min_w_0()
                            .gap_1p5()
                            .when(fork.omitted_count > 0, |c| {
                                c.child(
                                    div()
                                        .px_2()
                                        .text_size(px(11.))
                                        .text_color(surfaces.mut_fg)
                                        .child(if is_zh() {
                                            format!(
                                                "已省略最早 {} 条较早历史（超出上下文预览上限）",
                                                fork.omitted_count
                                            )
                                        } else if fork.omitted_count == 1 {
                                            "1 earliest message omitted (exceeds context preview limit)".to_owned()
                                        } else {
                                            format!(
                                                "{} earliest messages omitted (exceeds context preview limit)",
                                                fork.omitted_count
                                            )
                                        }),
                                )
                            })
                            .children(fork.turns.iter().enumerate().map(|(idx, turn)| {
                                let is_user = turn.speaker == "用户"
                                    || turn.speaker.eq_ignore_ascii_case("user");
                                let speaker_label = if is_user {
                                    t("User", "用户").to_owned()
                                } else if turn.speaker == "助手"
                                    || turn.speaker.eq_ignore_ascii_case("assistant")
                                {
                                    t("Assistant", "助手").to_owned()
                                } else {
                                    turn.speaker.clone()
                                };
                                col()
                                    .w_full()
                                    .min_w_0()
                                    .p_2()
                                    .gap_1()
                                    .rounded(px(8.))
                                    .bg(surfaces.inset)
                                    .border_1()
                                    .border_color(surfaces.line)
                                    .child(
                                        row().gap_1p5().child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(if is_user {
                                                    surfaces.tint
                                                } else {
                                                    surfaces.over
                                                })
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(if is_user {
                                                    cx.theme().ring
                                                } else {
                                                    surfaces.sub
                                                })
                                                .child(speaker_label),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_xs()
                                            .line_height(rems(1.45))
                                            .text_color(surfaces.soft)
                                            .child(
                                                crate::ui::appearance::markdown_accent(
                                                    crate::ui::markdown_image::attach_text_view(
                                                        TextView::new(
                                                            &self.markdown_state_with_search(
                                                                transcript,
                                                                0,
                                                                MarkdownKey {
                                                                    entry_index: idx,
                                                                    slot: MarkdownSlot::ForkTurn,
                                                                },
                                                                &turn.body,
                                                                MarkdownFormat::Links,
                                                                None,
                                                                cx,
                                                            ),
                                                        )
                                                        .markdown_extensions(
                                                            crate::ui::math::extensions(),
                                                        )
                                                        .style(
                                                            TextViewStyle::default()
                                                                .paragraph_gap(rems(0.4))
                                                                .table(
                                                                    StyleRefinement::default()
                                                                        .bg(surfaces.over),
                                                                )
                                                                .table_head(
                                                                    crate::ui::appearance::markdown_table_head_style(cx),
                                                                ),
                                                        )
                                                        .scrollable(false)
                                                        .selectable(true),
                                                        self.view.work_dir.clone(),
                                                        Some(self.image_preview_callback(cx)),
                                                    ),
                                                    cx,
                                                ),
                                            ),
                                    )
                            }));
                        card.child(div().h(px(1.)).mx_1().bg(surfaces.line))
                            .child(turns_list)
                    }),
            )
            .child(
                row()
                    .w_full()
                    .gap_2()
                    .px_1()
                    .child(div().flex_1().h(px(1.)).bg(surfaces.line))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(surfaces.mut_fg)
                            .child(t("New conversation below fork", "以下为分叉后的新对话")),
                    )
                    .child(div().flex_1().h(px(1.)).bg(surfaces.line)),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn chat_message(
        &self,
        slug: &str,
        row_index: usize,
        index: usize,
        role: RoleInChat,
        text: &str,
        timing: Option<&MessageDetails>,
        chat: &Chat,
        search_match: Option<bool>,
        transcript_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if role == RoleInChat::User
            && timing.is_none_or(|details| details.notification.is_some())
            && let Some(batch) = crate::store::Batch::from_notification(slug, text)
        {
            return self.collaboration_result_card(&batch, index, chat, cx);
        }
        let key = SharedString::from(format!("{}-{index}", chat.generation));
        let is_user = role == RoleInChat::User;
        let streaming = !is_user
            && chat
                .active_turn
                .as_ref()
                .is_some_and(|turn| index >= turn.first_entry);
        let images = timing
            .map(|details| details.images.as_slice())
            .unwrap_or(&[]);
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let message = if is_user {
            user_message_bubble(&surfaces)
        } else {
            col().min_w_0().py_2().gap_1p5().w_full()
        };
        let bot_sender = (!is_user && is_turn_first_agent_message(&chat.entries, index))
            .then(|| {
                self.view
                    .library
                    .session_workspace(slug)
                    .and_then(|(_, _, task)| task.bot_id)
                    .and_then(|id| self.view.library.global_bot(id))
                    .map(|bot| (bot.name.clone(), bot.resolved_avatar()))
            })
            .flatten();
        let message = message
            .when_some(bot_sender, |d, (bot_name, bot_avatar)| {
                let theme = cx.theme();
                d.child(
                    row()
                        .items_center()
                        .gap_1p5()
                        .pb_0p5()
                        .child(crate::ui::bots::bot_pixel_avatar(
                            bot_avatar,
                            px(18.),
                            px(6.),
                        ))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground.opacity(0.85))
                                .child(bot_name),
                        ),
                )
            })
            .when(!images.is_empty(), |d| {
                let all_images: Rc<[_]> = images.into();
                let scale_factor = window.scale_factor().max(1.0);
                d.child(
                    row()
                        .flex_wrap()
                        .gap_1p5()
                        .children(images.iter().enumerate().map(|(img_idx, preview)| {
                            let all_images = all_images.clone();
                            let card_id = if is_user {
                                ("user-msg-image", index * 16 + img_idx)
                            } else {
                                ("agent-msg-image", index * 16 + img_idx)
                            };
                            let build_preview = {
                                let all_images = all_images.clone();
                                move || {
                                    let items = all_images
                                        .iter()
                                        .enumerate()
                                        .map(|(i, render)| {
                                            let sz = render.size(0);
                                            ImagePreviewItem::new(
                                                render.clone(),
                                                tf!("Image {}", "图片 {}", i + 1),
                                                Some((u32::from(sz.width), u32::from(sz.height))),
                                            )
                                            .with_save_source(ImageSaveSource::Render(
                                                render.clone(),
                                            ))
                                        })
                                        .collect();
                                    ImagePreview::new(items, img_idx)
                                }
                            };
                            let open_preview = build_preview.clone();
                            let on_open = cx.listener(move |s, _, w, cx| {
                                s.click(Click::OpenImagePreview(open_preview()), w, cx);
                            });
                            let menu_ws = cx.weak_entity();
                            let menu_preview = build_preview;
                            let menu_save_source = ImageSaveSource::Render(preview.clone());
                            let menu_title = tf!("Image {}", "图片 {}", img_idx + 1);
                            let menu_dir = self.view.work_dir.clone();
                            if is_user {
                                div()
                                    .id(card_id)
                                    .size(px(94.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(13.))
                                    .border_1()
                                    .border_color(surfaces.accent_edge)
                                    .bg(surfaces.card)
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(cx.theme().ring))
                                    .tooltip(|w, cx| {
                                        Tooltip::new(t("Click to view full image", "点击查看大图"))
                                            .build(w, cx)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, w, cx| {
                                        gpui::base::TextSelection::end(w, cx);
                                        cx.stop_propagation();
                                    })
                                    .on_click(on_open)
                                    .child(
                                        img(preview.clone())
                                            .w(px(88.))
                                            .h(px(88.))
                                            .rounded(px(10.))
                                            .object_fit(gpui::ObjectFit::Cover),
                                    )
                                    .context_menu(move |menu, _, _| {
                                        let ws = menu_ws.clone();
                                        let open = menu_preview.clone();
                                        let menu = menu
                                            .item(
                                                PopupMenuItem::new(t(
                                                    "View Full Image",
                                                    "查看大图",
                                                ))
                                                .icon(gpui::assets::IconName::Maximize)
                                                .on_click(move |_, w, cx| {
                                                    let _ = ws.update(cx, |s, cx| {
                                                        s.click(
                                                            Click::OpenImagePreview(open()),
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            )
                                            .separator();
                                        append_save_menu_items(
                                            menu,
                                            menu_save_source.clone(),
                                            menu_title.clone(),
                                            menu_dir.clone(),
                                        )
                                    })
                                    .into_any_element()
                            } else {
                                let sz = preview.size(0);
                                let logical_w = (u32::from(sz.width).max(1) as f32) / scale_factor;
                                let logical_h = (u32::from(sz.height).max(1) as f32) / scale_factor;
                                let fit = (480.0 / logical_w).min(360.0 / logical_h).min(1.0);
                                let draw_w = (logical_w * fit).max(1.0);
                                let draw_h = (logical_h * fit).max(1.0);
                                div()
                                    .w(px(draw_w))
                                    .max_w_full()
                                    .aspect_ratio(draw_w / draw_h)
                                    .child(
                                        img(preview.clone())
                                            .id(card_id)
                                            .size_full()
                                            .rounded(px(10.))
                                            .border_1()
                                            .border_color(surfaces.line)
                                            .bg(surfaces.card)
                                            .object_fit(gpui::ObjectFit::Cover)
                                            .cursor_pointer()
                                            .hover(|s| s.border_color(cx.theme().ring))
                                            .tooltip(|w, cx| {
                                                Tooltip::new(t(
                                                    "Click to view full image",
                                                    "点击查看大图",
                                                ))
                                                .build(w, cx)
                                            })
                                            .on_mouse_down(MouseButton::Left, |_, w, cx| {
                                                gpui::base::TextSelection::end(w, cx);
                                                cx.stop_propagation();
                                            })
                                            .on_click(on_open),
                                    )
                                    .context_menu(move |menu, _, _| {
                                        let ws = menu_ws.clone();
                                        let open = menu_preview.clone();
                                        let menu = menu
                                            .item(
                                                PopupMenuItem::new(t(
                                                    "View Full Image",
                                                    "查看大图",
                                                ))
                                                .icon(gpui::assets::IconName::Maximize)
                                                .on_click(move |_, w, cx| {
                                                    let _ = ws.update(cx, |s, cx| {
                                                        s.click(
                                                            Click::OpenImagePreview(open()),
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            )
                                            .separator();
                                        append_save_menu_items(
                                            menu,
                                            menu_save_source.clone(),
                                            menu_title.clone(),
                                            menu_dir.clone(),
                                        )
                                    })
                                    .into_any_element()
                            }
                        })),
                )
            })
            .when(!text.is_empty() || images.is_empty(), |d| {
                let display = if is_user && search_match.is_none() {
                    references::display(text)
                } else {
                    std::borrow::Cow::Borrowed(text)
                };
                let format = if streaming {
                    MarkdownFormat::Streaming
                } else {
                    MarkdownFormat::Message
                };
                let md_state = self.markdown_state_with_search(
                    &chat.transcript,
                    row_index,
                    MarkdownKey {
                        entry_index: index,
                        slot: MarkdownSlot::Message,
                    },
                    &display,
                    format,
                    search_match,
                    cx,
                );
                let pending_async_parse = !display.trim().is_empty()
                    && md_state.read(cx).rendered_text().source().is_empty();
                let pending_fallback = pending_async_parse.then(|| display.into_owned());
                d.child(
                    div()
                        .when(search_match == Some(true), |d| {
                            let list = chat.transcript.list.clone();
                            d.on_children_prepainted(move |_, window, cx| {
                                let Some(target) = window.take_autoscroll() else {
                                    return;
                                };
                                // The list's same-frame autoscroll registers accessibility nodes
                                // twice. Scroll after the frame, once the row has been measured.
                                let list = list.clone();
                                window.defer(cx, move |window, _| {
                                    let viewport = list.viewport_bounds();
                                    let delta = if target.top() < viewport.top() {
                                        target.top() - viewport.top()
                                    } else {
                                        (target.bottom() - viewport.bottom()).max(px(0.))
                                    };
                                    if delta != px(0.) {
                                        list.scroll_by(delta);
                                        window.refresh();
                                    }
                                });
                            })
                        })
                        .id(("acp-message", index))
                        .role(Role::Document)
                        .aria_label(text.to_owned())
                        .aria_description(if is_user {
                            t("User message", "用户消息")
                        } else {
                            t("Assistant reply", "助手回复")
                        })
                        .min_w_0()
                        .child(crate::ui::appearance::markdown_accent(
                            message_view(
                                &md_state,
                                streaming,
                                is_user,
                                transcript_width,
                                &surfaces,
                                window,
                                cx,
                            )
                            .on_link_click(Self::chat_link_handler(cx))
                            .map(|view| {
                                let preview = Some(self.image_preview_callback(cx));
                                if self
                                    .connection
                                    .as_ref()
                                    .is_some_and(|host| host.client.cloud_id().is_some())
                                {
                                    crate::ui::markdown_image::attach_remote_text_view(
                                        view, preview,
                                    )
                                } else {
                                    crate::ui::markdown_image::attach_text_view(
                                        view,
                                        self.session_work_dir(slug),
                                        preview,
                                    )
                                }
                            }),
                            cx,
                        ))
                        .when_some(pending_fallback, |d, fallback| {
                            d.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_sm()
                                    .line_height(rems(1.6))
                                    .text_color(cx.theme().foreground)
                                    .child(fallback),
                            )
                        }),
                )
            });
        let is_streaming_tail = streaming && index + 1 == chat.entries.len();
        let show_footer = is_user || is_turn_last_row(&chat.entries, index + 1);
        let footer_timing = if is_user {
            timing
        } else {
            timing
                .filter(|t| t.elapsed.is_some() || t.ended_at.is_some())
                .or_else(|| turn_timing(chat, index + 1))
        };
        col()
            .min_w_0()
            .gap_0p5()
            .when(is_user, user_message_column)
            .group(key.clone())
            .child(message)
            .map(|d| {
                if is_streaming_tail {
                    if let Some(turn) = chat.active_turn.as_ref() {
                        d.child(render_thinking_footer(chat, turn, cx))
                    } else {
                        d.child(div().h(MESSAGE_FOOTER_HEIGHT))
                    }
                } else if !show_footer || (!is_user && streaming) {
                    d
                } else {
                    d.child(self.render_message_footer(
                        slug,
                        key,
                        index,
                        index + 1,
                        is_user,
                        footer_timing,
                        chat,
                        &surfaces,
                        window,
                        cx,
                    ))
                }
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_message_footer(
        &self,
        slug: &str,
        group_key: SharedString,
        anchor_index: usize,
        row_end: usize,
        is_user: bool,
        timing: Option<&MessageDetails>,
        chat: &Chat,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let footer_focus = window.use_keyed_state(
            (ElementId::from(group_key.clone()), "footer-focus"),
            cx,
            |_, cx| cx.focus_handle().tab_stop(false),
        );
        let busy = self.is_processing() || chat.core.phase.is_opening();
        let regen_slug = slug.to_owned();
        let fork_slug = slug.to_owned();
        let generation = chat.generation;
        let can_regenerate = !is_user && find_turn_prompt(&chat.entries, anchor_index).is_some();
        let is_latest_reply = !is_user && is_latest_turn_tail(&chat.entries, row_end);
        let keep_visible = is_latest_reply && chat.active_turn.is_none();
        let steer_status = is_user.then(|| timing.and_then(|t| t.steer)).flatten();
        let can_copy = if is_user {
            matches!(&chat.entries[anchor_index], Entry::Message(_, _, text, _) if !text.trim().is_empty())
        } else {
            turn_agent_parts(&chat.entries, row_end).next().is_some()
        };
        let avg_speed_label = (!is_user)
            .then(|| turn_average_tokens_per_sec(&chat.entries, row_end, timing))
            .flatten()
            .and_then(super::token_speed::format_avg_tokens_per_sec);
        let has_time_meta = timing.is_some_and(|t| t.elapsed.is_some() || t.ended_at.is_some())
            || avg_speed_label.is_some();
        let actions = row()
            .items_center()
            .gap_1p5()
            .when(can_copy, |r| {
                let workspace = cx.weak_entity();
                let slug = slug.to_owned();
                r.child(
                    Clipboard::new(("copy-message", anchor_index))
                        .value_fn(move |_, cx| {
                            let Some(workspace) = workspace.upgrade() else {
                                return SharedString::default();
                            };
                            let Some(chat) = workspace
                                .read(cx)
                                .chats
                                .tasks
                                .get(&slug)
                                .filter(|chat| chat.generation == generation)
                            else {
                                return SharedString::default();
                            };
                            if is_user {
                                match chat.entries.get(anchor_index) {
                                    Some(Entry::Message(RoleInChat::User, _, text, _)) => {
                                        text.clone().into()
                                    }
                                    _ => SharedString::default(),
                                }
                            } else {
                                turn_agent_text(&chat.entries, row_end).into()
                            }
                        })
                        .tooltip(t("Copy message", "复制消息"))
                        .accessibility_label(t("Copy message", "复制消息")),
                )
            })
            .when(can_regenerate && self.connection.is_none(), |r| {
                r.child(
                    Button::new(("regenerate-message", anchor_index))
                        .ghost()
                        .xsmall()
                        .size(px(22.))
                        .rounded(px(6.))
                        .icon(Icon::new(gpui::assets::IconName::RotateCcw).with_size(px(13.)))
                        .disabled(busy)
                        .tooltip(if is_latest_reply {
                            t("Regenerate reply", "重新生成回复")
                        } else {
                            t(
                                "Fork from this message and regenerate",
                                "从此条消息分叉并重新生成",
                            )
                        })
                        .accessibility_label(t("Regenerate reply", "重新生成回复"))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(
                                Click::Chat(ChatAction::Regenerate(
                                    regen_slug.clone(),
                                    generation,
                                    anchor_index,
                                )),
                                w,
                                cx,
                            );
                        })),
                )
            })
            .when(self.connection.is_none(), |r| {
                r.child(
                    Button::new(("fork-message", anchor_index))
                        .ghost()
                        .xsmall()
                        .size(px(22.))
                        .rounded(px(6.))
                        .icon(Icon::new(gpui::assets::IconName::GitBranch).with_size(px(13.)))
                        .disabled(busy)
                        .tooltip(if is_user {
                            t(
                                "Fork new session from this prompt",
                                "从此条提问分叉出新会话",
                            )
                        } else {
                            t("Fork new session from here", "从这里分叉出新会话")
                        })
                        .accessibility_label(t("Fork new session from here", "从这里分叉出新会话"))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(
                                Click::Chat(ChatAction::ForkFrom(
                                    fork_slug.clone(),
                                    generation,
                                    anchor_index,
                                )),
                                w,
                                cx,
                            );
                        })),
                )
            })
            .when(has_time_meta, |d| {
                d.child(div().w(px(1.)).h(px(12.)).mx_0p5().bg(surfaces.line))
                    .child(
                        Icon::new(gpui::assets::IconName::Clock)
                            .with_size(px(13.))
                            .text_color(surfaces.sub),
                    )
            })
            .when_some(timing.and_then(|t| t.elapsed), |d, elapsed| {
                d.child(hint(elapsed_label(elapsed), cx))
            })
            .when_some(
                timing.and_then(|timing| {
                    let prefix = if is_user {
                        t("Sent at", "发送于")
                    } else if turn_interrupted(&chat.entries, &chat.tools, row_end) {
                        t("Interrupted at", "中断于")
                    } else {
                        t("Completed at", "完成于")
                    };
                    timing
                        .ended_at
                        .map(|ended_at| format!("{prefix} {}", ended_at.format("%H:%M:%S")))
                }),
                |d, label| d.child(hint(label, cx)),
            )
            .when_some(avg_speed_label, |d, label| d.child(hint(label, cx)));

        let footer = row()
            .id(("message-footer", anchor_index))
            .role(Role::Group)
            .aria_label(t("Message actions", "消息操作"))
            .h(MESSAGE_FOOTER_HEIGHT)
            .items_center()
            .gap_1p5()
            .map(|row| {
                if is_user {
                    row.self_end()
                } else if can_copy {
                    // Cancel `Clipboard`'s `Size::XSmall` ghost button inset (`(1.25rem - 0.75rem) / 2`)
                    // so the leading icon aligns flush with the transcript left edge and activity icons.
                    row.ml(rems(-0.25))
                } else {
                    // Leading `22px` ghost button with `13px` icon has a `4.5px` horizontal inset.
                    row.ml(px(-4.5))
                }
            });

        if let Some(steer) = steer_status {
            let hover_actions = actions
                .id(("message-footer-actions", anchor_index))
                .track_focus(footer_focus.read(cx))
                .opacity(0.)
                .group_hover(group_key, |style| style.opacity(1.))
                .hover(|style| style.opacity(1.))
                .when(window.last_input_was_keyboard(), |d| {
                    d.in_focus(|style| style.opacity(1.))
                })
                .child(div().w(px(1.)).h(px(12.)).mx_0p5().bg(surfaces.line));
            footer.child(hover_actions).child(render_steer_status(
                anchor_index,
                steer,
                surfaces,
                cx,
            ))
        } else {
            footer
                .track_focus(footer_focus.read(cx))
                .opacity(if keep_visible { 0.78 } else { 0. })
                .group_hover(group_key, |style| style.opacity(1.))
                .hover(|style| style.opacity(1.))
                .when(window.last_input_was_keyboard(), |d| {
                    d.in_focus(|style| style.opacity(1.))
                })
                .child(actions)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn chat_activity(
        &self,
        slug: &str,
        row_index: usize,
        first: usize,
        entries: &[Entry],
        chat: &Chat,
        search_match: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mut thoughts = 0;
        let mut tools = 0;
        let mut failed = 0;
        let mut interrupted = 0;
        let mut active_tools = 0;
        let in_active_turn = chat
            .active_turn
            .as_ref()
            .is_some_and(|turn| first >= turn.first_entry);
        let mut subagents = subagents::Activity::new(chat, first + entries.len(), in_active_turn);
        let mut helpers = Vec::new();
        for entry in entries {
            match entry {
                Entry::Thought { .. } => thoughts += 1,
                Entry::Tools { ids } => {
                    tools += ids.len();
                    for id in ids {
                        let tool = &chat.tools[id];
                        subagents.record(id, tool);
                        if let Some(receipt) = tool.helper_receipt(slug)
                            && !helpers.contains(&receipt)
                        {
                            helpers.push(receipt);
                        }
                        let unfinished = tool.interrupted.is_none()
                            && matches!(
                                tool.status,
                                ToolCallStatus::Pending | ToolCallStatus::InProgress
                            );
                        if unfinished && !in_active_turn {
                            interrupted += 1;
                        } else {
                            interrupted += usize::from(tool.interrupted.is_some());
                            active_tools += usize::from(unfinished);
                        }
                        failed += usize::from(tool.status == ToolCallStatus::Failed);
                    }
                }
                Entry::Message(..) => {
                    unreachable!("activity groups only contain thinking and tools")
                }
            }
        }
        let is_live_tail = in_active_turn && first + entries.len() == chat.entries.len();
        let subagent_actions = subagents.actions;
        let mut title = if is_zh() {
            match (thoughts, tools - subagent_actions) {
                (0, 0) => String::new(),
                (0, tools)
                    if !is_live_tail && active_tools == 0 && failed == 0 && interrupted == 0 =>
                {
                    format!("已完成 {tools} 项操作")
                }
                (0, tools) => format!("调用 {tools} 个工具"),
                (thoughts, 0) => format!("思考 {thoughts} 次"),
                (thoughts, tools) => format!("思考 {thoughts} 次 · 调用 {tools} 个工具"),
            }
        } else {
            let plural =
                |n: usize, one: &'static str, many: &'static str| if n == 1 { one } else { many };
            match (thoughts, tools - subagent_actions) {
                (0, 0) => String::new(),
                (0, tools)
                    if !is_live_tail && active_tools == 0 && failed == 0 && interrupted == 0 =>
                {
                    format!("Completed {tools} {}", plural(tools, "action", "actions"))
                }
                (0, tools) => format!("Called {tools} {}", plural(tools, "tool", "tools")),
                (thoughts, 0) => {
                    format!("Thought {thoughts} {}", plural(thoughts, "time", "times"))
                }
                (thoughts, tools) => format!(
                    "Thought {thoughts} {} · Called {tools} {}",
                    plural(thoughts, "time", "times"),
                    plural(tools, "tool", "tools")
                ),
            }
        };
        if subagent_actions > 0 {
            if !title.is_empty() {
                title.push_str(" · ");
            }
            if is_zh() {
                title.push_str(&format!("子代理操作 {subagent_actions} 次"));
            } else {
                let unit = if subagent_actions == 1 {
                    "action"
                } else {
                    "actions"
                };
                title.push_str(&format!("{subagent_actions} subagent {unit}"));
            }
        }
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let status_badge: AnyElement = if active_tools > 0 || is_live_tail {
            effects::running_icon(px(15.), cx.theme().ring)
        } else if failed > 0 {
            Icon::new(gpui::assets::IconName::CircleAlert)
                .with_size(px(15.))
                .text_color(surfaces.negative)
                .into_any_element()
        } else if interrupted > 0 {
            Icon::new(gpui::assets::IconName::CircleAlert)
                .with_size(px(15.))
                .text_color(surfaces.warning)
                .into_any_element()
        } else {
            Icon::new(gpui::assets::IconName::CircleCheck)
                .with_size(px(15.))
                .text_color(surfaces.positive)
                .into_any_element()
        };
        let only_agents = tools > 0 && subagent_actions + helpers.len() == tools && thoughts == 0;
        let open = chat
            .activity_expanded
            .get(&first)
            .copied()
            .unwrap_or(!self.settings.general.compact_mode && !only_agents);
        let reveal_id = SharedString::from(format!("{}-activity-{first}", chat.generation));
        let progress = activity_progress(reveal_id.clone().into(), open, window, cx);
        let toggle = Click::Chat(ChatAction::ToggleActivity(
            slug.to_owned(),
            chat.generation,
            first,
            !open,
        ));
        let hover_outset = px(6.);
        let heading = activity_button(("activity-summary", first))
            .w_auto()
            .mx(-hover_outset)
            .accessibility_label(title.clone())
            .tooltip(title.clone())
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .pl(hover_outset)
                    .pr(hover_outset)
                    .gap_2()
                    .text_sm()
                    .text_color(surfaces.soft)
                    .child(status_badge)
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(title),
                    )
                    .child(activity_chevron(progress, cx))
                    .when(failed > 0, |d| {
                        d.child(
                            hint(tf!("{failed} failed", "{failed} 项失败"), cx)
                                .text_color(surfaces.negative)
                                .flex_shrink_0(),
                        )
                    })
                    .when(interrupted > 0, |d| {
                        d.child(
                            hint(tf!("{interrupted} interrupted", "{interrupted} 项中断"), cx)
                                .flex_shrink_0(),
                        )
                    }),
            )
            .on_click(cx.listener(move |s, _, w, cx| s.click(toggle.clone(), w, cx)));
        let row_end = first + entries.len();
        let show_footer = !is_live_tail && is_turn_last_row(&chat.entries, row_end);
        let group_key = SharedString::from(format!("activity-{}-{first}", chat.generation));
        let mut group = col()
            .id(("activity", first))
            .min_w_0()
            .group(group_key.clone());
        let show_bottom_collapse = thoughts + tools >= 3
            || entries
                .iter()
                .any(|entry| matches!(entry, Entry::Thought { expanded: true, .. }));
        let details = if open || progress > 0. {
            let mut entries_view = col().min_w_0().pb_1();
            for (offset, entry) in entries.iter().enumerate() {
                match entry {
                    Entry::Thought { text, expanded, .. } => {
                        entries_view = entries_view.child(activity_branch(
                            self.activity_thought(
                                slug,
                                row_index,
                                first + offset,
                                text,
                                *expanded,
                                chat,
                                search_match,
                                window,
                                cx,
                            ),
                            !show_bottom_collapse && offset + 1 == entries.len(),
                            cx,
                        ));
                    }
                    Entry::Tools { ids, .. } => {
                        for (tool_index, id) in ids.iter().enumerate() {
                            entries_view = entries_view.child(activity_branch(
                                self.activity_tool(slug, id, chat, search_match, window, cx),
                                !show_bottom_collapse
                                    && offset + 1 == entries.len()
                                    && tool_index + 1 == ids.len(),
                                cx,
                            ));
                        }
                    }
                    Entry::Message(..) => {
                        unreachable!("activity groups only contain thinking and tools")
                    }
                }
            }
            if show_bottom_collapse {
                let collapse = Click::Chat(ChatAction::ToggleActivity(
                    slug.to_owned(),
                    chat.generation,
                    first,
                    false,
                ));
                entries_view = entries_view.child(activity_branch(
                    row().h(px(28.)).pl_2().items_center().child(
                        Button::new(("activity-collapse-bottom", first))
                            .xsmall()
                            .ghost()
                            .focus_ring(false)
                            .bg(cx.theme().secondary)
                            .cursor_pointer()
                            .icon(
                                Icon::new(IconName::ChevronUp)
                                    .with_size(ACTIVITY_CHEVRON_SIZE)
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .label(t("Collapse steps", "收起过程"))
                            .tooltip(t(
                                "Collapse thinking and tool call steps",
                                "收起思考与工具调用过程",
                            ))
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.click(collapse.clone(), w, cx)),
                            ),
                    ),
                    true,
                    cx,
                ));
            }
            Some(activity_panel(
                reveal_id.into(),
                progress,
                entries_view,
                window,
                cx,
            ))
        } else {
            None
        };
        let can_preview_file = self.panels.files.is_some();
        if subagent_actions > 0 {
            group = group.child(subagents.card(&surfaces, can_preview_file, cx).mb_2());
        }
        if !helpers.is_empty() {
            group = group.child(self.helper_card(&helpers, &surfaces, cx).mb_2());
        }
        group = group.child(heading).children(details);
        if show_footer {
            let anchor_index = row_end.saturating_sub(1);
            let footer_timing = turn_timing(chat, row_end);
            group = group.child(self.render_message_footer(
                slug,
                group_key,
                anchor_index,
                row_end,
                false,
                footer_timing,
                chat,
                &surfaces,
                window,
                cx,
            ));
        }
        group
    }

    #[allow(clippy::too_many_arguments)]
    fn activity_thought(
        &self,
        slug: &str,
        row_index: usize,
        index: usize,
        text: &str,
        expanded: bool,
        chat: &Chat,
        search_match: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let generation = chat.generation;
        let text = SharedString::from(text.to_owned());
        let key = ElementId::from(SharedString::from(format!("{generation}-thought-{index}")));
        let measured = window.use_keyed_state((key.clone(), "height"), cx, |_, _| px(0.));
        let full_height = *measured.read(cx);
        let line_height = window.rem_size() * 1.25;
        let preview_height = line_height * 6.;
        let clipped = full_height > preview_height + px(1.);
        let show_toggle = clipped || expanded;
        let progress = activity_progress(key.clone(), expanded, window, cx);
        let visible_height = preview_height + (full_height - preview_height).max(px(0.)) * progress;
        let thought_md = self.markdown_state_with_search(
            &chat.transcript,
            row_index,
            MarkdownKey {
                entry_index: index,
                slot: MarkdownSlot::Thought,
            },
            &text,
            MarkdownFormat::Links,
            search_match,
            cx,
        );
        let thought =
            col()
                .id(("acp-thought", index))
                .role(Role::Document)
                .aria_label(text.clone())
                .min_w_0()
                .text_sm()
                .line_height(rems(1.25))
                .text_color(cx.theme().muted_foreground)
                .child(activity_content(
                    div().child(crate::ui::appearance::markdown_accent(
                        crate::ui::markdown_image::attach_text_view(
                            TextView::new(&thought_md)
                                .markdown_extensions(crate::ui::math::extensions())
                                .style(TextViewStyle::default().table_head(
                                    crate::ui::appearance::markdown_table_head_style(cx),
                                ))
                                .scrollable(false)
                                .selectable(true)
                                .on_link_click(Self::chat_link_handler(cx))
                                .min_w_0()
                                .max_w_full(),
                            self.session_work_dir(slug),
                            Some(self.image_preview_callback(cx)),
                        ),
                        cx,
                    )),
                    (progress < 1.).then_some(visible_height),
                    measured,
                ));
        let action = Click::Chat(ChatAction::ToggleThought(
            slug.to_owned(),
            generation,
            index,
        ));
        col()
            .min_w_0()
            .child(
                activity_row()
                    .id(("thought-heading", index))
                    .child(activity_icon(gpui::assets::IconName::Brain, cx))
                    .child(hint(t("Thinking", "思考过程"), cx).text_sm()),
            )
            .child(
                col()
                    .ml(px(31.))
                    .mr_2()
                    .pb_1()
                    .gap_1()
                    .min_w_0()
                    .child(thought)
                    .when(show_toggle, |d| {
                        let title = if expanded {
                            t("Collapse thinking", "收起思考")
                        } else {
                            t("Show full thinking", "显示全部思考")
                        };
                        d.child(
                            Button::new(("thought-preview-toggle", index))
                                .xsmall()
                                .ghost()
                                .focus_ring(false)
                                .bg(cx.theme().secondary)
                                .self_start()
                                .cursor_pointer()
                                .icon(
                                    Icon::new(IconName::ChevronDown)
                                        .rotate(percentage(progress * 0.5))
                                        .with_size(ACTIVITY_CHEVRON_SIZE)
                                        .text_color(cx.theme().muted_foreground),
                                )
                                .label(title)
                                .on_click(
                                    cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)),
                                ),
                        )
                    }),
            )
    }

    fn tool_header(&self, tool: &Tool, search_match: Option<bool>, cx: &App) -> (Div, String) {
        use gpui::assets::IconName;
        let subagent = tool.subagent_action();
        let raw_title = match (tool.yi_action(), subagent, tool.plan_tool_title()) {
            (Some(action), _, _) => action.to_owned(),
            (_, Some(action), _) => tf!("Subagent · {action}", "子代理 · {action}"),
            (_, _, Some(title)) => title,
            _ if tool.title.is_empty() => tool_kind(tool.kind),
            _ => tool.title.clone(),
        };
        let title = {
            let single = single_line_title(&raw_title);
            if single.is_empty() {
                tool_kind(tool.kind)
            } else {
                single
            }
        };
        let status = tool.interrupted.unwrap_or_else(|| tool_status(tool.status));
        let color = match (tool.interrupted, tool.status) {
            (Some(_), _) => cx.theme().muted_foreground,
            (_, ToolCallStatus::Failed) => Surfaces::new(cx).negative,
            (_, ToolCallStatus::Completed) => cx.theme().muted_foreground,
            _ => cx.theme().ring,
        };
        let icon = match tool.kind {
            _ if subagent.is_some() => IconName::GitFork,
            ToolKind::Read => IconName::FileCode,
            ToolKind::Edit => IconName::FilePenLine,
            ToolKind::Search => IconName::Search,
            ToolKind::Fetch => IconName::Globe,
            ToolKind::Execute => IconName::SquareTerminal,
            _ => IconName::Wrench,
        };
        let title_el: AnyElement = if let Some(query) = &self.chats.search.pattern {
            let ranges = find_match_ranges(&title, query);
            if ranges.is_empty() {
                title.clone().into_any_element()
            } else {
                let bg = search_highlight_bg(search_match == Some(true), cx);
                let style = HighlightStyle {
                    background_color: Some(bg),
                    ..Default::default()
                };
                StyledText::new(title.clone())
                    .with_highlights(ranges.into_iter().map(|r| (r, style)))
                    .into_any_element()
            }
        } else {
            title.clone().into_any_element()
        };
        let surfaces = Surfaces::new(cx);
        let header = activity_row()
            .child(activity_icon(icon, cx))
            .child(div().flex_1().min_w_0().truncate().child(title_el))
            .when_some(tool.edit_stats, |r, (added, removed)| {
                r.child(
                    row()
                        .flex_shrink_0()
                        .gap_1()
                        .text_xs()
                        .font_family(mono_font(cx))
                        .when(removed > 0, |d| {
                            d.child(
                                div()
                                    .text_color(surfaces.negative)
                                    .child(format!("-{removed}")),
                            )
                        })
                        .when(added > 0, |d| {
                            d.child(
                                div()
                                    .text_color(surfaces.positive)
                                    .child(format!("+{added}")),
                            )
                        }),
                )
            })
            .child(hint(status, cx).text_color(color).flex_shrink_0());
        let accessible = match tool.edit_stats {
            Some((added, removed)) => {
                let mut parts = Vec::new();
                if removed > 0 {
                    parts.push(format!("-{removed}"));
                }
                if added > 0 {
                    parts.push(format!("+{added}"));
                }
                format!("{title} ({}) · {status}", parts.join(" "))
            }
            None => format!("{title} · {status}"),
        };
        (header, accessible)
    }

    fn activity_tool(
        &self,
        slug: &str,
        id: &ToolCallId,
        chat: &Chat,
        search_match: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let tool = &chat.tools[id];
        let (header, accessible) = self.tool_header(tool, search_match, cx);
        let key = SharedString::from(format!("tool-{}", id.0));
        let details = tool.has_details();
        let expanded = tool.expanded;
        let mut node = col().min_w_0();
        if details {
            let reveal_id = SharedString::from(format!("{}-tool-{}", chat.generation, id.0));
            let progress = activity_progress(reveal_id.clone().into(), expanded, window, cx);
            let action = Click::Chat(ChatAction::ToggleTool(
                slug.to_owned(),
                chat.generation,
                id.clone(),
            ));
            let tip = accessible.clone();
            let tip_key = SharedString::from(format!("tool-tip-{}", id.0));
            node = node.child(
                div()
                    .id(tip_key)
                    .w_full()
                    .min_w_0()
                    .tooltip(move |window, cx| wrapped_tooltip(tip.clone(), window, cx))
                    .child(
                        activity_button(key)
                            .accessibility_label(accessible)
                            .child(header.child(activity_chevron(progress, cx)))
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)),
                            ),
                    ),
            );
            if expanded || progress > 0. {
                node = node.child(activity_panel(
                    reveal_id.into(),
                    progress,
                    col().child(tool_details(id, tool, cx)),
                    window,
                    cx,
                ));
            }
        } else {
            let tip = accessible.clone();
            node = node.child(
                header
                    .id(key)
                    .role(Role::Label)
                    .aria_value(accessible.clone())
                    .aria_label(accessible)
                    .tooltip(move |window, cx| wrapped_tooltip(tip.clone(), window, cx)),
            );
        }
        node
    }

    pub(super) fn session_work_dir(&self, slug: &str) -> Option<PathBuf> {
        self.view
            .library
            .session_workspace(slug)
            .map(|(project, workspace, _)| workspace.directory(project).to_path_buf())
            .or_else(|| self.view.work_dir.clone())
    }

    pub(super) fn image_preview_callback(
        &self,
        cx: &Context<Self>,
    ) -> crate::ui::markdown_image::PreviewCallback {
        let weak = cx.weak_entity();
        Arc::new(move |preview, window, cx| {
            let _ = weak.update(cx, |workspace, cx| {
                workspace.click(Click::OpenImagePreview(preview), window, cx);
            });
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn markdown_state_with_search(
        &self,
        transcript: &Transcript,
        row_index: usize,
        key: MarkdownKey,
        text: &str,
        format: MarkdownFormat,
        search_match: Option<bool>,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        let state = transcript.markdown_state(row_index, key, text, format, cx);
        let rendered = state.read(cx).rendered_text();

        let query = self.chats.search.pattern.as_ref();
        let is_active = search_match == Some(true);
        let bg = query.as_ref().map(|_| search_highlight_bg(is_active, cx));
        let reveal_seq = if key.slot == MarkdownSlot::Message && is_active {
            Some(self.chats.search_jump_seq())
        } else {
            None
        };
        let desired = AppliedSearchHighlight {
            rendered: rendered.clone(),
            query: query.map(|q| q.as_str().to_owned()).unwrap_or_default(),
            background: bg,
            reveal_seq,
        };
        let (already_applied, mut revealed_seq) = {
            let guard = transcript.markdown.borrow();
            let previous = guard
                .entries
                .get(&key)
                .and_then(|entry| entry.applied_search.as_ref());
            (
                previous.is_some_and(|(prev, _)| *prev == desired),
                previous.and_then(|(_, seq)| *seq),
            )
        };
        if already_applied {
            return state;
        }
        state.update(cx, |s, cx| {
            if let (Some(q), Some(background)) = (query, bg) {
                let ranges = find_match_ranges(rendered.as_str(), q);
                if !ranges.is_empty() {
                    let active = reveal_seq.map(|_| self.chats.search.occurrence());
                    let target = active.and_then(|index| ranges.get(index)).cloned();
                    let normal = search_highlight_bg(false, cx);
                    let _ = s.set_range_highlights(
                        ranges.into_iter().enumerate().map(|(i, range)| {
                            let color = if active.is_some_and(|index| i != index) {
                                normal
                            } else {
                                background
                            };
                            RangeHighlight::new(range, color)
                        }),
                        cx,
                    );
                    if let Some(target) = target
                        && reveal_seq != revealed_seq
                        && s.reveal_range(target, cx).is_ok()
                    {
                        revealed_seq = reveal_seq;
                    }
                    return;
                }
            }
            s.clear_range_highlights(cx);
        });
        if let Some(entry) = transcript.markdown.borrow_mut().entries.get_mut(&key) {
            entry.applied_search = Some((desired, revealed_seq));
        }
        state
    }
}

impl Transcript {
    fn markdown_state<V: 'static>(
        &self,
        row_index: usize,
        key: MarkdownKey,
        text: &str,
        format: MarkdownFormat,
        cx: &mut Context<V>,
    ) -> Entity<TextViewState> {
        let existing = self
            .markdown
            .borrow_mut()
            .entries
            .get_mut(&key)
            .map(|entry| {
                entry.row_index = row_index;
                // Animations redraw visible rows even when their source is unchanged.
                if entry.format == format && entry.raw.as_ref() == text {
                    return (entry.state.clone(), None);
                }
                entry.raw = text.to_owned().into();
                entry.format = format;
                entry.expected_source = format.prepare(&entry.raw);
                (entry.state.clone(), Some(entry.expected_source.clone()))
            });

        if let Some((state, source)) = existing {
            if let Some(source) = source {
                state.update(cx, |s, cx| s.set_text(&source, cx));
                let rendered = state.read(cx).rendered_text();
                if let Some(entry) = self.markdown.borrow_mut().entries.get_mut(&key) {
                    if entry.last_committed_source.as_ref() != rendered.source() {
                        entry.last_committed_source = rendered.source().to_owned().into();
                    }
                    entry.last_rendered_len = rendered.len();
                }
            }
            state
        } else {
            let raw = SharedString::from(text.to_owned());
            let expected_source = format.prepare(&raw);
            let state = cx.new(|cx| TextViewState::markdown(&expected_source, cx));
            let initial_rendered = state.read(cx).rendered_text();
            let initial_committed = SharedString::from(initial_rendered.source().to_owned());
            let initial_rendered_len = initial_rendered.len();
            let cache = Rc::clone(&self.markdown);
            let list = self.list.clone();
            let subscription = cx.observe(&state, move |_ws, state, cx| {
                let update = {
                    let Ok(mut guard) = cache.try_borrow_mut() else {
                        return;
                    };
                    let Some(entry) = guard.entries.get_mut(&key) else {
                        return;
                    };
                    let rendered = state.read(cx).rendered_text();
                    let source = rendered.source();
                    let rendered_len = rendered.len();
                    if entry.last_committed_source.as_ref() == source
                        && entry.last_rendered_len == rendered_len
                    {
                        None
                    } else {
                        entry.last_committed_source = SharedString::from(source.to_owned());
                        entry.last_rendered_len = rendered_len;
                        Some(entry.row_index)
                    }
                };
                if let Some(row_index) = update {
                    if row_index < list.item_count() {
                        list.remeasure_items(row_index..row_index + 1);
                    }
                    cx.notify();
                }
            });
            let mut guard = self.markdown.borrow_mut();
            guard.entries.insert(
                key,
                CachedMarkdown {
                    row_index,
                    state: state.clone(),
                    raw,
                    format,
                    expected_source,
                    last_committed_source: initial_committed,
                    last_rendered_len: initial_rendered_len,
                    applied_search: None,
                    _subscription: subscription,
                },
            );
            let row_keys = guard.row_keys.entry(row_index).or_default();
            if !row_keys.contains(&key) {
                row_keys.push(key);
            }
            state
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::ui) fn subscribed_message<V: 'static>(
        &self,
        index: usize,
        text: &str,
        user: bool,
        streaming: bool,
        remote: bool,
        transcript_width: f32,
        window: &Window,
        cx: &mut Context<V>,
    ) -> Div {
        let format = if streaming {
            MarkdownFormat::Streaming
        } else {
            MarkdownFormat::Message
        };
        let state = self.markdown_state(
            index,
            MarkdownKey {
                entry_index: index,
                slot: MarkdownSlot::Message,
            },
            text,
            format,
            cx,
        );
        let surfaces = Surfaces::for_mode(false, cx);
        let bubble = if user {
            user_message_column(user_message_bubble(&surfaces))
        } else {
            col().min_w_0().w_full().py_2()
        };
        bubble.child(
            div()
                .id(("acp-message", index))
                .role(Role::Document)
                .aria_label(text.to_owned())
                .aria_description(if user {
                    t("User message", "用户消息")
                } else {
                    t("Assistant reply", "助手回复")
                })
                .min_w_0()
                .child(appearance::markdown_accent(
                    message_view(
                        &state,
                        streaming,
                        user,
                        transcript_width,
                        &surfaces,
                        window,
                        cx,
                    )
                    .when(remote, |view| {
                        crate::ui::markdown_image::attach_remote_text_view(view, None)
                    }),
                    cx,
                )),
        )
    }
}

fn message_view(
    state: &Entity<TextViewState>,
    streaming: bool,
    user: bool,
    transcript_width: f32,
    surfaces: &Surfaces,
    window: &Window,
    cx: &App,
) -> TextView {
    let mut table = StyleRefinement::default().bg(surfaces.over);
    let mut head = crate::ui::appearance::markdown_table_head_style(cx);
    let mut cell = StyleRefinement::default();
    let mut view = TextView::new(state).min_w_0();
    if user {
        view = view.max_w_full();
    } else {
        let rem = window.rem_size();
        let padding = window.pixel_snap(CHAT_COLUMN_PADDING.to_pixels(rem)) * 2.;
        let available = px(transcript_width) - padding;
        let body_width = px(transcript_width.min(CHAT_COLUMN_MAX_WIDTH)) - padding;
        let outset = (available - body_width) / 2.;
        // Match the layout engine's per-edge rounding when measuring cell text.
        let cell_padding = window.pixel_snap(rem * 0.75);
        cell = cell.px(cell_padding);
        if outset > px(0.) {
            // Keep the selection hitbox as wide as the table and inset the prose.
            view = view.mx(-outset).px(outset);
            table = table.w_auto().mx(-outset).rounded(px(0.));
        }
        let rendered = state.read(cx).rendered_text();
        let min_column_width = rem * 4. + cell_padding * 2.;
        if table_needs_scroll(rendered.source(), available, min_column_width) {
            table.overflow.x = Some(Overflow::Scroll);
        } else if outset > px(0.) {
            // Every row shares one intrinsic track. The header sets its minimum
            // to the reading column, and longer cells can use the side margins.
            head = head.min_w(body_width);
            table = table
                .grid()
                .grid_cols_max_content(1)
                .justify_center()
                .bg(transparent_black())
                .border_0();
            // GPUI caps each cell at its column's measured width.
            cell = cell.w(available).bg(surfaces.over);
            cell.overflow.x = Some(Overflow::Clip);
            cell.overflow.y = Some(Overflow::Clip);
        }
    }
    view.markdown_extensions(crate::ui::math::extensions())
        .style(
            TextViewStyle::default()
                .code_block(
                    StyleRefinement::default()
                        .pl_3()
                        .pr_10()
                        .py_2p5()
                        .rounded(px(12.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .line_height(rems(1.55)),
                )
                .table(table)
                .table_cell(cell)
                .table_head(head),
        )
        .scrollable(false)
        .selectable(true)
        .stream_fade(streaming)
        .code_block_actions(|block, _, _| {
            Clipboard::new("copy-code")
                .value(block.code())
                .small()
                .tooltip(t("Copy code", "复制代码"))
                .accessibility_label(t("Copy code", "复制代码"))
        })
}

#[derive(Clone, PartialEq)]
struct AppliedSearchHighlight {
    rendered: RenderedText,
    query: String,
    background: Option<Hsla>,
    reveal_seq: Option<u64>,
}

fn search_highlight_bg(is_active_row: bool, cx: &App) -> Hsla {
    let dark = cx.theme().is_dark();
    let alpha = match (is_active_row, dark) {
        (true, true) => 0.48,
        (true, false) => 0.36,
        (false, true) => 0.24,
        (false, false) => 0.18,
    };
    cx.theme().ring.opacity(alpha)
}

fn find_match_ranges(haystack: &str, query: &regex::Regex) -> Vec<std::ops::Range<usize>> {
    query.find_iter(haystack).map(|hit| hit.range()).collect()
}

const ACTIVITY_CHEVRON_SIZE: Pixels = px(13.);

fn activity_progress(id: ElementId, open: bool, window: &mut Window, cx: &mut App) -> f32 {
    transition(
        (id, "reveal-progress"),
        if open { 1. } else { 0. },
        Transition::new(Duration::from_millis(240)).easing(Easing::EaseInOut),
        window,
        cx,
    )
}

fn activity_panel(
    id: ElementId,
    progress: f32,
    content: Div,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let measured = window.use_keyed_state((id, "height"), cx, |_, _| px(0.));
    let cap = (progress < 1.).then(|| *measured.read(cx) * progress);
    activity_content(content.opacity(0.65 + 0.35 * progress), cap, measured)
}

fn activity_content(content: Div, cap: Option<Pixels>, measured: Entity<Pixels>) -> Div {
    col()
        .min_w_0()
        .when_some(cap, |d, cap| d.max_h(cap).overflow_hidden())
        .on_children_prepainted(move |bounds, window, cx| {
            let height = bounds.first().map_or(px(0.), |b| b.size.height);
            if height != *measured.read(cx) {
                let measured = measured.clone();
                window.on_next_frame(move |_, cx| {
                    measured.update(cx, |value, cx| {
                        *value = height;
                        cx.notify();
                    });
                });
            }
        })
        .child(content.flex_shrink_0())
}

pub(super) fn activity_branch(content: impl IntoElement, last: bool, cx: &App) -> Div {
    let line = cx.theme().border;
    let spine_left = px(7.);
    let branch_width = px(13.);
    with_rounded_tree_connector(
        col()
            .relative()
            .min_w_0()
            .pl(spine_left + branch_width)
            .pb_0p5(),
        spine_left,
        px(14.),
        branch_width,
        px(10.),
        line,
        last,
    )
    .child(content)
}

fn activity_row() -> Div {
    row().w_full().min_w_0().h(px(28.)).gap_2().px_2().text_sm()
}

pub(super) fn single_line_title(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut after_break = false;
    for ch in text.chars() {
        if matches!(ch, '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}') || ch.is_control() {
            if !out.is_empty() {
                after_break = true;
            }
        } else if after_break && ch.is_whitespace() {
            continue;
        } else {
            if after_break {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
                after_break = false;
            }
            out.push(ch);
        }
    }
    out.trim_end().to_owned()
}

pub(super) fn activity_button(id: impl Into<ElementId>) -> Button {
    Button::new(id)
        .ghost()
        .focus_ring(false)
        .small()
        .w_full()
        .h(px(28.))
        .px_0()
        .rounded_md()
        .cursor_pointer()
}

fn activity_icon(icon: impl Into<Icon>, cx: &App) -> Icon {
    icon.into()
        .with_size(px(15.))
        .text_color(cx.theme().muted_foreground)
}

pub(super) fn activity_chevron(progress: f32, cx: &App) -> Icon {
    Icon::new(IconName::ChevronRight)
        .rotate(percentage(progress * 0.25))
        .with_size(ACTIVITY_CHEVRON_SIZE)
        .text_color(cx.theme().muted_foreground)
}

pub(super) fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        tf!("Elapsed {seconds}s", "用时 {seconds} 秒")
    } else if seconds < 3600 {
        tf!(
            "Elapsed {}m {:02}s",
            "用时 {} 分 {:02} 秒",
            seconds / 60,
            seconds % 60
        )
    } else {
        tf!(
            "Elapsed {}h {:02}m {:02}s",
            "用时 {} 小时 {:02} 分 {:02} 秒",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

pub(super) fn compact_elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        tf!("{seconds}s", "{seconds}秒")
    } else if seconds < 3600 {
        tf!("{}m {:02}s", "{}分{:02}秒", seconds / 60, seconds % 60)
    } else {
        tf!(
            "{}h {:02}m {:02}s",
            "{}小时{:02}分{:02}秒",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

fn patch_line(line: &str, cx: &App) -> Div {
    let (fg, bg) = if line.starts_with("+++")
        || line.starts_with("---")
        || line.starts_with("diff --git")
        || line.starts_with("index ")
    {
        (cx.theme().muted_foreground, cx.theme().secondary)
    } else if line.starts_with('+') {
        (
            Surfaces::new(cx).positive,
            Surfaces::new(cx).positive.opacity(0.12),
        )
    } else if line.starts_with('-') {
        (
            Surfaces::new(cx).negative,
            Surfaces::new(cx).negative.opacity(0.12),
        )
    } else if line.starts_with("@@") {
        (cx.theme().ring, cx.theme().ring.opacity(0.12))
    } else {
        (cx.theme().foreground, transparent_black())
    };
    div()
        .h(px(20.))
        .px_3()
        .whitespace_nowrap()
        .overflow_hidden()
        .text_color(fg)
        .bg(bg)
        .child(line.to_owned())
}

fn formatted(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{value:#}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ToolResult {
    Text(&'static str, String),
    Diff(String, String, usize, usize),
}
impl ToolResult {
    fn from_content(item: ToolCallContent) -> Option<Self> {
        Some(match item {
            ToolCallContent::Content(block) => {
                Self::Text(t("Output", "输出"), content(block.content))
            }
            ToolCallContent::Diff(diff) => {
                let text_diff = similar::TextDiff::configure()
                    .timeout(std::time::Duration::from_millis(100))
                    .diff_lines(diff.old_text.as_deref().unwrap_or(""), &diff.new_text);
                let mut added = 0usize;
                let mut removed = 0usize;
                for change in text_diff.iter_all_changes() {
                    match change.tag() {
                        similar::ChangeTag::Insert => added += 1,
                        similar::ChangeTag::Delete => removed += 1,
                        similar::ChangeTag::Equal => {}
                    }
                }
                let patch = text_diff.unified_diff().to_string();
                Self::Diff(diff.path.display().to_string(), patch, added, removed)
            }
            ToolCallContent::Terminal(terminal) => {
                Self::Text(t("Terminal", "终端"), terminal.terminal_id.0.to_string())
            }
            ToolCallContent::Session(s) => {
                Self::Text(t("Linked session", "关联会话"), s.session_id.0.to_string())
            }
            _ => return None,
        })
    }
}

fn diff_line_counts(old: &str, new: &str) -> (usize, usize) {
    let diff = similar::TextDiff::configure()
        .timeout(std::time::Duration::from_millis(50))
        .diff_lines(old, new);
    let mut added = 0usize;
    let mut removed = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => removed += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    (added, removed)
}

fn unified_diff_line_counts(text: &str) -> Option<(usize, usize)> {
    let has_hunk = text
        .lines()
        .any(|line| line.starts_with("@@ ") || line == "@@");
    let has_header = text
        .lines()
        .any(|line| line.starts_with("--- ") || line.starts_with("diff --git "));
    if !has_hunk && !has_header {
        return None;
    }
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut in_hunk = !has_hunk;
    for line in text.lines() {
        if line.starts_with("@@ ") || line == "@@" {
            in_hunk = true;
            continue;
        }
        if line.starts_with("diff --git ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("index ")
        {
            if has_hunk {
                in_hunk = false;
            }
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    (added > 0 || removed > 0).then_some((added, removed))
}

fn parse_summary_line_counts(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut found = false;
    while i < bytes.len() {
        if bytes[i] == b'(' && i + 4 < bytes.len() && (bytes[i + 1] == b'+' || bytes[i + 1] == b'-')
        {
            let first_sign = bytes[i + 1];
            let mut j = i + 2;
            let num1_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > num1_start && j + 2 < bytes.len() && bytes[j] == b'/' {
                let second_sign = bytes[j + 1];
                if (first_sign == b'+' && second_sign == b'-')
                    || (first_sign == b'-' && second_sign == b'+')
                {
                    let mut k = j + 2;
                    let num2_start = k;
                    while k < bytes.len() && bytes[k].is_ascii_digit() {
                        k += 1;
                    }
                    if k > num2_start
                        && k < bytes.len()
                        && (bytes[k] == b')' || bytes[k] == b' ')
                        && let (Ok(n1), Ok(n2)) = (
                            text[num1_start..j].parse::<usize>(),
                            text[num2_start..k].parse::<usize>(),
                        )
                    {
                        if first_sign == b'+' {
                            added += n1;
                            removed += n2;
                        } else {
                            removed += n1;
                            added += n2;
                        }
                        found = true;
                        i = k + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    (found && (added > 0 || removed > 0)).then_some((added, removed))
}

fn edit_pair_from_object(obj: &serde_json::Map<String, Value>) -> Option<(&str, &str)> {
    const PAIRS: &[(&str, &str)] = &[
        ("Target", "Replacement"),
        ("target", "replacement"),
        ("old_string", "new_string"),
        ("oldString", "newString"),
        ("old_text", "new_text"),
        ("oldText", "newText"),
        ("TargetContent", "ReplacementContent"),
    ];
    for &(old_key, new_key) in PAIRS {
        if let (Some(old), Some(new)) = (
            obj.get(old_key).and_then(Value::as_str),
            obj.get(new_key).and_then(Value::as_str),
        ) {
            return Some((old, new));
        }
    }
    None
}

fn raw_input_edit_stats(input: &Value) -> Option<(usize, usize)> {
    let obj = input.as_object()?;
    if let Some(edits) = obj
        .get("Edits")
        .or_else(|| obj.get("edits"))
        .or_else(|| obj.get("ReplacementChunks"))
        .and_then(Value::as_array)
    {
        let mut added = 0usize;
        let mut removed = 0usize;
        let mut matched = false;
        for edit in edits {
            if let Some(edit_obj) = edit.as_object()
                && let Some((old, new)) = edit_pair_from_object(edit_obj)
            {
                let (a, r) = diff_line_counts(old, new);
                added += a;
                removed += r;
                matched = true;
            }
        }
        if matched {
            return (added > 0 || removed > 0).then_some((added, removed));
        }
    }
    if let Some((old, new)) = edit_pair_from_object(obj) {
        let (added, removed) = diff_line_counts(old, new);
        return (added > 0 || removed > 0).then_some((added, removed));
    }
    if let Some(content) = obj
        .get("Content")
        .or_else(|| obj.get("content"))
        .or_else(|| obj.get("CodeContent"))
        .and_then(Value::as_str)
    {
        let added = content.lines().count();
        return (added > 0).then_some((added, 0));
    }
    None
}

fn compute_tool_edit_stats(tool: &Tool) -> Option<(usize, usize)> {
    if tool.status == ToolCallStatus::Failed {
        return None;
    }
    let mut has_diff = false;
    let mut added = 0usize;
    let mut removed = 0usize;
    for item in &tool.content {
        if let ToolResult::Diff(_, _, a, r) = item {
            has_diff = true;
            added += *a;
            removed += *r;
        }
    }
    if has_diff {
        return (added > 0 || removed > 0).then_some((added, removed));
    }
    if tool.kind != ToolKind::Edit {
        return None;
    }
    let mut diff_added = 0usize;
    let mut diff_removed = 0usize;
    for item in &tool.content {
        if let ToolResult::Text(_, text) = item
            && let Some((a, r)) = unified_diff_line_counts(text)
        {
            diff_added += a;
            diff_removed += r;
        }
    }
    if diff_added > 0 || diff_removed > 0 {
        return Some((diff_added, diff_removed));
    }
    for item in &tool.content {
        if let ToolResult::Text(_, text) = item
            && let Some(stats) = parse_summary_line_counts(text)
        {
            return Some(stats);
        }
    }
    if let Some(output) = tool.output.as_ref().and_then(Value::as_str)
        && let Some(stats) = parse_summary_line_counts(output)
    {
        return Some(stats);
    }
    if tool.status == ToolCallStatus::Completed
        && let Some(input) = &tool.input
    {
        return raw_input_edit_stats(input);
    }
    None
}

fn tool_result_title(label: &str) -> &str {
    match label {
        "输出" | "Output" => t("Output", "输出"),
        "终端" | "Terminal" => t("Terminal", "终端"),
        "关联会话" | "Linked session" | "Session" => t("Linked session", "关联会话"),
        other => other,
    }
}

fn tool_details(id: &ToolCallId, tool: &Tool, cx: &App) -> impl IntoElement + use<> {
    let mut body = col().min_w_0().gap_1p5().px_2().py_1();
    let section = |key: (&'static str, usize), title: &str, text: String| {
        col()
            .id(key)
            .min_w_0()
            .gap_1()
            .child(hint(title.to_owned(), cx).font_weight(FontWeight::SEMIBOLD))
            .child(label(key, text).text_sm())
    };
    if let Some(input) = &tool.input {
        body = body.child(section(
            ("input", 0),
            t("Arguments", "参数"),
            formatted(input),
        ));
    }
    if !tool.locations.is_empty() {
        body = body.child(section(
            ("locations", 0),
            t("File locations", "文件位置"),
            tool.locations.join("\n"),
        ));
    }
    for (i, item) in tool.content.iter().enumerate() {
        body = body.child(match item {
            ToolResult::Text(title, text) => {
                section(("content", i), tool_result_title(title), text.clone())
            }
            ToolResult::Diff(path, patch, ..) => col()
                .id(("diff", i))
                .min_w_0()
                .gap_1()
                .child(hint(tf!("File diff · {path}", "文件差异 · {path}"), cx))
                .child(
                    col()
                        .id((SharedString::from(format!("patch-{}", id.0)), i))
                        .role(Role::Document)
                        .aria_label(patch.clone())
                        .font_family(mono_font(cx))
                        .text_sm()
                        .children(patch.lines().map(|line| patch_line(line, cx))),
                ),
        });
    }
    if tool.content.is_empty()
        && let Some(output) = &tool.output
    {
        body = body.child(section(
            ("output", 0),
            t("Output", "输出"),
            formatted(output),
        ));
    }
    let surfaces = Surfaces::new(cx);
    div()
        .my_1p5()
        .ml(px(31.))
        .mr_2()
        // The inner scroller handles the wheel first, then this wrapper keeps
        // the same event from scrolling the transcript, including at the edges.
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(
            scroll_edges::VerticalScroll::new(
                body.id(SharedString::from(format!("tool-details-{}", id.0))),
            )
            .max_h(px(280.))
            .rounded_md()
            .bg(surfaces.card),
        )
}

fn is_turn_first_agent_message(entries: &[Entry], index: usize) -> bool {
    if !matches!(
        entries.get(index),
        Some(Entry::Message(RoleInChat::Agent, _, text, _)) if !text.trim().is_empty()
    ) {
        return false;
    }
    for entry in entries[..index].iter().rev() {
        match entry {
            Entry::Message(RoleInChat::User, ..) => return true,
            Entry::Message(RoleInChat::Agent, _, text, _) if !text.trim().is_empty() => {
                return false;
            }
            _ => {}
        }
    }
    true
}

fn is_turn_last_row(entries: &[Entry], row_end: usize) -> bool {
    if row_end == 0 || row_end > entries.len() {
        return false;
    }
    for entry in &entries[row_end..] {
        match entry {
            Entry::Message(RoleInChat::User, ..) => return true,
            Entry::Message(RoleInChat::Agent, _, text, _) if text.trim().is_empty() => {}
            _ => return false,
        }
    }
    true
}

pub(super) fn is_latest_turn_tail(entries: &[Entry], row_end: usize) -> bool {
    is_turn_last_row(entries, row_end)
        && !entries
            .get(row_end..)
            .unwrap_or(&[])
            .iter()
            .any(|entry| matches!(entry, Entry::Message(RoleInChat::User, ..)))
}

fn turn_prompt_index(entries: &[Entry], row_end: usize) -> Option<usize> {
    let end = row_end.min(entries.len());
    entries[..end]
        .iter()
        .rposition(|entry| matches!(entry, Entry::Message(RoleInChat::User, ..)))
}

fn turn_timing(chat: &Chat, row_end: usize) -> Option<&MessageDetails> {
    let end = row_end.min(chat.entries.len());
    let prompt_index = turn_prompt_index(&chat.entries, end);
    let start = prompt_index.map_or(0, |index| index + 1);
    chat.entries[start..end]
        .iter()
        .rev()
        .find_map(|entry| match entry {
            Entry::Message(RoleInChat::Agent, _, _, Some(details))
                if details.elapsed.is_some() || details.ended_at.is_some() =>
            {
                Some(details)
            }
            _ => None,
        })
        .or_else(|| prompt_index.and_then(|index| chat.turn_timings.get(&index)))
}

pub(super) fn turn_timing_key(entries: &[Entry], prompt_index: usize) -> Option<String> {
    if !matches!(
        entries.get(prompt_index),
        Some(Entry::Message(RoleInChat::User, ..))
    ) {
        return None;
    }
    let mut occurrences: HashMap<[u8; 32], usize> = HashMap::new();
    let mut target = None;
    for (index, entry) in entries[..=prompt_index].iter().enumerate() {
        if let Entry::Message(RoleInChat::User, _, text, _) = entry {
            let key = user_image_key(text, &mut occurrences);
            if index == prompt_index {
                target = Some(format!("turn:{key}"));
            }
        }
    }
    target
}

fn turn_average_tokens_per_sec(
    entries: &[Entry],
    row_end: usize,
    timing: Option<&MessageDetails>,
) -> Option<f32> {
    if let Some(rate) = timing.and_then(|t| t.avg_tokens_per_sec)
        && rate.is_finite()
        && rate >= 1.0
    {
        return Some(rate);
    }
    let elapsed = timing.and_then(|t| t.elapsed)?;
    let elapsed_secs = elapsed.as_secs_f64();
    if elapsed_secs <= 0.0 {
        return None;
    }
    let end = row_end.min(entries.len());
    let start = turn_prompt_index(entries, end).map_or(0, |user_index| user_index + 1);
    let mut est_tokens = 0.0_f64;
    for entry in &entries[start..end] {
        match entry {
            Entry::Tools { .. } => return None,
            Entry::Message(RoleInChat::Agent, _, text, _)
            | Entry::Thought { text, .. } => {
                est_tokens += super::token_speed::estimate_chunk_tokens(text);
            }
            _ => {}
        }
    }
    if est_tokens < 1.0 {
        return None;
    }
    let rate = (est_tokens / elapsed_secs.max(0.25)) as f32;
    (rate.is_finite() && rate >= 1.0).then_some(rate)
}

fn turn_interrupted(entries: &[Entry], tools: &HashMap<ToolCallId, Tool>, row_end: usize) -> bool {
    let end = row_end.min(entries.len());
    let start = turn_prompt_index(entries, end).map_or(0, |user_index| user_index + 1);
    let slice = &entries[start..end];
    if super::replies::last_agent_reply(slice)
        .and_then(yi_session::network_interruption)
        .is_some()
    {
        return true;
    }
    slice.iter().any(|entry| match entry {
        Entry::Tools { ids } => ids
            .iter()
            .any(|id| tools.get(id).is_some_and(|tool| tool.interrupted.is_some())),
        _ => false,
    })
}

fn turn_agent_parts(entries: &[Entry], row_end: usize) -> impl Iterator<Item = &str> {
    let end = row_end.min(entries.len());
    let start = turn_prompt_index(entries, end).map_or(0, |user_index| user_index + 1);
    entries[start..end]
        .iter()
        .filter_map(|entry| match entry {
            Entry::Message(RoleInChat::Agent, _, text, _) => Some(text.trim()),
            _ => None,
        })
        .filter(|text| !text.is_empty())
}

fn turn_agent_text(entries: &[Entry], row_end: usize) -> String {
    turn_agent_parts(entries, row_end)
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn render_steer_status(
    anchor_index: usize,
    steer: SteerStatus,
    surfaces: &Surfaces,
    cx: &App,
) -> Stateful<Div> {
    let (icon, text_color): (AnyElement, Hsla) = match steer {
        SteerStatus::Pending => (
            effects::running_icon(px(12.), cx.theme().ring),
            surfaces.sub,
        ),
        SteerStatus::Confirmed => (
            Icon::new(gpui::assets::IconName::CornerDownLeft)
                .with_size(px(12.))
                .text_color(cx.theme().ring.opacity(0.85))
                .into_any_element(),
            surfaces.sub,
        ),
        SteerStatus::Unconfirmed => (
            Icon::new(gpui::assets::IconName::CircleAlert)
                .with_size(px(12.))
                .text_color(surfaces.warning)
                .into_any_element(),
            surfaces.warning,
        ),
    };
    let text = steer.label();
    let tip = steer.tooltip();
    row()
        .id(("steer-status", anchor_index))
        .items_center()
        .gap_1()
        .text_size(rems(0.75))
        .text_color(text_color)
        .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
        .child(icon)
        .child(label(("steer-status-label", anchor_index), text))
}

fn render_thinking_footer(chat: &Chat, turn: &ActiveTurn, cx: &App) -> Stateful<Div> {
    let surfaces = Surfaces::new(cx);
    let elapsed = compact_elapsed_label(turn.started_at.elapsed());
    let speed = super::token_speed::format_tokens_per_sec(chat.live_tokens_per_sec(Instant::now()));
    row()
        .id("chat-thinking")
        .h(MESSAGE_FOOTER_HEIGHT)
        .items_center()
        .gap_2()
        .text_sm()
        .child(
            row()
                .w(px(15.))
                .justify_center()
                .flex_shrink_0()
                .child(loading_bars(cx.theme().ring, 0.5)),
        )
        .child(
            row()
                .items_center()
                .gap_1p5()
                .child(effects::breathe(
                    div().child(
                        label("chat-thinking-label", chat.turn_status(turn))
                            .text_color(surfaces.sub),
                    ),
                    "chat-thinking-breathe",
                    0.6,
                ))
                .child(div().text_color(surfaces.mut_fg.opacity(0.65)).child("·"))
                .child(
                    label("chat-thinking-elapsed", elapsed)
                        .text_color(surfaces.mut_fg.opacity(0.85)),
                )
                .when_some(speed, |d, rate| {
                    d.child(div().text_color(surfaces.mut_fg.opacity(0.65)).child("·"))
                        .child(
                            label("chat-thinking-speed", rate)
                                .text_color(surfaces.mut_fg.opacity(0.85)),
                        )
                }),
        )
}

pub(super) fn user_image_key(text: &str, occurrences: &mut HashMap<[u8; 32], usize>) -> String {
    let digest = Sha256::digest(text.trim().as_bytes());
    let count = occurrences.entry(digest.into()).or_default();
    *count += 1;
    format!("{digest:x}:{count}")
}

fn format_replayed_user_prompt(body: &mut String) {
    let stripped = yi_engine::cli::user_text(body);
    if let Some((header, text)) = stripped
        .strip_prefix("[yi-code 群聊]\n群名：")
        .and_then(|s| s.split_once("\n[/yi-code 群聊]\n\n"))
        && let Some((name, _)) = header.lines().next().and_then(|s| s.rsplit_once(" ("))
        && let Some(sender) = header
            .lines()
            .last()
            .and_then(|s| s.strip_prefix("本轮发言人："))
    {
        *body = tf!(
            "[Group · {name}] {sender}: {text}",
            "[群聊 · {name}] {sender}：{text}"
        );
        return;
    }
    if let Some(prompt) = stripped.strip_prefix(REGENERATE_PROMPT_PREFIX) {
        *body = format!("{REGENERATE_DISPLAY_PREFIX}{prompt}");
        return;
    }
    if stripped.len() != body.len() {
        *body = stripped.to_owned();
    }
}

pub(super) fn format_chat_markdown(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\n') && !text.contains('\r') {
        return delimit_bare_urls(text);
    }

    let normalized_nl = if text.contains('\r') {
        std::borrow::Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    let trailing_newline = normalized_nl.ends_with('\n');
    let raw_lines: Vec<&str> = normalized_nl.split('\n').collect();
    let count = if trailing_newline {
        raw_lines.len().saturating_sub(1)
    } else {
        raw_lines.len()
    };
    let lines = &raw_lines[..count];

    let in_raw_block = raw_block_mask(lines);

    // Preserve explicit single line breaks inside chat prose as Markdown hard breaks,
    // and delimit bare URLs before adjacent non-ASCII text so GFM autolinks don't over-consume.
    let mut changed = matches!(normalized_nl, std::borrow::Cow::Owned(_));
    let mut out = String::with_capacity(text.len() + count * 2);
    for i in 0..count {
        let cur = lines[i];
        if !in_raw_block[i] && !is_link_ref_def(cur) {
            match delimit_bare_urls_in_line(cur, is_table_line(cur)) {
                std::borrow::Cow::Borrowed(s) => out.push_str(s),
                std::borrow::Cow::Owned(s) => {
                    out.push_str(&s);
                    changed = true;
                }
            }
        } else {
            out.push_str(cur);
        }
        if i + 1 < count {
            let next = lines[i + 1];
            if !in_raw_block[i] && !in_raw_block[i + 1] && should_insert_hard_break(cur, next) {
                out.push_str("  ");
                changed = true;
            }
            out.push('\n');
        }
    }
    if trailing_newline {
        out.push('\n');
    }

    if changed {
        std::borrow::Cow::Owned(out)
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Wrap bare `http://`, `https://`, and `www.` URLs when followed by non-ASCII
/// characters without intervening whitespace so GFM autolink literals do not
/// swallow trailing CJK punctuation or prose into the link target.
pub(super) fn delimit_bare_urls(text: &str) -> std::borrow::Cow<'_, str> {
    if text.is_ascii() || !has_url_marker(text) {
        return std::borrow::Cow::Borrowed(text);
    }
    if !text.contains('\n') && !text.contains('\r') {
        if is_link_ref_def(text) {
            return std::borrow::Cow::Borrowed(text);
        }
        return delimit_bare_urls_in_line(text, is_table_line(text));
    }

    let mut fence: Option<(u8, usize)> = None;
    let mut in_math = false;
    let mut out: Option<String> = None;
    let mut copied_up_to = 0usize;
    let mut pos = 0usize;

    while pos < text.len() {
        let line_end = text[pos..]
            .find('\n')
            .map(|rel| pos + rel)
            .unwrap_or(text.len());
        let content_end = if line_end > pos && text.as_bytes()[line_end - 1] == b'\r' {
            line_end - 1
        } else {
            line_end
        };
        let line = &text[pos..content_end];

        let is_raw = if let Some((ch, min_len)) = fence {
            if is_fence_closer(line, ch, min_len) {
                fence = None;
            }
            true
        } else if in_math {
            if line.trim() == "$$" {
                in_math = false;
            }
            true
        } else if let Some(opened) = fence_opener(line) {
            fence = Some(opened);
            true
        } else if line.trim() == "$$" {
            in_math = true;
            true
        } else {
            false
        };

        if !is_raw
            && !is_link_ref_def(line)
            && let std::borrow::Cow::Owned(rewritten) =
                delimit_bare_urls_in_line(line, is_table_line(line))
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len() + 16));
            buf.push_str(&text[copied_up_to..pos]);
            buf.push_str(&rewritten);
            copied_up_to = content_end;
        }

        pos = if line_end < text.len() {
            line_end + 1
        } else {
            text.len()
        };
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[copied_up_to..]);
            std::borrow::Cow::Owned(buf)
        }
        None => std::borrow::Cow::Borrowed(text),
    }
}

fn raw_block_mask(lines: &[&str]) -> Vec<bool> {
    // Track fenced code blocks & display-math blocks per line so their content stays raw.
    let mut in_raw_block = vec![false; lines.len()];
    let mut fence: Option<(u8, usize)> = None;
    let mut in_math = false;
    for (i, &line) in lines.iter().enumerate() {
        if let Some((ch, min_len)) = fence {
            in_raw_block[i] = true;
            if is_fence_closer(line, ch, min_len) {
                fence = None;
            }
            continue;
        }
        if in_math {
            in_raw_block[i] = true;
            if line.trim() == "$$" {
                in_math = false;
            }
            continue;
        }
        if let Some(opened) = fence_opener(line) {
            in_raw_block[i] = true;
            fence = Some(opened);
        } else if line.trim() == "$$" {
            in_raw_block[i] = true;
            in_math = true;
        }
    }
    in_raw_block
}

#[derive(Clone, Copy)]
enum BareUrlKind {
    Protocol { prefix_len: usize },
    Www,
}

fn has_url_marker(text: &str) -> bool {
    if text.contains("://") {
        return true;
    }
    text.as_bytes().windows(4).any(|w| {
        w[3] == b'.'
            && w[0].eq_ignore_ascii_case(&b'w')
            && w[1].eq_ignore_ascii_case(&b'w')
            && w[2].eq_ignore_ascii_case(&b'w')
    })
}

fn delimit_bare_urls_in_line(line: &str, in_table: bool) -> std::borrow::Cow<'_, str> {
    if line.is_ascii() || !has_url_marker(line) {
        return std::borrow::Cow::Borrowed(line);
    }

    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut out: Option<String> = None;
    let mut copied_up_to = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() => {
                i += 2;
                continue;
            }
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                if let Some(close_end) = find_closing_backticks(bytes, i + ticks, ticks) {
                    i = close_end;
                } else {
                    i += ticks;
                }
                continue;
            }
            b'$' => {
                if let Some(close_end) = find_inline_math_end(line, i) {
                    i = close_end;
                } else {
                    i += 1;
                }
                continue;
            }
            b'<' => {
                if let Some(close_end) = find_angle_construct_end(bytes, i) {
                    i = close_end;
                } else {
                    i += 1;
                }
                continue;
            }
            b'[' => {
                if let Some(close_end) = find_markdown_link_end(bytes, i) {
                    i = close_end;
                } else {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }

        if let Some(kind) = match_bare_url_prefix(bytes, i) {
            let mut ascii_end = i;
            while ascii_end < bytes.len() && is_bare_url_ascii_byte(bytes[ascii_end], in_table) {
                ascii_end += 1;
            }
            let trimmed = trim_bare_url_tail(&line[i..ascii_end]);
            let url_end = i + trimmed.len();
            let valid = match kind {
                BareUrlKind::Protocol { prefix_len } => {
                    is_valid_bare_protocol_url(trimmed, prefix_len)
                }
                BareUrlKind::Www => is_valid_bare_www_url(trimmed),
            };
            if valid {
                if gfm_tail_has_non_ascii(&line[url_end..], in_table) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(line.len() + 8));
                    buf.push_str(&line[copied_up_to..i]);
                    match kind {
                        BareUrlKind::Protocol { .. } => {
                            buf.push('<');
                            buf.push_str(trimmed);
                            buf.push('>');
                        }
                        BareUrlKind::Www => {
                            buf.push('[');
                            for ch in trimmed.chars() {
                                if matches!(ch, '[' | ']') {
                                    buf.push('\\');
                                }
                                buf.push(ch);
                            }
                            buf.push_str("](<http://");
                            buf.push_str(trimmed);
                            buf.push_str(">)");
                        }
                    }
                    copied_up_to = url_end;
                    i = url_end;
                } else {
                    i = ascii_end.max(i + 1);
                }
                continue;
            }
        }

        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&line[copied_up_to..]);
            std::borrow::Cow::Owned(buf)
        }
        None => std::borrow::Cow::Borrowed(line),
    }
}

fn find_closing_backticks(bytes: &[u8], mut i: usize, ticks: usize) -> Option<usize> {
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if run == ticks {
                return Some(i + run);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn find_inline_math_end(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    if bytes.get(start + 1) == Some(&b'$') {
        let mut j = start + 2;
        while j + 1 < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == b'$' && bytes[j + 1] == b'$' {
                return (j > start + 2).then_some(j + 2);
            }
            j += 1;
        }
        return None;
    }
    let first_inner = line.get(start + 1..)?.chars().next()?;
    if first_inner.is_whitespace() {
        return None;
    }
    let mut j = start + 1;
    while j < bytes.len() {
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] == b'$' {
            let body = &line[start + 1..j];
            if !body.is_empty()
                && body.trim() == body
                && !bytes.get(j + 1).is_some_and(u8::is_ascii_digit)
            {
                return Some(j + 1);
            }
            return None;
        }
        j += 1;
    }
    None
}

fn find_angle_construct_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let rest = &bytes[start..];
    if rest.starts_with(b"<!--") {
        let end = rest[4..].windows(3).position(|w| w == b"-->")?;
        return Some(start + 4 + end + 3);
    }
    if rest.starts_with(b"<?") {
        let end = rest[2..].windows(2).position(|w| w == b"?>")?;
        return Some(start + 2 + end + 2);
    }

    // CommonMark autolink `<scheme:...>` or `<email@domain>`: no whitespace or `<` before `>`.
    if let Some(gt) = rest[1..].iter().position(|&b| b == b'>') {
        let inner = &rest[1..1 + gt];
        let is_autolink_chars = !inner.is_empty()
            && inner
                .iter()
                .all(|&b| !matches!(b, 0x00..=0x20 | b'<' | 0x7F));
        if is_autolink_chars {
            let has_scheme = inner.iter().position(|&b| b == b':').is_some_and(|colon| {
                (2..=32).contains(&colon)
                    && inner[0].is_ascii_alphabetic()
                    && inner[1..colon]
                        .iter()
                        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            });
            let has_email = inner.contains(&b'@');
            if has_scheme || has_email {
                return Some(start + 1 + gt + 1);
            }
        }
    }

    // HTML tag `<tag ...>`, `</tag>`, or declaration `<!...>`.
    let mut name_start = start + 1;
    let is_decl = bytes.get(name_start) == Some(&b'!');
    if bytes.get(name_start) == Some(&b'/') || is_decl {
        name_start += 1;
    }
    if !bytes.get(name_start).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let mut j = name_start + 1;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
        j += 1;
    }
    if !matches!(bytes.get(j), Some(b'>' | b'/' | b' ' | b'\t')) {
        return None;
    }
    let mut quote: Option<u8> = None;
    while j < bytes.len() {
        let b = bytes[j];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if matches!(b, b'"' | b'\'') {
            quote = Some(b);
        } else if b == b'>' {
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

fn find_markdown_link_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut j = start + 1;
    let mut depth = 1usize;
    while j < bytes.len() && depth > 0 {
        match bytes[j] {
            b'\\' if j + 1 < bytes.len() && bytes[j + 1].is_ascii_punctuation() => {
                j += 2;
            }
            b'`' => {
                let ticks = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                if let Some(close_end) = find_closing_backticks(bytes, j + ticks, ticks) {
                    j = close_end;
                } else {
                    j += ticks;
                }
            }
            b'<' => {
                if let Some(close_end) = find_angle_construct_end(bytes, j) {
                    j = close_end;
                } else {
                    j += 1;
                }
            }
            b'[' => {
                depth += 1;
                j += 1;
            }
            b']' => {
                depth -= 1;
                j += 1;
            }
            _ => j += 1,
        }
    }
    if depth != 0 {
        return None;
    }

    match bytes.get(j) {
        Some(&b'(') => {
            let mut k = j + 1;
            let mut paren_depth = 1usize;
            let mut quote: Option<u8> = None;
            while k < bytes.len() && paren_depth > 0 {
                let b = bytes[k];
                if b == b'\\' && k + 1 < bytes.len() && bytes[k + 1].is_ascii_punctuation() {
                    k += 2;
                    continue;
                }
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                    k += 1;
                    continue;
                }
                match b {
                    b'"' | b'\'' => {
                        quote = Some(b);
                        k += 1;
                    }
                    b'<' => {
                        if let Some(rel_gt) = bytes[k + 1..].iter().position(|&c| c == b'>') {
                            k += 1 + rel_gt + 1;
                        } else {
                            k += 1;
                        }
                    }
                    b'(' => {
                        paren_depth += 1;
                        k += 1;
                    }
                    b')' => {
                        paren_depth -= 1;
                        k += 1;
                    }
                    _ => k += 1,
                }
            }
            (paren_depth == 0).then_some(k)
        }
        Some(&b'[') => {
            let mut k = j + 1;
            while k < bytes.len() {
                if bytes[k] == b'\\' && k + 1 < bytes.len() && bytes[k + 1].is_ascii_punctuation() {
                    k += 2;
                    continue;
                }
                if bytes[k] == b'[' {
                    return None;
                }
                if bytes[k] == b']' {
                    return Some(k + 1);
                }
                k += 1;
            }
            None
        }
        _ => None,
    }
}

fn match_bare_url_prefix(bytes: &[u8], start: usize) -> Option<BareUrlKind> {
    let prev = start.checked_sub(1).map(|p| bytes[p]);
    let rest = &bytes[start..];

    if rest.len() >= 8
        && rest[..8].eq_ignore_ascii_case(b"https://")
        && !prev.is_some_and(|b| b.is_ascii_alphabetic())
    {
        return Some(BareUrlKind::Protocol { prefix_len: 8 });
    }
    if rest.len() >= 7
        && rest[..7].eq_ignore_ascii_case(b"http://")
        && !prev.is_some_and(|b| b.is_ascii_alphabetic())
    {
        return Some(BareUrlKind::Protocol { prefix_len: 7 });
    }
    if rest.len() >= 4
        && rest[..4].eq_ignore_ascii_case(b"www.")
        && matches!(
            prev,
            None | Some(b'\t' | b'\n' | b' ' | b'(' | b'*' | b'_' | b'[' | b']' | b'~')
        )
    {
        return Some(BareUrlKind::Www);
    }
    None
}

fn is_bare_url_ascii_byte(b: u8, in_table: bool) -> bool {
    (0x21..=0x7E).contains(&b)
        && !matches!(b, b'<' | b'>' | b'"' | b'`' | b'\\')
        && (!in_table || b != b'|')
}

fn trim_bare_url_tail(mut url: &str) -> &str {
    loop {
        let before = url.len();
        let bytes = url.as_bytes();
        if let Some(&last) = bytes.last() {
            match last {
                b'!' | b'"' | b'\'' | b'*' | b',' | b'.' | b':' | b';' | b'?' | b'_' | b'~' => {
                    if last == b';'
                        && let Some(amp) = url.rfind('&')
                        && amp + 1 < url.len() - 1
                        && url[amp + 1..url.len() - 1]
                            .bytes()
                            .all(|b| b.is_ascii_alphabetic())
                    {
                        url = &url[..amp];
                    } else {
                        url = &url[..url.len() - 1];
                    }
                }
                b')' => {
                    let opens = bytes.iter().filter(|&&b| b == b'(').count();
                    let closes = bytes.iter().filter(|&&b| b == b')').count();
                    if closes > opens {
                        url = &url[..url.len() - 1];
                    }
                }
                b']' => {
                    let opens = bytes.iter().filter(|&&b| b == b'[').count();
                    let closes = bytes.iter().filter(|&&b| b == b']').count();
                    if closes > opens {
                        url = &url[..url.len() - 1];
                    }
                }
                _ => {}
            }
        }
        if url.len() == before {
            break;
        }
    }
    url
}

fn is_valid_bare_protocol_url(url: &str, prefix_len: usize) -> bool {
    let Some(after) = url.get(prefix_len..) else {
        return false;
    };
    if !after
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'[')
    {
        return false;
    }
    url::Url::parse(url).ok().is_some_and(|parsed| {
        matches!(parsed.scheme(), "http" | "https") && parsed.host().is_some()
    })
}

fn is_valid_bare_www_url(url: &str) -> bool {
    let Some(after) = url.get(4..) else {
        return false;
    };
    if !after
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
    {
        return false;
    }
    let host_part = after.split(['/', '?', '#']).next().unwrap_or(after);
    if !host_part.contains('.') {
        return false;
    }
    let candidate = format!("http://{url}");
    url::Url::parse(&candidate)
        .ok()
        .is_some_and(|parsed| parsed.host().is_some())
}

fn gfm_tail_has_non_ascii(tail: &str, in_table: bool) -> bool {
    for ch in tail.chars() {
        if ch.is_whitespace() || ch == '<' || (in_table && ch == '|') {
            return false;
        }
        if !ch.is_ascii() {
            return true;
        }
    }
    false
}

fn fence_opener(line: &str) -> Option<(u8, usize)> {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take_while(|&&b| b == b' ').count();
    if indent > 3 || indent >= bytes.len() {
        return None;
    }
    let ch = bytes[indent];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = bytes[indent..].iter().take_while(|&&b| b == ch).count();
    if count < 3 {
        return None;
    }
    if ch == b'`' && bytes[indent + count..].contains(&b'`') {
        return None;
    }
    Some((ch, count))
}

fn is_fence_closer(line: &str, ch: u8, min_len: usize) -> bool {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take_while(|&&b| b == b' ').count();
    if indent > 3 || indent >= bytes.len() || bytes[indent] != ch {
        return false;
    }
    let count = bytes[indent..].iter().take_while(|&&b| b == ch).count();
    count >= min_len
        && bytes[indent + count..]
            .iter()
            .all(|&b| b == b' ' || b == b'\t')
}

fn standard_ordered_item(line: &str) -> Option<u64> {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take_while(|&&b| b == b' ').count();
    if indent > 3 || indent >= bytes.len() {
        return None;
    }
    let digits_end = indent
        + bytes[indent..]
            .iter()
            .take_while(|&&b| b.is_ascii_digit())
            .count();
    let digit_len = digits_end - indent;
    if digit_len == 0 || digit_len > 9 || digits_end + 1 >= bytes.len() {
        return None;
    }
    if (bytes[digits_end] == b'.' || bytes[digits_end] == b')')
        && matches!(bytes[digits_end + 1], b' ' | b'\t')
    {
        line[indent..digits_end].parse::<u64>().ok()
    } else {
        None
    }
}

fn is_bullet_list_item(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 {
        return false;
    }
    let bytes = trimmed.as_bytes();
    bytes.len() >= 2 && matches!(bytes[0], b'-' | b'*' | b'+') && matches!(bytes[1], b' ' | b'\t')
}

fn is_atx_heading(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes)
        && trimmed
            .as_bytes()
            .get(hashes)
            .is_none_or(|&b| b == b' ' || b == b'\t')
}

fn is_thematic_break(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 3 {
        return false;
    }
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') {
            if let Some(m) = marker {
                if m != ch {
                    return false;
                }
            } else {
                marker = Some(ch);
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn is_setext_underline(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty()
        && (trimmed.bytes().all(|b| b == b'=') || trimmed.bytes().all(|b| b == b'-'))
}

fn is_table_separator(line: &str) -> bool {
    line.contains('|')
        && line
            .bytes()
            .all(|c| matches!(c, b'|' | b'-' | b':' | b' ' | b'\t'))
}

fn is_table_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('|') || is_table_separator(trimmed)
}

fn table_needs_scroll(source: &str, available: Pixels, column_width: Pixels) -> bool {
    if !source.contains('|') {
        return false;
    }
    source
        .lines()
        .map(str::trim)
        .filter(|line| is_table_separator(line))
        .any(|line| column_width * line.trim_matches('|').split('|').count() as f32 > available)
}

fn is_link_ref_def(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with('[') && trimmed.contains("]:")
}

fn should_insert_hard_break(cur: &str, next: &str) -> bool {
    let cur_trim = cur.trim();
    let next_trim = next.trim();
    if cur_trim.is_empty() || next_trim.is_empty() {
        return false;
    }
    if cur.ends_with("  ") || cur.ends_with('\\') {
        return false;
    }
    if is_table_line(cur) || is_table_line(next) || is_setext_underline(next) {
        return false;
    }
    if is_atx_heading(cur)
        || is_thematic_break(cur)
        || is_link_ref_def(cur)
        || cur_trim.starts_with('<')
    {
        return false;
    }
    if is_atx_heading(next)
        || is_thematic_break(next)
        || is_bullet_list_item(next)
        || is_link_ref_def(next)
        || next_trim.starts_with('<')
        || fence_opener(next).is_some()
        || next_trim == "$$"
    {
        return false;
    }
    // CommonMark only allows ordered list starting at `1` to interrupt a paragraph,
    // OR another ordered list item when `cur` is already a list item.
    if let Some(start) = standard_ordered_item(next)
        && (start == 1 || standard_ordered_item(cur).is_some() || is_bullet_list_item(cur))
    {
        return false;
    }
    let cur_quote = cur_trim.starts_with('>');
    let next_quote = next_trim.starts_with('>');
    !next_quote || (cur_quote && next_trim != ">")
}

#[cfg(test)]
mod tests {
    use super::{Chat, Entry, ReplyKeys, ReplyTiming, ReplyTimings, RoleInChat, ToolResult};
    use agent_client_protocol::v1::schema::{
        Content, SessionId, ToolCall, ToolCallContent, ToolCallId, ToolCallStatus, ToolCallUpdate,
        ToolCallUpdateFields,
    };
    use std::time::Duration;

    #[gpui::test]
    fn reply_tables_fit_their_own_content_and_keep_cells_selectable(cx: &mut gpui::TestAppContext) {
        use super::*;
        use gpui::component::text::CaretAffinity::{Downstream, Upstream};

        let source = format!(
            "正文\n\n\
            | 参数 | 参数化球幕 | 标准球幕 |\n\
            |---|---|---:|\n\
            | 水平覆盖角 | 可调 | 可切换至参数化 |\n\n\
            | 阶段 | 截止月份 | 项数 | 具体事项 | 里程碑 |\n\
            |---|---|---|---|---:|\n\
            | Alpha | 2027/01 | 3 | 第一阶段 | Finish |\n\
            | 第二阶段 | 2027/02 | 2 | {} | {} |\n\n\
            | 阶段 | 详细说明 |\n\
            |---|---:|\n\
            | Giant | Final |\n\
            | 验收 | {} |\n\n后文",
            "需求评审".repeat(10),
            "验收准备".repeat(10),
            "里程碑".repeat(60),
        );

        struct Reply {
            state: Entity<TextViewState>,
            list: ListState,
        }

        impl Render for Reply {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let width = transcript_width_for_center(window.viewport_size().width.into());
                let render = cx.processor(move |view, _, window, cx| {
                    let surfaces = Surfaces::for_mode(false, cx);
                    let text =
                        message_view(&view.state, false, false, width, &surfaces, window, cx);
                    div()
                        .w_full()
                        .child(chat_column().child(div().child(text)))
                        .into_any_element()
                });
                chat_surface().size_full().text_sm().child(transcript_list(
                    transcript_area(ChatSurface::Main),
                    &self.list,
                    width,
                    render,
                    |_| {},
                    cx,
                ))
            }
        }

        cx.update(gpui::init);
        let state = cx.new(|cx| TextViewState::markdown(&source, cx).hit_testable(true));
        let (_, cx) = cx.add_window_view(|w, cx| {
            let reply = cx.new(|_| Reply {
                state: state.clone(),
                list: ListState::new(1, ListAlignment::Top, px(0.)),
            });
            gpui::base::Root::new(reply, w, cx)
        });
        let first = source.find("Alpha").unwrap();
        let last = source.find("Finish").unwrap() + "Finish".len();
        for (width, scale, font_size) in [
            (1400., 1., 14),
            (1400., 1.5, 17),
            (960., 1.25, 16),
            (820., 1.5, 17),
            (380., 1., 14),
        ] {
            cx.simulate_scale_factor_change(scale);
            cx.update(|window, cx| {
                Appearance {
                    size: font_size,
                    ..Appearance::default()
                }
                .apply(window, cx);
            });
            cx.simulate_resize(size(px(width), px(800.)));
            cx.run_until_parked();
            let cell_padding = cx.update(|w, cx| {
                w.draw(cx).clear(cx);
                w.pixel_snap(w.rem_size() * 0.75)
            });
            let (start, end) = state.read_with(cx, |state, _| {
                let caret = |i, affinity| {
                    state
                        .bounds_for_source_offset(i, affinity)
                        .unwrap()
                        .center()
                };
                let body = caret(0, Downstream);
                let left = caret(first, Downstream);
                let right = caret(last, Upstream);
                let cell_edges = |label: &str| {
                    let offset = source.find(label).unwrap();
                    (
                        caret(offset, Downstream),
                        caret(offset + label.len(), Upstream),
                    )
                };
                let (small_left, _) = cell_edges("水平覆盖角");
                let (_, small_right) = cell_edges("可切换至参数化");
                assert_eq!(body.x, caret(source.find("后文").unwrap(), Downstream).x);
                assert!(state.bounds().size.width <= px(CHAT_COLUMN_MAX_WIDTH));
                for label in ["参数化球幕", "水平覆盖角", "可切换至参数化"] {
                    let (start, end) = cell_edges(label);
                    assert_eq!(start.y, end.y, "{label} at {scale}x, {font_size}px");
                }
                // The short table lines up with both edges of the surrounding prose.
                assert!((small_left.x - body.x - cell_padding).abs() < px(2.));
                assert!((state.bounds().right() - small_right.x - cell_padding).abs() < px(2.));
                if width >= CHAT_COLUMN_MAX_WIDTH {
                    let (giant_left, _) = cell_edges("Giant");
                    let (_, giant_right) = cell_edges("Final");
                    assert!(((left.x + right.x) / 2. - px(width / 2.)).abs() < px(2.));
                    assert!(giant_left.x > px(0.) && giant_right.x < px(width));
                    if width > TRANSCRIPT_MAX_WIDTH {
                        assert!(left.x < body.x && right.x > state.bounds().right());
                        assert!(giant_left.x < left.x && giant_right.x > right.x);
                    }
                } else {
                    assert!(left.x > body.x && right.x > state.bounds().right());
                }
                (left, caret(first + "Alpha".len(), Upstream))
            });
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
            assert_eq!(
                cx.update(gpui::base::TextSelection::selected_text).trim(),
                "Alpha"
            );
            if width < CHAT_COLUMN_MAX_WIDTH {
                cx.simulate_event(ScrollEvent {
                    position: point(px(width / 2.), start.y),
                    delta: ScrollDelta::Pixels(point(px(-1000.), px(0.))),
                    ..Default::default()
                });
                cx.update(|w, cx| w.draw(cx).clear(cx));
                state.read_with(cx, |state, _| {
                    let end = state.bounds_for_source_offset(last, Upstream).unwrap();
                    assert!(state.bounds().contains(&end.center()));
                });
            }
        }
    }

    #[test]
    fn repeated_acp_replies_restore_their_own_timing() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let session = SessionId::new("original");
        let mut stored = ReplyTimings::load(dir.path(), "task", &session)?;
        let mut keys = ReplyKeys::antigravity();
        let mut chat = Chat {
            reply_keys: ReplyKeys::antigravity(),
            ..Chat::default()
        };
        for elapsed in [2, 5] {
            let prompt = Entry::Message(RoleInChat::User, None, "继续".into(), None);
            let reply = Entry::Message(RoleInChat::Agent, None, "完成".into(), None);
            keys.key(&prompt);
            stored.record(
                keys.key(&reply).unwrap(),
                ReplyTiming {
                    completed_at_ms: 1_700_000_000_000 + elapsed * 1000,
                    elapsed: Duration::from_secs(elapsed as u64),
                    avg_tokens_per_sec: None,
                },
            )?;
            chat.entries.extend([prompt, reply]);
        }
        chat.mark_acp_history_replies();
        chat.restore_reply_timings(ReplyTimings::load(dir.path(), "task", &session)?);
        for (index, elapsed) in [(1, 2), (3, 5)] {
            let Entry::Message(RoleInChat::Agent, _, _, Some(details)) = &chat.entries[index]
            else {
                panic!("历史回复缺少计时");
            };
            assert_eq!(details.elapsed, Some(Duration::from_secs(elapsed)));
            assert_eq!(
                details.ended_at.unwrap().timestamp(),
                1_700_000_000 + elapsed as i64
            );
        }
        chat.reply_keys = ReplyKeys::antigravity();
        chat.mark_acp_history_replies();
        chat.restore_reply_timings(ReplyTimings::load(
            dir.path(),
            "task",
            &SessionId::new("different"),
        )?);
        assert!(
            matches!(&chat.entries[1], Entry::Message(_, _, _, Some(details)) if details.elapsed.is_none())
        );
        Ok(())
    }

    #[test]
    fn markdown_chunks_with_an_id_span_tools_but_stop_at_the_next_turn() {
        let mut chat = Chat::default();
        let id = Some("answer".to_owned());
        chat.message(RoleInChat::Agent, id.clone(), "**开".into());
        chat.tool_update(ToolCall::new("read", "读取").into());
        chat.message(RoleInChat::Agent, id.clone(), "始**".into());
        chat.message(RoleInChat::User, None, "继续".into());
        chat.message(RoleInChat::Agent, id, "第二轮".into());
        assert!(
            matches!(&chat.entries[..], [Entry::Message(_, _, first, _), Entry::Tools { .. }, Entry::Message(RoleInChat::User, ..), Entry::Message(_, _, second, _)] if first == "**开始**" && second == "第二轮")
        );
    }

    #[test]
    fn partial_tool_updates_replace_content_without_losing_sibling_calls_or_ui_state() {
        let mut chat = Chat::default();
        let id = ToolCallId::new("first");
        chat.tool_update(ToolCallUpdate::new(
            id.clone(),
            ToolCallUpdateFields::new()
                .title("读取")
                .raw_input(serde_json::json!({"n": 2})),
        ));
        chat.tool_update(ToolCall::new("second", "读取").into());
        chat.tools.get_mut(&id).unwrap().expanded = true;
        for text in ["正在读取", "读完"] {
            chat.tool_update(ToolCallUpdate::new(
                id.clone(),
                ToolCallUpdateFields::new()
                    .content(vec![ToolCallContent::Content(Content::new(text))]),
            ));
        }
        chat.tool_update(ToolCallUpdate::new(
            id.clone(),
            ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
        ));
        assert!(
            matches!(&chat.entries[..], [Entry::Tools { ids, .. }] if ids == &[id.clone(), ToolCallId::new("second")])
        );
        let tool = &chat.tools[&id];
        assert_eq!(tool.status, ToolCallStatus::Completed);
        assert!(tool.expanded);
        assert_eq!(tool.input, Some(serde_json::json!({"n": 2})));
        assert!(matches!(&tool.content[..], [ToolResult::Text(_, text)] if text == "读完"));
    }

    #[test]
    fn helper_cards_require_own_receipt_without_a_separate_notification() {
        use super::{Tool, Uuid, Value};

        let id = Uuid::new_v4();
        let receipt = serde_json::json!({
            "session_id": "worker", "helper_for": "origin", "message_id": id,
            "notify_registered": false,
        });
        let mut call = Tool {
            name: Some("mcp__yi-code__yi_session_create".into()),
            status: ToolCallStatus::Completed,
            output: Some(serde_json::json!({"structuredContent":receipt})),
            ..Default::default()
        };
        assert_eq!(call.helper_receipt("origin"), Some(("worker", Some(id))));
        assert_eq!(call.helper_receipt("other"), None);
        call.name = Some("yi_bot_run".into());
        call.output = Some(receipt);
        assert_eq!(call.helper_receipt("origin"), Some(("worker", Some(id))));
        call.output.as_mut().unwrap()["notify_registered"] = Value::Bool(true);
        assert_eq!(call.helper_receipt("origin"), None);
        call.output.as_mut().unwrap()["notify_registered"] = Value::Bool(false);
        call.name = Some("yi_session_read".into());
        assert_eq!(call.helper_receipt("origin"), None);
    }

    #[test]
    fn yi_acp_tool_action_survives_title_and_status_updates() {
        let mut chat = Chat::default();
        let id = ToolCallId::new("yi-wait");
        chat.tool_update(
            ToolCall::new(id.clone(), "Waiting for worker")
                .name("yi_session_wait".to_owned())
                .status(ToolCallStatus::Pending)
                .into(),
        );
        assert_eq!(chat.tools[&id].yi_action(), Some("Wait for session reply"));
        assert_eq!(super::tool_status(chat.tools[&id].status), "Pending");

        for (status, label) in [
            (ToolCallStatus::InProgress, "Running"),
            (ToolCallStatus::Completed, "Completed"),
            (ToolCallStatus::Failed, "Failed"),
        ] {
            chat.tool_update(ToolCallUpdate::new(
                id.clone(),
                ToolCallUpdateFields::new()
                    .title("Worker reply".to_owned())
                    .status(status),
            ));
            assert_eq!(chat.tools[&id].yi_action(), Some("Wait for session reply"));
            assert_eq!(super::tool_status(chat.tools[&id].status), label);
        }

        chat.transcript.sync(&chat.entries, false);
        for query in ["Wait for session reply", "yi_session_wait"] {
            assert_eq!(
                chat.transcript
                    .search_rows(&chat.entries, &chat.tools, query),
                vec![0],
            );
        }
    }

    #[test]
    fn native_subagent_actions_are_distinct_from_workbench_and_shell_calls() {
        let mut chat = Chat::default();
        for (title, action) in [
            ("Run spawn_agent", Some("Run task")),
            ("Run invoke_subagent", Some("Launch subagent")),
            ("define_subagent", Some("Define subagent")),
            ("manage_subagents", Some("Manage subagents")),
            ("send_message", Some("Message subagent")),
            ("wait_agent", Some("Wait for result")),
            ("yi_session_create", None),
            ("yi_bot_run", None),
        ] {
            chat.tool_update(ToolCall::new(title, title).into());
            assert_eq!(
                chat.tools[&ToolCallId::new(title)].subagent_action(),
                action
            );
        }
        let id = ToolCallId::new("shell");
        chat.tool_update(
            ToolCall::new(id.clone(), "spawn_agent")
                .kind(super::ToolKind::Execute)
                .into(),
        );
        assert_eq!(chat.tools[&id].subagent_action(), None);
    }

    #[test]
    fn yi_tool_titles_only_match_known_names() {
        let mut chat = Chat::default();
        for (title, action) in [
            ("yi_memory_write", Some("Write memory")),
            ("mcp__yi-code__yi_status", Some("Check workbench status")),
            (
                "yi-code_yi_session_create",
                Some("Create collaboration session"),
            ),
            ("yi_skill_read", Some("Read workbench skill")),
            ("yi_unknown", None),
            ("user-mcp / yi_skill_read", None),
        ] {
            chat.tool_update(ToolCall::new(title, title).into());
            assert_eq!(chat.tools[&ToolCallId::new(title)].yi_action(), action);
        }
        let id = ToolCallId::new("shell");
        chat.tool_update(
            ToolCall::new(id.clone(), "yi_status")
                .kind(super::ToolKind::Execute)
                .into(),
        );
        assert_eq!(chat.tools[&id].yi_action(), None);
    }

    #[test]
    fn thought_chunks_keep_their_expansion_and_order_across_tool_calls() {
        let mut chat = Chat::default();
        let id = Some("thought".into());
        chat.message(RoleInChat::Thought, id.clone(), "第一段".into());
        chat.tool_update(ToolCall::new("read", "读取").into());
        if let Entry::Thought { expanded, .. } = &mut chat.entries[0] {
            *expanded = true;
        }
        chat.message(RoleInChat::Thought, id, "第二段".into());
        chat.message(RoleInChat::Thought, None, "另一段思考".into());
        assert!(matches!(&chat.entries[..], [
            Entry::Thought { text, expanded: true, .. }, Entry::Tools { .. },
            Entry::Thought { expanded: false, .. },
        ] if text == "第一段第二段"));
    }

    #[test]
    fn searches_transcript_rows_across_messages_thoughts_and_tools() {
        let mut chat = Chat::default();
        chat.message(RoleInChat::User, None, "Hello World".into());
        chat.message(RoleInChat::Thought, None, "checking cargo".into());
        chat.tool_update(ToolCall::new("t1", "Run cargo test").into());
        chat.message(RoleInChat::Agent, None, "All done!".into());
        chat.transcript.sync(&chat.entries, false);

        assert_eq!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "hello"),
            vec![0]
        );
        assert_eq!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "CARGO"),
            vec![1]
        );
        assert_eq!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "done"),
            vec![2]
        );
        assert!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "   ")
                .is_empty()
        );

        assert!(chat.transcript.list.is_following_tail());
        chat.transcript.scroll_to_row(0);
        assert!(!chat.transcript.list.is_following_tail());
        assert_eq!(chat.transcript.list.logical_scroll_top().item_ix, 0);
        chat.transcript.scroll_to_row(2);
        assert!(!chat.transcript.list.is_following_tail());
        assert_eq!(chat.transcript.list.logical_scroll_top().item_ix, 2);
    }

    #[test]
    fn finds_case_insensitive_unicode_match_ranges() {
        let ranges = super::find_match_ranges(
            "PNG 解码与 base64 解码测试",
            &super::search::matcher("解码").unwrap(),
        );
        assert_eq!(ranges.len(), 2);
        assert_eq!(&"PNG 解码与 base64 解码测试"[ranges[0].clone()], "解码");
        assert_eq!(&"PNG 解码与 base64 解码测试"[ranges[1].clone()], "解码");

        let ascii = super::find_match_ranges(
            "Cargo clippy and CARGO test",
            &super::search::matcher("cargo").unwrap(),
        );
        assert_eq!(ascii, vec![0..5, 17..22]);

        // Multi-byte lowercase expansion (Turkish İ -> i + combining dot) must stay on UTF-8 char boundaries.
        let turkish = "İstanbul test";
        let t_ranges = super::find_match_ranges(turkish, &super::search::matcher("test").unwrap());
        assert_eq!(t_ranges.len(), 1);
        assert_eq!(&turkish[t_ranges[0].clone()], "test");
    }

    #[test]
    fn strips_cli_prefix_across_split_user_message_chunks() {
        use agent_client_protocol::v1::schema::{
            ContentBlock, ContentChunk, MessageId, ResourceLink, SessionUpdate,
        };

        let mut chat = Chat::default();
        let m1 = MessageId::new("m1");
        chat.update(SessionUpdate::UserMessageChunk(
            ContentChunk::new(ContentBlock::from(
                "[yi-code CLI]\n当前会话：workspace_id=w1，session_id=s1\n规则内容\n[",
            ))
            .message_id(m1.clone()),
        ));
        chat.update(SessionUpdate::UserMessageChunk(
            ContentChunk::new(ContentBlock::ResourceLink(ResourceLink::new(
                "/yi-code",
                "command://yi-code",
            )))
            .message_id(m1.clone()),
        ));
        chat.update(SessionUpdate::UserMessageChunk(
            ContentChunk::new(ContentBlock::from(" CLI]\n\n你好啊")).message_id(m1),
        ));

        let m2 = MessageId::new("m2");
        chat.update(SessionUpdate::UserMessageChunk(
            ContentChunk::new(ContentBlock::from("[yi-code CLI]\n规则\n[")).message_id(m2.clone()),
        ));
        chat.update(SessionUpdate::UserMessageChunk(
            ContentChunk::new(ContentBlock::ResourceLink(ResourceLink::new(
                "/yi-code",
                "command://yi-code",
            )))
            .message_id(m2.clone()),
        ));
        chat.update(SessionUpdate::UserMessageChunk(
            ContentChunk::new(ContentBlock::from(" CLI]\n\n你好")).message_id(m2),
        ));

        let texts: Vec<&str> = chat
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Message(RoleInChat::User, _, text, _) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["你好啊", "你好"]);
    }

    #[test]
    fn collaboration_results_replace_the_dispatched_rows_in_reverse_completion_order() {
        let mut chat = Chat::default();
        let first = uuid::Uuid::new_v4();
        let second = uuid::Uuid::new_v4();
        chat.transcript.sync_cards([first, second].into_iter());
        chat.transcript.sync_cards([first, second].into_iter());
        chat.add_user_message("继续聊天".into(), Vec::new(), Vec::new(), None);
        chat.transcript.sync(&chat.entries, false);
        for (id, text) in [(second, "第二批结果"), (first, "第一批结果")] {
            chat.notification_turn = Some(id);
            chat.add_user_message(text.into(), Vec::new(), Vec::new(), None);
            chat.transcript.sync(&chat.entries, true);
            chat.transcript.sync(&chat.entries, false);
        }
        assert_eq!(chat.transcript.list.item_count(), 3);
        let expected = ["第一批结果", "第二批结果", "继续聊天"];
        for (index, text) in expected.iter().enumerate() {
            assert_eq!(
                chat.transcript
                    .search_rows(&chat.entries, &chat.tools, text),
                vec![index]
            );
        }
    }

    #[test]
    fn rolling_back_a_dispatch_keeps_neighboring_chat_rows() {
        let mut chat = Chat::default();
        let first = uuid::Uuid::new_v4();
        let second = uuid::Uuid::new_v4();
        chat.tool_update(ToolCall::new("read", "读取文件").into());
        chat.transcript.sync(&chat.entries, true);
        chat.transcript.sync_cards([first, second].into_iter());
        chat.tool_update(ToolCall::new("write", "写入文件").into());
        chat.transcript.sync(&chat.entries, false);
        chat.transcript.sync_cards([second].into_iter());
        assert_eq!(chat.transcript.pending_cards[&second], 1);
        chat.transcript.sync_cards(std::iter::empty());
        assert_eq!(chat.transcript.list.item_count(), 1);
        assert_eq!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "写入文件"),
            vec![0]
        );
    }

    #[test]
    fn rejected_steered_notification_reverts_to_live_card_without_shifting_entries() {
        let mut chat = Chat::default();
        let notif = uuid::Uuid::new_v4();
        chat.message(RoleInChat::User, None, "原问题".into());
        chat.transcript.sync(&chat.entries, true);
        chat.transcript.sync_cards([notif].into_iter());
        assert_eq!(chat.transcript.pending_cards.get(&notif), Some(&1));

        // Auto-steer notification at entries[1] replaces live card in-place.
        let steered_idx = chat.entries.len();
        chat.steer_entries.insert(0, steered_idx);
        chat.add_user_message_with_notification(
            "实时回传".into(),
            Vec::new(),
            Vec::new(),
            Some(super::SteerStatus::Pending),
            Some(notif),
        );
        chat.transcript.sync(&chat.entries, true);
        assert!(!chat.transcript.pending_cards.contains_key(&notif));

        // Subsequent tool update sits at entries[2]; rejecting steer at wire entry 0 must NOT shift entries[2].
        chat.tool_update(ToolCall::new("check", "继续构建").into());
        chat.transcript.sync(&chat.entries, true);
        chat.revert_rejected_notification(0, notif);
        assert_eq!(chat.entries.len(), 3);
        assert_eq!(chat.transcript.pending_cards.get(&notif), Some(&1));

        // Later idle Resume delivery replaces that exact card row once without duplicate rows.
        chat.notification_turn = Some(notif);
        chat.add_user_message("空闲汇总回传".into(), Vec::new(), Vec::new(), None);
        chat.transcript.sync(&chat.entries, false);
        assert!(!chat.transcript.pending_cards.contains_key(&notif));
        assert_eq!(chat.transcript.rows.len(), 3);
        assert_eq!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "空闲汇总回传"),
            vec![1]
        );
    }

    #[test]
    fn transcript_row_count_stays_stable_when_streaming_reply_completes() {
        let mut chat = Chat::default();
        chat.message(RoleInChat::User, None, "你好".into());
        chat.transcript.sync(&chat.entries, true);
        // [User, Thinking]
        assert_eq!(chat.transcript.list.item_count(), 2);

        // Agent starts replying: thinking indicator moves inline into the Agent row's footer,
        // keeping row count at 2.
        chat.message(RoleInChat::Agent, None, "你好！".into());
        chat.transcript.sync(&chat.entries, true);
        assert_eq!(chat.transcript.list.item_count(), 2);

        // Turn completes: row count remains 2 (zero splice / zero vertical jump).
        chat.transcript.sync(&chat.entries, false);
        assert_eq!(chat.transcript.list.item_count(), 2);

        // Multi-step turn with tool call: [User, Agent1, Tool, Thinking] -> [User, Agent1, Tool, Agent2]
        chat.tool_update(ToolCall::new("t1", "Read file").into());
        chat.transcript.sync(&chat.entries, true);
        assert_eq!(chat.transcript.list.item_count(), 4);

        chat.message(RoleInChat::Agent, None, "完成".into());
        chat.transcript.sync(&chat.entries, true);
        assert_eq!(chat.transcript.list.item_count(), 4);

        chat.transcript.sync(&chat.entries, false);
        assert_eq!(chat.transcript.list.item_count(), 4);
    }

    #[test]
    fn multi_segment_agent_turn_has_single_footer_and_combined_copy_text() {
        let entries = vec![
            Entry::Message(RoleInChat::User, None, "帮我打包".into(), None),
            Entry::Message(
                RoleInChat::Agent,
                Some("m1".into()),
                "正在编译…".into(),
                None,
            ),
            Entry::Message(
                RoleInChat::Agent,
                Some("m2".into()),
                "编译完成。".into(),
                None,
            ),
            Entry::Message(RoleInChat::User, None, "下一题".into(), None),
            Entry::Message(RoleInChat::Agent, Some("m3".into()), "好的".into(), None),
        ];

        assert!(super::is_turn_first_agent_message(&entries, 1));
        assert!(!super::is_turn_last_row(&entries, 2));
        assert!(!super::is_turn_first_agent_message(&entries, 2));
        assert!(super::is_turn_last_row(&entries, 3));
        assert_eq!(
            super::turn_agent_text(&entries, 3),
            "正在编译…\n\n编译完成。"
        );

        assert!(super::is_turn_first_agent_message(&entries, 4));
        assert!(super::is_turn_last_row(&entries, 5));
        assert_eq!(super::turn_agent_text(&entries, 5), "好的");
    }

    #[test]
    fn interrupted_turns_preserve_and_restore_timings() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let session = SessionId::new("sess-interrupted");
        let timing_with_text = ReplyTiming {
            completed_at_ms: 1_760_000_000_000,
            elapsed: Duration::from_secs(2730),
            avg_tokens_per_sec: None,
        };
        let timing_activity_only = ReplyTiming {
            completed_at_ms: 1_760_000_120_000,
            elapsed: Duration::from_secs(45),
            avg_tokens_per_sec: None,
        };

        // Turn 1: text message followed by trailing thought (interrupted while thinking).
        // Turn 2: activity-only turn (interrupted before any agent text).
        let mut live = Chat {
            reply_timings: Some(ReplyTimings::load(dir.path(), "task-int", &session)?),
            ..Chat::default()
        };
        live.entries
            .push(Entry::Message(RoleInChat::User, None, "继续".into(), None));
        live.active_turn = Some(super::ActiveTurn {
            first_entry: 1,
            started_at: std::time::Instant::now(),
            finished: Some(timing_with_text),
        });
        live.entries.push(Entry::Message(
            RoleInChat::Agent,
            Some("msg-1".into()),
            "18:53，增量编译已完成约四分之一".into(),
            None,
        ));
        live.entries.push(Entry::Thought {
            id: None,
            text: "检查进度".into(),
            expanded: false,
        });
        live.finish_turn(super::ReplyOutcome::Cancelled);

        // Turn 1 footer belongs at the trailing thought (row_end = 3), not above it (row_end = 2).
        assert!(!super::is_turn_last_row(&live.entries, 2));
        assert!(super::is_turn_last_row(&live.entries, 3));
        assert_eq!(
            super::turn_timing(&live, 3).and_then(|d| d.elapsed),
            Some(Duration::from_secs(2730))
        );

        live.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "编译进程还在跑不？".into(),
            None,
        ));
        live.active_turn = Some(super::ActiveTurn {
            first_entry: 4,
            started_at: std::time::Instant::now(),
            finished: Some(timing_activity_only),
        });
        live.entries.push(Entry::Thought {
            id: None,
            text: "查看进程".into(),
            expanded: false,
        });
        live.finish_turn(super::ReplyOutcome::Cancelled);
        assert!(super::is_latest_turn_tail(&live.entries, 5));
        assert_eq!(
            super::turn_timing(&live, 5).and_then(|d| d.elapsed),
            Some(Duration::from_secs(45))
        );

        // Reopen with None details (no HistoryReply from backend) and verify both restore.
        let mut reopened = Chat {
            entries: vec![
                Entry::Message(RoleInChat::User, None, "继续".into(), None),
                Entry::Message(
                    RoleInChat::Agent,
                    Some("msg-1".into()),
                    "18:53，增量编译已完成约四分之一".into(),
                    None,
                ),
                Entry::Thought {
                    id: None,
                    text: "检查进度".into(),
                    expanded: false,
                },
                Entry::Message(RoleInChat::User, None, "编译进程还在跑不？".into(), None),
                Entry::Thought {
                    id: None,
                    text: "查看进程".into(),
                    expanded: false,
                },
            ],
            ..Chat::default()
        };
        reopened.restore_reply_timings(ReplyTimings::load(dir.path(), "task-int", &session)?);
        assert_eq!(
            super::turn_timing(&reopened, 3).and_then(|d| d.elapsed),
            Some(Duration::from_secs(2730))
        );
        assert_eq!(
            super::turn_timing(&reopened, 5).and_then(|d| d.elapsed),
            Some(Duration::from_secs(45))
        );
        Ok(())
    }

    #[test]
    fn turn_average_tokens_per_sec_prefers_saved_and_falls_back_for_pure_text_turns() {
        let entries = vec![
            Entry::Message(RoleInChat::User, None, "测试".into(), None),
            Entry::Thought {
                id: None,
                text: "先思考一下".into(),
                expanded: false,
            },
            Entry::Message(
                RoleInChat::Agent,
                None,
                "a".repeat(320),
                Some(super::MessageDetails {
                    elapsed: Some(Duration::from_secs(4)),
                    avg_tokens_per_sec: Some(55.5),
                    ..super::MessageDetails::default()
                }),
            ),
        ];
        // Saved active-generation average takes precedence over total-elapsed fallback.
        let saved = super::turn_average_tokens_per_sec(
            &entries,
            entries.len(),
            match &entries[2] {
                Entry::Message(_, _, _, details) => details.as_ref(),
                _ => None,
            },
        );
        assert_eq!(saved, Some(55.5));

        // Legacy timing without saved avg_tokens_per_sec estimates from turn text / elapsed.
        let legacy_details = super::MessageDetails {
            elapsed: Some(Duration::from_secs(4)),
            ..super::MessageDetails::default()
        };
        let fallback =
            super::turn_average_tokens_per_sec(&entries, entries.len(), Some(&legacy_details))
                .expect("fallback rate");
        assert!(
            (fallback - 20.875).abs() < 0.2,
            "expected ~(80 + 3.5) / 4 = 20.875 tok/s, got {fallback}"
        );

        // Legacy turns that included tool calls skip fallback (elapsed includes tool wait).
        let with_tools = vec![
            Entry::Message(RoleInChat::User, None, "测试".into(), None),
            Entry::Tools { ids: vec![] },
            Entry::Message(RoleInChat::Agent, None, "a".repeat(320), None),
        ];
        assert_eq!(
            super::turn_average_tokens_per_sec(
                &with_tools,
                with_tools.len(),
                Some(&legacy_details)
            ),
            None
        );
    }

    #[test]
    fn replays_acp_user_image_chunks_and_restores_persisted_user_images() -> anyhow::Result<()> {
        use agent_client_protocol::v1::schema::{
            ContentBlock, ContentChunk, ImageContent, SessionUpdate,
        };
        use image::{DynamicImage, ImageFormat};
        use std::io::Cursor;

        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(8, 6).write_to(&mut png, ImageFormat::Png)?;
        let png_bytes = png.into_inner();
        let b64 = super::super::composer::encode_base64(&png_bytes);

        // Layer 1: backend replays Image chunk alongside Text chunk on the same user turn.
        let mut live = Chat::default();
        live.update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            ContentBlock::Image(ImageContent::new(b64.clone(), "image/png")),
        )));
        live.update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            ContentBlock::from("[yi-code CLI]\n规则\n[/yi-code CLI]\n\n看看截图"),
        )));
        assert_eq!(live.entries.len(), 1);
        let Entry::Message(RoleInChat::User, _, text, Some(details)) = &live.entries[0] else {
            panic!("expected user message with image");
        };
        assert_eq!(text, "看看截图");
        assert_eq!(details.images.len(), 1);
        assert_eq!(details.image_attachments[0].data, b64);

        // Layer 2: backend replays text only -> ReplyTimings restores persisted user image.
        let dir = tempfile::tempdir()?;
        let session = SessionId::new("sess-img");
        let mut saved = Chat {
            reply_timings: Some(ReplyTimings::load(dir.path(), "task-img", &session)?),
            ..Chat::default()
        };
        saved.add_user_message(
            "看图说话".into(),
            Vec::new(),
            vec![crate::attachment::ImageAttachment {
                name: "shot.png".into(),
                mime_type: "image/png".into(),
                data: b64.clone(),
                width: 8,
                height: 6,
            }],
            None,
        );

        let mut reopened = Chat::default();
        reopened.message(RoleInChat::User, None, "看图说话".into());
        reopened.restore_reply_timings(ReplyTimings::load(dir.path(), "task-img", &session)?);
        let Entry::Message(RoleInChat::User, _, _, Some(restored_details)) = &reopened.entries[0]
        else {
            panic!("expected restored user image details");
        };
        assert_eq!(restored_details.images.len(), 1);
        assert_eq!(restored_details.image_attachments[0].data, b64);
        let sz = restored_details.images[0].size(0);
        assert_eq!((u32::from(sz.width), u32::from(sz.height)), (8, 6));

        ReplyTimings::remove(dir.path(), "task-img")?;
        assert!(std::fs::read_dir(dir.path())?.next().is_none());
        Ok(())
    }

    #[test]
    fn agent_message_chunk_preserves_images_in_live_and_replay() -> anyhow::Result<()> {
        use agent_client_protocol::v1::schema::{
            ContentBlock, ContentChunk, ImageContent, SessionUpdate,
        };
        use image::{DynamicImage, ImageFormat};
        use std::io::Cursor;

        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(10, 6).write_to(&mut png, ImageFormat::Png)?;
        let b64 = super::super::composer::encode_base64(&png.into_inner());

        let mut live = Chat::default();
        live.update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::from("渲染结果："),
        )));
        live.update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::Image(ImageContent::new(b64.clone(), "image/png")),
        )));
        assert_eq!(live.entries.len(), 1);
        let Entry::Message(RoleInChat::Agent, _, text, Some(details)) = &live.entries[0] else {
            panic!("expected agent message with image");
        };
        assert_eq!(text, "渲染结果：");
        assert_eq!(details.images.len(), 1);
        assert_eq!(details.image_attachments[0].data, b64);

        let mut replay = super::super::replay::ReplayBuffer::default();
        replay.apply_update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::Image(ImageContent::new(b64.clone(), "image/png")),
        )));
        replay.apply_update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::from("上图是实机渲染结果"),
        )));
        assert_eq!(replay.entries.len(), 1);
        let Entry::Message(RoleInChat::Agent, _, replay_text, Some(replay_details)) =
            &replay.entries[0]
        else {
            panic!("expected replayed agent message with image");
        };
        assert_eq!(replay_text, "上图是实机渲染结果");
        assert_eq!(replay_details.images.len(), 1);
        assert_eq!(replay_details.image_attachments[0].data, b64);
        Ok(())
    }

    #[test]
    fn restores_images_for_empty_and_regenerated_replayed_prompts() -> anyhow::Result<()> {
        use super::super::{
            ImageAttachment, Phase, REGENERATE_DISPLAY_PREFIX, REGENERATE_PROMPT_PREFIX, composer,
        };

        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(8, 6).write_to(&mut png, image::ImageFormat::Png)?;
        let attachment = ImageAttachment {
            name: "shot.png".into(),
            mime_type: "image/png".into(),
            data: composer::encode_base64(&png.into_inner()),
            width: 8,
            height: 6,
        };
        let root = tempfile::tempdir()?;
        let session = SessionId::new("sess-img");
        let mut saved = Chat {
            reply_timings: Some(ReplyTimings::load(root.path(), "task-img", &session)?),
            ..Chat::default()
        };
        let prompts = ["", "看看截图"];
        for prompt in prompts {
            saved.add_user_message(prompt.into(), Vec::new(), vec![attachment.clone()], None);
            saved.add_user_message(
                format!("{REGENERATE_DISPLAY_PREFIX}{prompt}"),
                Vec::new(),
                vec![attachment.clone()],
                None,
            );
        }

        let mut reopened = Chat {
            core: yi_session::Session::new(Phase::Connecting),
            ..Chat::default()
        };
        for prompt in prompts {
            reopened.message(RoleInChat::User, None, prompt.into());
            reopened.message(RoleInChat::Agent, None, "原回复".into());
            let wire = format!("{REGENERATE_PROMPT_PREFIX}{prompt}");
            let (first, rest) = wire.split_at("请针对".len());
            reopened.message(RoleInChat::User, None, first.into());
            reopened.message(RoleInChat::User, None, rest.into());
            reopened.message(RoleInChat::Agent, None, "重生成回复".into());
        }
        reopened.restore_reply_timings(ReplyTimings::load(root.path(), "task-img", &session)?);
        assert_eq!(reopened.entries.len(), 8);
        for (replayed, sent) in reopened.entries.iter().step_by(2).zip(&saved.entries) {
            let Entry::Message(RoleInChat::User, _, text, Some(details)) = replayed else {
                panic!("回放的用户消息应恢复图片");
            };
            let Entry::Message(RoleInChat::User, _, sent_text, _) = sent else {
                unreachable!();
            };
            assert_eq!(text, sent_text);
            assert_eq!(details.images.len(), 1);
            assert_eq!(details.image_attachments[0].data, attachment.data);
        }
        Ok(())
    }

    #[test]
    fn tool_edit_stats_support_diff_unified_summary_and_input_fallbacks() {
        use agent_client_protocol::v1::schema::{
            Content, Diff, ToolCall, ToolCallContent, ToolKind,
        };
        use serde_json::json;

        let mut chat = Chat::default();

        // 1. Standard ACP ToolCallContent::Diff
        let diff_call = ToolCall::new("t-diff", "File /a.rs")
            .kind(ToolKind::Edit)
            .status(ToolCallStatus::Completed)
            .content(vec![ToolCallContent::Diff(
                Diff::new("a.rs", "line1\nline2_new\nline3\n").old_text("line1\nline2\n"),
            )]);
        chat.tool_update(diff_call.into());
        assert_eq!(
            chat.tools[&ToolCallId::new("t-diff")].edit_stats,
            Some((2, 1))
        );

        // 2. Codex unified diff inside Content
        let codex_call = ToolCall::new("t-codex", "修改 b.rs")
            .kind(ToolKind::Edit)
            .status(ToolCallStatus::Completed)
            .content(vec![ToolCallContent::Content(Content::new(
                "--- b.rs\n+++ b.rs\n@@ -1,2 +1,3 @@\n keep\n-old\n+new1\n+new2\n",
            ))]);
        chat.tool_update(codex_call.into());
        assert_eq!(
            chat.tools[&ToolCallId::new("t-codex")].edit_stats,
            Some((2, 1))
        );

        // 3. Output summary text like Antigravity edit_file
        let summary_call = ToolCall::new("t-summary", "File /c.rs")
            .kind(ToolKind::Edit)
            .status(ToolCallStatus::Completed)
            .raw_output(json!("Applied 3 edits in c.rs (+93/-1 lines)."));
        chat.tool_update(summary_call.into());
        assert_eq!(
            chat.tools[&ToolCallId::new("t-summary")].edit_stats,
            Some((93, 1))
        );

        // 4. Raw input fallback (Edits array)
        let input_call = ToolCall::new("t-input", "File /d.rs")
            .kind(ToolKind::Edit)
            .status(ToolCallStatus::Completed)
            .raw_input(json!({
                "Path": "d.rs",
                "Edits": [
                    { "Target": "a\nb\n", "Replacement": "a\nc\nd\n" }
                ]
            }));
        chat.tool_update(input_call.into());
        assert_eq!(
            chat.tools[&ToolCallId::new("t-input")].edit_stats,
            Some((2, 1))
        );

        // 5. Failed edit never displays stats
        let failed_call = ToolCall::new("t-failed", "File /e.rs")
            .kind(ToolKind::Edit)
            .status(ToolCallStatus::Failed)
            .raw_input(json!({ "Target": "a\n", "Replacement": "b\nc\n" }));
        chat.tool_update(failed_call.into());
        assert_eq!(chat.tools[&ToolCallId::new("t-failed")].edit_stats, None);
    }

    #[test]
    fn single_line_title_collapses_multiline_commands_for_activity_rows() {
        let multiline = "python -c '\nimport json, os\n    print(1)\r\n'\n";
        assert_eq!(
            super::single_line_title(multiline),
            "python -c ' import json, os print(1) '"
        );
        assert_eq!(super::single_line_title("\n\r\t  "), "");
        assert_eq!(
            super::single_line_title("File /D:/code/yi-code/src/ui.rs"),
            "File /D:/code/yi-code/src/ui.rs"
        );
    }

    #[test]
    fn steer_status_labels_and_reply_keys_handle_confirmed_steers() {
        use super::{MessageDetails, SteerStatus};

        assert_eq!(SteerStatus::Pending.label(), "Steer pending");
        assert_eq!(SteerStatus::Confirmed.label(), "Injected into turn");
        assert_eq!(SteerStatus::Unconfirmed.label(), "Steer unconfirmed");

        let mut keys = ReplyKeys::antigravity();
        let prompt = Entry::Message(RoleInChat::User, None, "原始问题".into(), None);
        let steered = Entry::Message(
            RoleInChat::User,
            None,
            "中途插话".into(),
            Some(MessageDetails {
                steer: Some(SteerStatus::Confirmed),
                ..MessageDetails::default()
            }),
        );
        let reply = Entry::Message(RoleInChat::Agent, None, "最终回复".into(), None);
        assert_eq!(keys.key(&prompt), None);
        assert_eq!(keys.key(&steered), None);
        let with_steer_key = keys.key(&reply);

        let mut baseline = ReplyKeys::antigravity();
        assert_eq!(baseline.key(&prompt), None);
        assert_eq!(baseline.key(&reply), with_steer_key);
    }

    #[test]
    fn format_chat_markdown_preserves_explicit_newlines_without_rewriting_prefixes() {
        let user_list = "\
1.左上角的logo和应用名称太小气了。
2.去掉折叠左右侧边栏的功能吧。
3.新建工程和后面的一排按钮看着太小气了。";
        assert_eq!(
            super::format_chat_markdown(user_list),
            "\
1.左上角的logo和应用名称太小气了。  
2.去掉折叠左右侧边栏的功能吧。  
3.新建工程和后面的一排按钮看着太小气了。"
        );

        // Standard Markdown ordered lists stay untouched.
        let standard_list = "1. 你好\n2. 测试消息";
        assert_eq!(super::format_chat_markdown(standard_list), standard_list);

        // Plain multiline text & Chinese enumeration keep explicit line breaks via Markdown hard breaks.
        assert_eq!(
            super::format_chat_markdown("第一行\n第二行\n第三行"),
            "第一行  \n第二行  \n第三行"
        );
        assert_eq!(
            super::format_chat_markdown("一、第一条\n二、第二条"),
            "一、第一条  \n二、第二条"
        );

        // Code fences, math blocks, and tables are left completely untouched.
        let fenced = "```rust\nlet a = 1;\nlet b = 2;\n```\n\n| A | B |\n| - | - |\n| 1 | 2 |";
        assert_eq!(super::format_chat_markdown(fenced), fenced);
    }

    #[test]
    fn format_chat_markdown_delimits_bare_urls_before_non_ascii_text() {
        let input = "太丑了，材质参考https://github.com/RMvdesi/obsidian-prism，高度不要太高";
        let formatted = super::format_chat_markdown(input);
        assert_eq!(
            formatted,
            "太丑了，材质参考<https://github.com/RMvdesi/obsidian-prism>，高度不要太高"
        );

        // Verify the actual GPUI Markdown AST preserves plain text and exact link bounds.
        let blocks = gpui::base::text::editor_host::parse_markdown(
            &formatted,
            std::sync::Arc::new(crate::ui::math::extensions()),
        )
        .expect("markdown parse should succeed");
        let [gpui::base::text::editor_host::BlockNode::Paragraph(paragraph)] = blocks.as_slice()
        else {
            panic!("expected single paragraph");
        };
        let mut rendered = String::new();
        let mut links = Vec::new();
        for node in paragraph.children() {
            let base = rendered.len();
            rendered.push_str(node.text());
            for (range, mark) in node.mark_runs() {
                if let Some(link) = &mark.link {
                    links.push((
                        rendered[base + range.start..base + range.end].to_owned(),
                        link.url.to_string(),
                    ));
                }
            }
        }
        assert_eq!(rendered, input);
        assert_eq!(
            links,
            vec![(
                "https://github.com/RMvdesi/obsidian-prism".to_owned(),
                "https://github.com/RMvdesi/obsidian-prism".to_owned(),
            )]
        );

        // Direct CJK after URL (no punctuation), balanced parens, quotes, multiple URLs,
        // localhost, IPv6, percent-encoded CJK, and `www.` autolinks.
        for (raw, expected) in [
            (
                "参考https://github.com/RMvdesi/obsidian-prism高度不要太高",
                "参考<https://github.com/RMvdesi/obsidian-prism>高度不要太高",
            ),
            (
                "(https://en.wikipedia.org/wiki/Rust_(programming_language))的文档",
                "(<https://en.wikipedia.org/wiki/Rust_(programming_language)>)的文档",
            ),
            (
                "参考https://example.com/a.然后看https://example.com/b。",
                "参考<https://example.com/a>.然后看<https://example.com/b>。",
            ),
            (
                "看\"https://example.com/a\"和'https://example.com/b'。",
                "看\"<https://example.com/a>\"和'<https://example.com/b>'。",
            ),
            (
                "本地http://localhost:8787/api，以及http://[::1]:8080/health，测试",
                "本地<http://localhost:8787/api>，以及<http://[::1]:8080/health>，测试",
            ),
            (
                "中文编码https://zh.wikipedia.org/wiki/%E4%B8%AD%E6%96%87，说明",
                "中文编码<https://zh.wikipedia.org/wiki/%E4%B8%AD%E6%96%87>，说明",
            ),
            (
                "详情见 www.github.com/RMvdesi/obsidian-prism，高度不要太高",
                "详情见 [www.github.com/RMvdesi/obsidian-prism](<http://www.github.com/RMvdesi/obsidian-prism>)，高度不要太高",
            ),
            (
                "花了$5，参考https://example.com/a，共$10",
                "花了$5，参考<https://example.com/a>，共$10",
            ),
            (
                "条件a<b，参考https://example.com/a，c>d",
                "条件a<b，参考<https://example.com/a>，c>d",
            ),
            (
                "[参考https://github.com/RMvdesi/obsidian-prism，看看]",
                "[参考<https://github.com/RMvdesi/obsidian-prism>，看看]",
            ),
            (
                "| 参考https://example.com/a，说明 | 备注 |",
                "| 参考<https://example.com/a>，说明 | 备注 |",
            ),
            (
                "第一行https://example.com/a，说明\n第二行https://example.com/b。",
                "第一行<https://example.com/a>，说明  \n第二行<https://example.com/b>。",
            ),
        ] {
            assert_eq!(super::format_chat_markdown(raw), expected, "{raw}");
        }
    }

    #[test]
    fn delimit_bare_urls_preserves_code_links_html_math_and_ascii_prose() {
        for unchanged in [
            "See https://github.com/RMvdesi/obsidian-prism for details.",
            "材质参考 https://github.com/RMvdesi/obsidian-prism 高度不要太高",
            "代码`https://github.com/RMvdesi/obsidian-prism，原样`说明",
            "```text\nhttps://github.com/RMvdesi/obsidian-prism，原样\n```",
            "$$\nhttps://example.com/a，原样\n$$",
            "公式$\\text{https://example.com/a}$，说明",
            "[参考](https://github.com/RMvdesi/obsidian-prism)，高度不要太高",
            "[https://example.com/a，标题](https://example.com/a)",
            "[![徽章](https://example.com/a.svg)](https://example.com/b)，说明",
            "<https://github.com/RMvdesi/obsidian-prism>，高度不要太高",
            "<https://zh.wikipedia.org/wiki/中文>，说明",
            "<a href=\"https://example.com/a\">中文链接</a>",
            "[ref]: https://example.com/a \"中文\"",
            "输入https://或者http://开头",
        ] {
            let result = super::delimit_bare_urls(unchanged);
            assert!(
                matches!(result, std::borrow::Cow::Borrowed(_)),
                "expected unchanged borrowed output for: {unchanged}, got: {result}"
            );
            assert_eq!(result, unchanged);
        }
    }

    #[test]
    fn in_flight_message_and_thought_with_id_finish_above_steered_user_bubble() {
        use super::{MessageDetails, SteerStatus};

        let mut chat = Chat::default();
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "原始提问".into(),
            None,
        ));
        let thought_id = Some("thought-1".to_owned());
        let msg_1 = Some("msg-1".to_owned());
        let msg_2 = Some("msg-2".to_owned());

        chat.message(RoleInChat::Thought, thought_id.clone(), "先分析".into());
        chat.message(
            RoleInChat::Agent,
            msg_1.clone(),
            "重点负责**关键技术预".into(),
        );
        // Mid-sentence steer arrives before msg-1 finishes.
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "补充明年规划".into(),
            Some(MessageDetails {
                steer: Some(SteerStatus::Confirmed),
                ..MessageDetails::default()
            }),
        ));

        // Remaining deltas of thought-1 and msg-1 must append above the steer bubble.
        chat.message(RoleInChat::Thought, thought_id, "完仓库".into());
        chat.message(RoleInChat::Agent, msg_1, "研**。".into());
        // Post-steer reply has a new message_id and appears below the steer bubble.
        chat.message(
            RoleInChat::Agent,
            msg_2.clone(),
            "收到规划，重新拆分。".into(),
        );
        // A non-steered user message starts a new turn boundary even if an ID repeats.
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "下一轮提问".into(),
            None,
        ));
        chat.message(RoleInChat::Agent, msg_2, "下一轮回复".into());

        assert!(matches!(
            &chat.entries[..],
            [
                Entry::Message(RoleInChat::User, None, q0, None),
                Entry::Thought { text: t0, .. },
                Entry::Message(RoleInChat::Agent, Some(id1), a1, None),
                Entry::Message(RoleInChat::User, None, steer, Some(d)),
                Entry::Message(RoleInChat::Agent, Some(id2), a2, None),
                Entry::Message(RoleInChat::User, None, q1, None),
                Entry::Message(RoleInChat::Agent, Some(id3), a3, None),
            ]
                if q0 == "原始提问"
                    && t0 == "先分析完仓库"
                    && id1 == "msg-1"
                    && a1 == "重点负责**关键技术预研**。"
                    && steer == "补充明年规划"
                    && d.steer == Some(SteerStatus::Confirmed)
                    && id2 == "msg-2"
                    && a2 == "收到规划，重新拆分。"
                    && q1 == "下一轮提问"
                    && id3 == "msg-2"
                    && a3 == "下一轮回复"
        ));
    }

    #[test]
    fn consecutive_idless_user_chunks_do_not_merge_command_with_next_message() {
        use agent_client_protocol::v1::schema::{ContentChunk, SessionUpdate};

        let mut chat = Chat {
            core: yi_session::Session::new(super::Phase::Connecting),
            ..Chat::default()
        };
        chat.update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "/compact".into(),
        )));
        chat.update(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "扫码互动怎么跟运维值守放一块了".into(),
        )));

        let users: Vec<&str> = chat
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Message(RoleInChat::User, _, text, _) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, vec!["/compact", "扫码互动怎么跟运维值守放一块了"]);

        super::insert_silent_compact_completions(&mut chat.entries);
        assert!(matches!(
            &chat.entries[..],
            [
                Entry::Message(RoleInChat::User, None, u1, None),
                Entry::Message(RoleInChat::Agent, None, a1, None),
                Entry::Message(RoleInChat::User, None, u2, None),
            ] if u1 == "/compact"
                && a1 == crate::acp::COMPACT_COMPLETED_MESSAGE
                && u2 == "扫码互动怎么跟运维值守放一块了"
        ));

        // Idempotent when called again or when a backend already provided a reply.
        super::insert_silent_compact_completions(&mut chat.entries);
        assert_eq!(chat.entries.len(), 3);
    }
}
