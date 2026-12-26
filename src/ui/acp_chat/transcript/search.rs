use super::*;

// Only snapshot searchable fields. The foreground owns the transcript and
// does not have to clone tool payloads or images to hand work to the worker.
#[derive(Clone)]
enum SearchRow {
    Message(Arc<str>),
    Activity(Arc<[String]>),
    Empty,
}

impl SearchRow {
    fn new(
        row: &TranscriptRow,
        entries: &[Entry],
        tools: &HashMap<ToolCallId, Tool>,
        states: &HashMap<ToolCallId, subagents::AntigravitySubagentState>,
    ) -> Self {
        let TranscriptRow::Entries(range) = row else {
            return Self::Empty;
        };
        let mut fields = Vec::new();
        for entry in &entries[range.clone()] {
            match entry {
                Entry::Message(_, _, text, _) => return Self::Message(Arc::from(text.as_str())),
                Entry::Thought { text, .. } => fields.push(text.clone()),
                Entry::Tools { ids } => {
                    for id in ids {
                        let Some(tool) = tools.get(id) else { continue };
                        fields.push(tool.title.clone());
                        fields.extend(tool.name.clone());
                        fields.extend(tool.yi_action().map(str::to_owned));
                        tool.append_subagent_search_fields(states.get(id), &mut fields);
                    }
                }
            }
        }
        Self::Activity(fields.into())
    }

    fn count(&self, query: &regex::Regex) -> usize {
        match self {
            Self::Message(text) => query.find_iter(text).count(),
            Self::Activity(fields) => usize::from(fields.iter().any(|s| query.is_match(s))),
            Self::Empty => 0,
        }
    }
}

pub(super) fn matcher(query: &str) -> Option<regex::Regex> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    regex::RegexBuilder::new(&regex::escape(query))
        .case_insensitive(true)
        .build()
        .ok()
}

#[derive(Default)]
pub(in crate::ui::acp_chat) struct ChatSearch {
    rows: Vec<SearchRow>,
    // One cumulative count per matching row, even for very frequent words.
    hits: Vec<(usize, usize)>,
    pub(in crate::ui::acp_chat) cursor: usize,
    pub(in crate::ui::acp_chat) pending: Option<Task<()>>,
    pub(super) pattern: Option<regex::Regex>,
    pub(in crate::ui::acp_chat) query: String,
    slug: String,
    pending_step: isize,
}

impl ChatSearch {
    pub(in crate::ui::acp_chat) fn total(&self) -> usize {
        self.hits.last().map_or(0, |&(_, end)| end)
    }

    fn active(&self) -> Option<(usize, usize)> {
        let index = self.hits.partition_point(|&(_, end)| end <= self.cursor);
        let (row, _) = *self.hits.get(index)?;
        let start = if index == 0 {
            0
        } else {
            self.hits[index - 1].1
        };
        Some((row, self.cursor - start))
    }

    pub(in crate::ui::acp_chat) fn row_state(&self, row: usize) -> Option<bool> {
        let (active, _) = self.active()?;
        self.hits
            .binary_search_by_key(&row, |&(index, _)| index)
            .ok()
            .map(|_| active == row)
    }

    pub(super) fn occurrence(&self) -> usize {
        self.active().map_or(0, |(_, index)| index)
    }

    fn jump(&mut self, chat: &mut Chat, step: isize) -> bool {
        if self.hits.is_empty() && self.pending.is_some() {
            self.pending_step += step;
            return false;
        }
        let total = self.total();
        if total == 0 {
            return false;
        }
        self.cursor = (self.cursor as isize + step).rem_euclid(total as isize) as usize;
        let Some((row, _)) = self.active() else {
            return false;
        };
        if row >= chat.transcript.rows.len() {
            return false;
        }
        chat.reading = ReadingState::History;
        chat.transcript.scroll_to_row(row);
        true
    }
}

impl Transcript {
    pub(in crate::ui::acp_chat) fn invalidate_search(&mut self, row: usize) {
        if let Some(valid) = &mut self.search_valid_rows {
            *valid = (*valid).min(row);
        }
    }

    #[cfg(test)]
    pub(in crate::ui::acp_chat) fn search_rows(
        &self,
        entries: &[Entry],
        tools: &HashMap<ToolCallId, Tool>,
        query: &str,
    ) -> Vec<usize> {
        let Some(pattern) = matcher(query) else {
            return Vec::new();
        };
        let states = HashMap::new();
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                (SearchRow::new(row, entries, tools, &states).count(&pattern) > 0).then_some(index)
            })
            .collect()
    }
}

impl Chats {
    pub(in crate::ui::acp_chat) fn clear_search(&mut self) {
        if let Some(chat) = self.tasks.get_mut(&self.search.slug) {
            chat.transcript.search_valid_rows = None;
        }
        self.search = ChatSearch::default();
    }

    pub(in crate::ui) fn search_needs_update(&self, slug: &str) -> bool {
        self.search_open
            && self.tasks.get(slug).is_some_and(|chat| {
                let Some(valid) = chat.transcript.search_valid_rows else {
                    return !self.search.query.is_empty();
                };
                self.search.pending.is_none()
                    && (valid != chat.transcript.rows.len() || valid != self.search.rows.len())
            })
    }
}

impl Workspace {
    pub(in crate::ui) fn update_chat_search(&mut self, step: isize, cx: &mut Context<Self>) {
        if !self.chats.search_open {
            return;
        }
        let Some(session) = task(&self.view) else {
            return;
        };
        let Some(chat) = self.chats.tasks.get_mut(&session.slug) else {
            return;
        };
        let search = &mut self.chats.search;
        if step != 0 {
            if search.jump(chat, step) {
                self.chats.search_jump_seq = self.chats.search_jump_seq.wrapping_add(1);
            }
            return;
        }
        let query = self.chats.search_input.read(cx).value();
        let query = query.trim();
        if query.is_empty() {
            self.chats.clear_search();
            return;
        }
        let transcript = &mut chat.transcript;
        let new_query = query != search.query || transcript.search_valid_rows.is_none();
        if new_query {
            search.slug.clone_from(&session.slug);
            search.pending = None;
            search.query = query.to_owned();
            search.pattern = None;
            search.hits.clear();
            search.cursor = 0;
            search.pending_step = 0;
        }
        let dirty = transcript
            .search_valid_rows
            .unwrap_or(0)
            .min(search.rows.len())
            .min(transcript.rows.len());
        if !new_query
            && (search.pending.is_some()
                || (dirty == transcript.rows.len() && dirty == search.rows.len()))
        {
            return;
        }
        transcript.search_valid_rows = Some(transcript.rows.len());
        search.rows.truncate(dirty);
        search.rows.extend(
            transcript.rows[dirty..]
                .iter()
                .map(|row| SearchRow::new(row, &chat.entries, &chat.tools, &chat.subagent_states)),
        );
        let start = if new_query { 0 } else { dirty };
        let prefix = search.hits.partition_point(|&(row, _)| row < start);
        let mut total = search.hits[..prefix].last().map_or(0, |&(_, end)| end);
        let rows = search.rows[start..].to_vec();
        let pattern = search.pattern.clone();
        let query = query.to_owned();
        let slug = session.slug.clone();
        let generation = chat.generation;
        search.pending = Some(cx.spawn(async move |this, cx| {
            let owner = Arc::new(());
            let live = Arc::downgrade(&owner);
            let (pattern, hits) = cx
                .background_executor()
                .spawn(async move {
                    let pattern = pattern.or_else(|| matcher(&query));
                    let mut hits = Vec::new();
                    if let Some(pattern) = &pattern {
                        for (offset, row) in rows.iter().enumerate() {
                            if live.strong_count() == 0 {
                                break;
                            }
                            let count = row.count(pattern);
                            if count > 0 {
                                total += count;
                                hits.push((start + offset, total));
                            }
                        }
                    }
                    (pattern, hits)
                })
                .await;
            drop(owner);
            let _ = this.update(cx, |workspace, cx| {
                let chats = &mut workspace.chats;
                let search = &mut chats.search;
                search.pending = None;
                if task(&workspace.view).is_none_or(|s| s.slug != slug) {
                    chats.clear_search();
                    return;
                }
                let Some(chat) = chats.tasks.get_mut(&slug).filter(|chat| {
                    chat.generation == generation && chat.transcript.search_valid_rows.is_some()
                }) else {
                    chats.clear_search();
                    workspace.update_chat_search(0, cx);
                    cx.notify();
                    return;
                };
                search.pattern = pattern;
                search.hits.truncate(prefix);
                search.hits.extend(hits);
                search.cursor = search.cursor.min(search.total().saturating_sub(1));
                let step = std::mem::take(&mut search.pending_step);
                if (new_query || step != 0) && search.jump(chat, step) {
                    chats.search_jump_seq = chats.search_jump_seq.wrapping_add(1);
                }
                cx.notify();
            });
        }));
    }
}
