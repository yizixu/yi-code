use super::*;
use gpui::assets::IconName;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::Write as _,
    path::{Path, PathBuf},
};

const SCRATCH_NOTES_FILE: &str = "scratch-notes.json";
const SCRATCH_LIST_MAX_HEIGHT: f32 = 188.;
const SCRATCH_LIST_LANDING_MAX_HEIGHT: f32 = 132.;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ScratchNote {
    pub id: Uuid,
    pub text: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_session: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ScratchNotesData {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<String, Vec<ScratchNote>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub staged: BTreeMap<String, Vec<Uuid>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StashOutcome {
    Empty,
    Added(Uuid),
    PutBack,
}

fn normalize_note_text(raw: &str) -> String {
    let trimmed = raw.trim_matches(|c| matches!(c, '\r' | '\n'));
    if trimmed.trim().is_empty() {
        String::new()
    } else {
        trimmed.trim_end().to_owned()
    }
}

pub(super) fn single_line_preview(text: &str, max_chars: usize) -> String {
    let collapsed = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    short(&collapsed, max_chars)
}

impl ScratchNotesData {
    pub(crate) fn path(dir: &Path) -> PathBuf {
        dir.join(SCRATCH_NOTES_FILE)
    }

    pub(crate) fn load(dir: &Path) -> Self {
        let path = Self::path(dir);
        if !path.try_exists().unwrap_or(false) {
            return Self::default();
        }
        let mut loaded: Self = crate::command::read_json(&path).unwrap_or_default();
        loaded.normalize();
        loaded
    }

    pub(crate) fn save(&self, dir: &Path) -> anyhow::Result<()> {
        use anyhow::Context as _;
        std::fs::create_dir_all(dir)?;
        let path = Self::path(dir);
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(file.as_file_mut(), self)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&path)
            .context(t("Failed to save scratch notes", "无法保存随手记"))?;
        Ok(())
    }

    pub(crate) fn scope_for_session(library: &Library, slug: &str) -> Option<String> {
        let (project, workspace, session) = library.session_workspace(slug)?;
        if project.scratch {
            Some(format!("session:{}", session.slug))
        } else {
            Some(format!("workspace:{}", workspace.id))
        }
    }

    fn normalize(&mut self) {
        self.notes.retain(|_, list| {
            list.retain(|item| !item.text.trim().is_empty());
            !list.is_empty()
        });
        let all_ids: std::collections::HashSet<Uuid> = self
            .notes
            .values()
            .flat_map(|list| list.iter().map(|n| n.id))
            .collect();
        self.staged.retain(|_, ids| {
            ids.retain(|id| all_ids.contains(id));
            !ids.is_empty()
        });
    }

    pub(crate) fn list(&self, scope: &str) -> &[ScratchNote] {
        self.notes.get(scope).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn count(&self, scope: &str) -> usize {
        self.list(scope).len()
    }

    pub(crate) fn is_staged(&self, slug: &str, id: Uuid) -> bool {
        self.staged.get(slug).is_some_and(|ids| ids.contains(&id))
    }

    pub(crate) fn staged_in_scope(&self, scope: &str, slug: &str) -> Vec<Uuid> {
        let Some(ids) = self.staged.get(slug) else {
            return Vec::new();
        };
        let list = self.list(scope);
        ids.iter()
            .copied()
            .filter(|id| list.iter().any(|note| note.id == *id))
            .collect()
    }

    pub(crate) fn next_unstaged(&self, scope: &str, slug: &str) -> Option<(usize, &ScratchNote)> {
        self.list(scope)
            .iter()
            .enumerate()
            .find(|(_, note)| !self.is_staged(slug, note.id))
    }

    pub(crate) fn add(
        &mut self,
        scope: &str,
        raw_text: &str,
        source_session: Option<&str>,
    ) -> Option<Uuid> {
        let text = normalize_note_text(raw_text);
        if text.is_empty() {
            return None;
        }
        let id = Uuid::new_v4();
        self.notes
            .entry(scope.to_owned())
            .or_default()
            .push(ScratchNote {
                id,
                text,
                created_at: chrono::Utc::now(),
                source_session: source_session.map(str::to_owned),
            });
        Some(id)
    }

    pub(crate) fn update_text(&mut self, scope: &str, id: Uuid, raw_text: &str) -> bool {
        let text = normalize_note_text(raw_text);
        if text.is_empty() {
            return false;
        }
        let Some(note) = self
            .notes
            .get_mut(scope)
            .and_then(|list| list.iter_mut().find(|n| n.id == id))
        else {
            return false;
        };
        if note.text == text {
            return false;
        }
        note.text = text;
        true
    }

    pub(crate) fn remove(&mut self, scope: &str, id: Uuid) -> Option<ScratchNote> {
        let list = self.notes.get_mut(scope)?;
        let idx = list.iter().position(|n| n.id == id)?;
        let removed = list.remove(idx);
        if list.is_empty() {
            self.notes.remove(scope);
        }
        self.staged.retain(|_, ids| {
            ids.retain(|staged_id| *staged_id != id);
            !ids.is_empty()
        });
        Some(removed)
    }

    pub(crate) fn move_to_front(&mut self, scope: &str, id: Uuid) -> bool {
        let Some(list) = self.notes.get_mut(scope) else {
            return false;
        };
        let Some(idx) = list.iter().position(|n| n.id == id) else {
            return false;
        };
        if idx == 0 {
            return false;
        }
        let item = list.remove(idx);
        list.insert(0, item);
        true
    }

    pub(crate) fn reorder(&mut self, scope: &str, from_id: Uuid, to_id: Uuid) -> bool {
        if from_id == to_id {
            return false;
        }
        let Some(list) = self.notes.get_mut(scope) else {
            return false;
        };
        let (Some(from), Some(to)) = (
            list.iter().position(|n| n.id == from_id),
            list.iter().position(|n| n.id == to_id),
        ) else {
            return false;
        };
        if from == to {
            return false;
        }
        let item = list.remove(from);
        list.insert(to, item);
        true
    }

    pub(crate) fn stage_note(&mut self, scope: &str, slug: &str, id: Uuid) -> Option<String> {
        let text = self
            .list(scope)
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.text.clone())?;
        let staged = self.staged.entry(slug.to_owned()).or_default();
        if !staged.contains(&id) {
            staged.push(id);
        }
        Some(text)
    }

    pub(crate) fn unstage_all(&mut self, slug: &str) -> bool {
        self.staged.remove(slug).is_some_and(|ids| !ids.is_empty())
    }

    pub(crate) fn on_composer_text_changed(&mut self, slug: &str, text: &str) -> bool {
        if text.trim().is_empty() {
            self.unstage_all(slug)
        } else {
            false
        }
    }

    pub(crate) fn stash_or_put_back(
        &mut self,
        scope: &str,
        slug: &str,
        current_text: &str,
        source_session: Option<&str>,
    ) -> StashOutcome {
        let normalized = normalize_note_text(current_text);
        if normalized.is_empty() {
            return if self.unstage_all(slug) {
                StashOutcome::PutBack
            } else {
                StashOutcome::Empty
            };
        }
        let staged_ids = self.staged_in_scope(scope, slug);
        if let [only_id] = staged_ids.as_slice() {
            let _ = self.update_text(scope, *only_id, &normalized);
            self.unstage_all(slug);
            return StashOutcome::PutBack;
        }
        if staged_ids.len() > 1 {
            let joined = staged_ids
                .iter()
                .filter_map(|id| self.list(scope).iter().find(|n| n.id == *id))
                .map(|n| n.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            if normalize_note_text(&joined) == normalized {
                self.unstage_all(slug);
                return StashOutcome::PutBack;
            }
            // User modified the merged text: preserve original notes and save the new text,
            // or update first & keep nothing lost. Unlinking and adding as a new note would
            // duplicate, so if they only edited slightly, updating first and removing merged
            // vs keeping originals: safest is unstage originals ONLY when PutBackStaged is
            // explicitly clicked; for Alt+S on modified multi-note text, update first note
            // and remove the merged extras so it collapses into the single edited note cleanly.
            let first = staged_ids[0];
            let _ = self.update_text(scope, first, &normalized);
            for extra in &staged_ids[1..] {
                let _ = self.remove(scope, *extra);
            }
            self.unstage_all(slug);
            return StashOutcome::PutBack;
        }
        self.unstage_all(slug);
        match self.add(scope, &normalized, source_session) {
            Some(id) => StashOutcome::Added(id),
            None => StashOutcome::Empty,
        }
    }

    pub(crate) fn consume_staged(&mut self, scope: &str, slug: &str) -> usize {
        let Some(ids) = self.staged.remove(slug) else {
            return 0;
        };
        let mut consumed = 0usize;
        if let Some(list) = self.notes.get_mut(scope) {
            let before = list.len();
            list.retain(|note| !ids.contains(&note.id));
            consumed = before.saturating_sub(list.len());
            if list.is_empty() {
                self.notes.remove(scope);
            }
        }
        if consumed > 0 {
            self.staged.retain(|_, other_ids| {
                other_ids.retain(|id| !ids.contains(id));
                !other_ids.is_empty()
            });
        }
        consumed
    }
}

#[derive(Clone, Debug)]
pub(in crate::ui) enum ScratchAction {
    Toggle(ChatSurface),
    OpenQuickAdd(ChatSurface),
    SubmitQuickAdd(ChatSurface),
    StashComposer(ChatSurface),
    BringNext(ChatSurface),
    BringNote(ChatSurface, Uuid),
    PutBackStaged(ChatSurface),
    UnlinkStaged(ChatSurface),
    StartEdit(ChatSurface, Uuid),
    SaveEdit(ChatSurface),
    CancelEdit(ChatSurface),
    MoveToFront(ChatSurface, Uuid),
    Reorder(String, Uuid, Uuid),
    Delete(ChatSurface, Uuid),
}

pub(in crate::ui) struct ScratchNotesState {
    pub(super) data: ScratchNotesData,
    expanded: [bool; 2],
    pub(super) quick_inputs: [Entity<TextareaState>; 2],
    editing: Option<(ChatSurface, String, Uuid)>,
    pub(super) edit_input: Entity<TextareaState>,
    return_focus: [Option<FocusHandle>; 2],
}

impl ScratchNotesState {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let make_quick_input = |surface: ChatSurface,
                                w: &mut Window,
                                cx: &mut Context<Workspace>| {
            let input = cx.new(|cx| {
                TextareaState::new(w, cx)
                    .auto_grow(1, 3)
                    .submit_on_enter(true)
                    .placeholder(t(
                        "Jot down a new idea, Enter to add (Shift+Enter for newline)…",
                        "随手记下新想法，Enter 添加（Shift+Enter 换行）…",
                    ))
            });
            cx.subscribe_in(&input, w, move |s, _, event: &InputEvent, w, cx| {
                match event {
                    InputEvent::PressEnter {
                        shift: false,
                        secondary: false,
                    } => {
                        s.handle_scratch_action(ScratchAction::SubmitQuickAdd(surface), w, cx);
                    }
                    InputEvent::PressEnter { shift: true, .. } => {
                        let entity = s.chats.scratch_notes.quick_inputs[surface.index()].clone();
                        entity.update(cx, |input, cx| {
                            composer::continue_markdown_list_on_enter(input, w, cx);
                        });
                    }
                    _ => {}
                }
                cx.notify();
            })
            .detach();
            input
        };

        let main_quick = make_quick_input(ChatSurface::Main, w, cx);
        let side_quick = make_quick_input(ChatSurface::Side, w, cx);

        let edit_input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(1, 4)
                .submit_on_enter(true)
                .placeholder(t("Edit note…", "修改随手记…"))
        });
        cx.subscribe_in(&edit_input, w, |s, _, event: &InputEvent, w, cx| {
            match event {
                InputEvent::PressEnter {
                    shift: false,
                    secondary: false,
                } => {
                    if let Some((surface, _, _)) = s.chats.scratch_notes.editing {
                        s.handle_scratch_action(ScratchAction::SaveEdit(surface), w, cx);
                    }
                }
                InputEvent::PressEnter { shift: true, .. } => {
                    let entity = s.chats.scratch_notes.edit_input.clone();
                    entity.update(cx, |input, cx| {
                        composer::continue_markdown_list_on_enter(input, w, cx);
                    });
                }
                _ => {}
            }
            cx.notify();
        })
        .detach();

        Self {
            data: ScratchNotesData::default(),
            expanded: [false, false],
            quick_inputs: [main_quick, side_quick],
            editing: None,
            edit_input,
            return_focus: [None, None],
        }
    }

    pub(super) fn is_expanded(&self, surface: ChatSurface) -> bool {
        self.expanded[surface.index()]
    }

    pub(in crate::ui) fn any_expanded(&self) -> bool {
        self.expanded.iter().any(|&open| open)
    }

    pub(super) fn consume_staged_for_session(
        &mut self,
        library: &Library,
        slug: &str,
        save_dir: Option<&Path>,
    ) {
        if let Some(scope) = ScratchNotesData::scope_for_session(library, slug)
            && self.data.consume_staged(&scope, slug) > 0
            && let Some(dir) = save_dir
        {
            let _ = self.data.save(dir);
        }
    }

    pub(super) fn set_expanded(&mut self, surface: ChatSurface, open: bool) {
        self.expanded[surface.index()] = open;
        if !open
            && self
                .editing
                .as_ref()
                .is_some_and(|(edit_surface, _, _)| *edit_surface == surface)
        {
            self.editing = None;
        }
    }

    pub(in crate::ui) fn is_input_focused(&self, w: &Window, cx: &App) -> Option<ChatSurface> {
        if self
            .editing
            .as_ref()
            .is_some_and(|_| self.edit_input.focus_handle(cx).is_focused(w))
        {
            return self.editing.as_ref().map(|(surface, _, _)| *surface);
        }
        [ChatSurface::Main, ChatSurface::Side]
            .into_iter()
            .find(|surface| {
                self.quick_inputs[surface.index()]
                    .focus_handle(cx)
                    .is_focused(w)
            })
    }
}

impl Workspace {
    pub(in crate::ui) fn load_scratch_notes(&mut self) {
        if self.connection.is_none() {
            self.chats.scratch_notes.data = ScratchNotesData::load(&self.ui_state_dir);
        }
    }

    pub(super) fn save_scratch_notes(&self) {
        if self.connection.is_none() {
            let _ = self.chats.scratch_notes.data.save(&self.ui_state_dir);
        }
    }

    pub(super) fn scratch_scope_for_surface(
        &self,
        surface: ChatSurface,
    ) -> Option<(String, String)> {
        let task = self.chat_surface_task(surface)?;
        let slug = task.slug.clone();
        let scope = ScratchNotesData::scope_for_session(&self.view.library, &slug)?;
        Some((scope, slug))
    }

    pub(super) fn sync_scratch_on_composer_change(&mut self, surface: ChatSurface, cx: &App) {
        let Some(task) = self.chat_surface_task(surface) else {
            return;
        };
        let slug = task.slug.clone();
        let value = self.chat_surface_input(surface).read(cx).value();
        if self
            .chats
            .scratch_notes
            .data
            .on_composer_text_changed(&slug, &value)
        {
            self.save_scratch_notes();
        }
    }

    pub(super) fn consume_staged_scratch_notes(&mut self, slug: &str) {
        let Some(scope) = ScratchNotesData::scope_for_session(&self.view.library, slug) else {
            return;
        };
        if self.chats.scratch_notes.data.consume_staged(&scope, slug) > 0 {
            self.save_scratch_notes();
        }
    }

    pub(super) fn active_scratch_surface(&self, w: &Window, cx: &App) -> Option<ChatSurface> {
        if let Some(surface) = self.chats.scratch_notes.is_input_focused(w, cx) {
            return Some(surface);
        }
        if self.chats.side_input.focus_handle(cx).is_focused(w)
            && self.active_side_chat_session().is_some()
        {
            return Some(ChatSurface::Side);
        }
        if self.view.library.active_group().is_some() {
            return None;
        }
        if task(&self.view).is_some() {
            Some(ChatSurface::Main)
        } else if self.active_side_chat_session().is_some() {
            Some(ChatSurface::Side)
        } else {
            None
        }
    }

    pub(in crate::ui) fn handle_scratch_escape(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some((surface, _, _)) = self.chats.scratch_notes.editing.clone() {
            self.chats.scratch_notes.editing = None;
            self.chats.scratch_notes.quick_inputs[surface.index()]
                .focus_handle(cx)
                .focus(w, cx);
            cx.notify();
            return true;
        }
        if let Some(surface) = self.chats.scratch_notes.is_input_focused(w, cx) {
            self.collapse_scratch_surface(surface, true, w, cx);
            return true;
        }
        for surface in [ChatSurface::Side, ChatSurface::Main] {
            if self.chats.scratch_notes.is_expanded(surface) {
                self.collapse_scratch_surface(surface, false, w, cx);
                return true;
            }
        }
        false
    }

    fn collapse_scratch_surface(
        &mut self,
        surface: ChatSurface,
        restore_focus: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chats.scratch_notes.set_expanded(surface, false);
        let prev = self.chats.scratch_notes.return_focus[surface.index()].take();
        if restore_focus {
            if let Some(handle) = prev {
                handle.focus(w, cx);
            } else {
                self.chat_surface_input(surface)
                    .focus_handle(cx)
                    .focus(w, cx);
            }
        }
        cx.notify();
    }

    pub(in crate::ui) fn toggle_scratchpad_shortcut(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.form.is_some() || self.image_preview.is_some() {
            return;
        }
        let Some(surface) = self.active_scratch_surface(w, cx) else {
            return;
        };
        let quick_focused = self.chats.scratch_notes.quick_inputs[surface.index()]
            .focus_handle(cx)
            .is_focused(w);
        if self.chats.scratch_notes.is_expanded(surface) && quick_focused {
            self.collapse_scratch_surface(surface, true, w, cx);
            return;
        }
        if surface == ChatSurface::Main {
            self.panels.expanded = false;
        }
        if !quick_focused {
            self.chats.scratch_notes.return_focus[surface.index()] = w.focused(cx);
        }
        self.handle_scratch_action(ScratchAction::OpenQuickAdd(surface), w, cx);
    }

    pub(in crate::ui) fn stash_composer_shortcut(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.form.is_some() || self.image_preview.is_some() {
            return;
        }
        let Some(surface) = self.active_scratch_surface(w, cx) else {
            return;
        };
        let composer_text = self.chat_surface_input(surface).read(cx).value();
        if composer_text.trim().is_empty() {
            if surface == ChatSurface::Main {
                self.panels.expanded = false;
            }
            self.chats.scratch_notes.return_focus[surface.index()] = w.focused(cx);
            self.handle_scratch_action(ScratchAction::OpenQuickAdd(surface), w, cx);
        } else {
            self.handle_scratch_action(ScratchAction::StashComposer(surface), w, cx);
        }
    }

    pub(in crate::ui) fn pop_scratchpad_shortcut(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.form.is_some() || self.image_preview.is_some() {
            return;
        }
        let Some(surface) = self.active_scratch_surface(w, cx) else {
            return;
        };
        if surface == ChatSurface::Main {
            self.panels.expanded = false;
        }
        self.handle_scratch_action(ScratchAction::BringNext(surface), w, cx);
    }

    fn set_surface_composer_text(
        &mut self,
        surface: ChatSurface,
        slug: &str,
        text: &str,
        focus: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.chat_surface_input(surface).clone();
        input.update(cx, |i, cx| {
            references::restore(i, text, w, cx);
            if focus {
                i.focus(w, cx);
            }
        });
        if surface == ChatSurface::Side {
            self.persist_side_draft(cx);
        } else if self.connection.is_some() {
            if let Some(chat) = self.chats.tasks.get_mut(slug) {
                chat.draft = text.to_owned();
            }
        } else if task(&self.view).is_some_and(|t| t.slug == slug) {
            self.persist_active_draft(cx);
        }
    }

    fn surface_can_accept_draft(&self, slug: &str, cx: &App) -> bool {
        let busy = self.is_processing() || self.form.is_some() || self.connected_chat_busy(cx);
        if busy {
            return false;
        }
        let Some((_, _, task)) = self.view.library.session_workspace(slug) else {
            return false;
        };
        let provider_available =
            self.connection.is_some() || self.settings.can_use_provider(task.agent);
        if !provider_available {
            return false;
        }
        self.chats
            .tasks
            .get(slug)
            .is_some_and(|chat| chat.core.phase.accepts_draft())
    }

    fn bring_note_into_surface(
        &mut self,
        surface: ChatSurface,
        scope: &str,
        slug: &str,
        note_id: Uuid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.surface_can_accept_draft(slug, cx) {
            return;
        }
        if self.chats.scratch_notes.data.is_staged(slug, note_id) {
            self.chat_surface_input(surface)
                .focus_handle(cx)
                .focus(w, cx);
            return;
        }
        let Some(note_text) = self
            .chats
            .scratch_notes
            .data
            .stage_note(scope, slug, note_id)
        else {
            return;
        };
        self.save_scratch_notes();
        self.chats.close_popup_for(surface);
        let current = self
            .chat_surface_input(surface)
            .read(cx)
            .value()
            .to_string();
        let combined = if current.trim().is_empty() {
            note_text
        } else {
            format!("{}\n\n{note_text}", current.trim_end())
        };
        self.set_surface_composer_text(surface, slug, &combined, true, w, cx);
        cx.notify();
    }

    pub(super) fn handle_scratch_action(
        &mut self,
        action: ScratchAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ScratchAction::Toggle(surface) => {
                let next = !self.chats.scratch_notes.is_expanded(surface);
                self.chats.scratch_notes.set_expanded(surface, next);
                if next {
                    let Some((scope, _)) = self.scratch_scope_for_surface(surface) else {
                        return;
                    };
                    if self.chats.scratch_notes.data.count(&scope) == 0 {
                        self.chats.scratch_notes.quick_inputs[surface.index()]
                            .focus_handle(cx)
                            .focus(w, cx);
                    }
                }
                cx.notify();
            }
            ScratchAction::OpenQuickAdd(surface) => {
                self.chats.scratch_notes.set_expanded(surface, true);
                self.chats.scratch_notes.quick_inputs[surface.index()]
                    .focus_handle(cx)
                    .focus(w, cx);
                cx.notify();
            }
            ScratchAction::SubmitQuickAdd(surface) => {
                let Some((scope, slug)) = self.scratch_scope_for_surface(surface) else {
                    return;
                };
                let quick = self.chats.scratch_notes.quick_inputs[surface.index()].clone();
                let raw = quick.read(cx).value().to_string();
                if self
                    .chats
                    .scratch_notes
                    .data
                    .add(&scope, &raw, Some(&slug))
                    .is_some()
                {
                    self.save_scratch_notes();
                    quick.update(cx, |input, cx| {
                        input.set_value("", w, cx);
                        input.focus(w, cx);
                    });
                    cx.notify();
                }
            }
            ScratchAction::StashComposer(surface) => {
                let Some((scope, slug)) = self.scratch_scope_for_surface(surface) else {
                    return;
                };
                if !self.surface_can_accept_draft(&slug, cx) {
                    return;
                }
                let text = self
                    .chat_surface_input(surface)
                    .read(cx)
                    .value()
                    .to_string();
                let outcome = self.chats.scratch_notes.data.stash_or_put_back(
                    &scope,
                    &slug,
                    &text,
                    Some(&slug),
                );
                if matches!(outcome, StashOutcome::Empty) {
                    return;
                }
                self.save_scratch_notes();
                self.chats.close_popup_for(surface);
                self.set_surface_composer_text(surface, &slug, "", true, w, cx);
                let msg = match outcome {
                    StashOutcome::Added(_) => t("Saved to scratchpad", "已暂存到随手记"),
                    StashOutcome::PutBack => t("Returned to scratchpad", "已退回随手记"),
                    StashOutcome::Empty => unreachable!(),
                };
                self.push_notice(notices::NoticeLevel::Info, msg, cx);
                cx.notify();
            }
            ScratchAction::BringNext(surface) => {
                let Some((scope, slug)) = self.scratch_scope_for_surface(surface) else {
                    return;
                };
                let Some((_, next)) = self.chats.scratch_notes.data.next_unstaged(&scope, &slug)
                else {
                    return;
                };
                let id = next.id;
                self.bring_note_into_surface(surface, &scope, &slug, id, w, cx);
            }
            ScratchAction::BringNote(surface, id) => {
                let Some((scope, slug)) = self.scratch_scope_for_surface(surface) else {
                    return;
                };
                self.bring_note_into_surface(surface, &scope, &slug, id, w, cx);
            }
            ScratchAction::PutBackStaged(surface) => {
                let Some((scope, slug)) = self.scratch_scope_for_surface(surface) else {
                    return;
                };
                if !self.surface_can_accept_draft(&slug, cx) {
                    return;
                }
                let staged_ids = self.chats.scratch_notes.data.staged_in_scope(&scope, &slug);
                if staged_ids.is_empty() {
                    return;
                }
                let current = self
                    .chat_surface_input(surface)
                    .read(cx)
                    .value()
                    .to_string();
                if let [only_id] = staged_ids.as_slice()
                    && !current.trim().is_empty()
                {
                    let _ = self
                        .chats
                        .scratch_notes
                        .data
                        .update_text(&scope, *only_id, &current);
                }
                self.chats.scratch_notes.data.unstage_all(&slug);
                self.save_scratch_notes();
                self.chats.close_popup_for(surface);
                self.set_surface_composer_text(surface, &slug, "", true, w, cx);
                cx.notify();
            }
            ScratchAction::UnlinkStaged(surface) => {
                let Some((_, slug)) = self.scratch_scope_for_surface(surface) else {
                    return;
                };
                if self.chats.scratch_notes.data.unstage_all(&slug) {
                    self.save_scratch_notes();
                    cx.notify();
                }
            }
            ScratchAction::StartEdit(surface, id) => {
                let Some((scope, _)) = self.scratch_scope_for_surface(surface) else {
                    return;
                };
                let Some(existing) = self
                    .chats
                    .scratch_notes
                    .data
                    .list(&scope)
                    .iter()
                    .find(|n| n.id == id)
                    .map(|n| n.text.clone())
                else {
                    return;
                };
                self.chats.scratch_notes.set_expanded(surface, true);
                self.chats.scratch_notes.editing = Some((surface, scope, id));
                self.chats.scratch_notes.edit_input.update(cx, |input, cx| {
                    input.set_value(existing, w, cx);
                    input.focus(w, cx);
                });
                cx.notify();
            }
            ScratchAction::SaveEdit(surface) => {
                let Some((edit_surface, scope, id)) = self.chats.scratch_notes.editing.clone()
                else {
                    return;
                };
                if edit_surface != surface {
                    return;
                }
                let updated = self
                    .chats
                    .scratch_notes
                    .edit_input
                    .read(cx)
                    .value()
                    .to_string();
                if updated.trim().is_empty() {
                    return;
                }
                if self
                    .chats
                    .scratch_notes
                    .data
                    .update_text(&scope, id, &updated)
                {
                    self.save_scratch_notes();
                }
                self.chats.scratch_notes.editing = None;
                cx.notify();
            }
            ScratchAction::CancelEdit(surface) => {
                if self
                    .chats
                    .scratch_notes
                    .editing
                    .as_ref()
                    .is_some_and(|(s, _, _)| *s == surface)
                {
                    self.chats.scratch_notes.editing = None;
                    cx.notify();
                }
            }
            ScratchAction::MoveToFront(surface, id) => {
                let Some((scope, _)) = self.scratch_scope_for_surface(surface) else {
                    return;
                };
                if self.chats.scratch_notes.data.move_to_front(&scope, id) {
                    self.save_scratch_notes();
                    cx.notify();
                }
            }
            ScratchAction::Reorder(scope, from_id, to_id) => {
                if self
                    .chats
                    .scratch_notes
                    .data
                    .reorder(&scope, from_id, to_id)
                {
                    self.save_scratch_notes();
                    cx.notify();
                }
            }
            ScratchAction::Delete(surface, id) => {
                let Some((scope, _)) = self.scratch_scope_for_surface(surface) else {
                    return;
                };
                if self.chats.scratch_notes.data.remove(&scope, id).is_some() {
                    if self
                        .chats
                        .scratch_notes
                        .editing
                        .as_ref()
                        .is_some_and(|(_, _, edit_id)| *edit_id == id)
                    {
                        self.chats.scratch_notes.editing = None;
                    }
                    self.save_scratch_notes();
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn scratch_toolbar_button(
        &self,
        task: &Conversation,
        surface: ChatSurface,
        disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let count = ScratchNotesData::scope_for_session(&self.view.library, &task.slug)
            .map_or(0, |scope| self.chats.scratch_notes.data.count(&scope));
        let expanded = self.chats.scratch_notes.is_expanded(surface);
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let shortcut = if cfg!(target_os = "macos") {
            "⌘⇧N"
        } else {
            "Ctrl+Shift+N"
        };
        let tip = if count == 0 {
            tf!(
                "Scratchpad · Jot down ideas while session runs ({shortcut})",
                "随手记 · 会话运行时随时记下新想法（{shortcut}）"
            )
        } else {
            tf!(
                "Scratchpad · {count} pending ({shortcut})",
                "随手记 · {count} 条待验证后实现（{shortcut}）"
            )
        };
        let action = Click::Chat(ChatAction::Scratch(ScratchAction::Toggle(surface)));
        if count == 0 {
            Button::new(surface.id("chat-scratchpad-toggle"))
                .ghost()
                .icon(IconName::FilePenLine)
                .size(px(30.))
                .rounded(px(8.))
                .when(expanded, |b| b.bg(surfaces.tint))
                .accessibility_label(t("Scratchpad", "随手记"))
                .tooltip(tip)
                .disabled(disabled)
                .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
                .into_any_element()
        } else {
            let active_fg = cx.theme().ring;
            Button::new(surface.id("chat-scratchpad-toggle"))
                .ghost()
                .small()
                .h(px(28.))
                .px_2()
                .rounded(px(8.))
                .border_1()
                .border_color(if expanded {
                    surfaces.accent_edge
                } else {
                    transparent_black()
                })
                .bg(if expanded {
                    surfaces.tint
                } else {
                    active_fg.opacity(0.10)
                })
                .accessibility_label(tf!("Scratchpad ({count})", "随手记（{count} 条）"))
                .tooltip(tip)
                .disabled(disabled)
                .child(
                    row()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(active_fg)
                        .child(Icon::new(IconName::FilePenLine).with_size(px(14.)))
                        .child(count.to_string()),
                )
                .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
                .into_any_element()
        }
    }

    pub(super) fn scratch_stash_button(
        &self,
        task: &Conversation,
        surface: ChatSurface,
        has_text: bool,
        can_type: bool,
        cx: &Context<Self>,
    ) -> Option<Button> {
        if !has_text {
            return None;
        }
        let scope = ScratchNotesData::scope_for_session(&self.view.library, &task.slug)?;
        let staged_count = self
            .chats
            .scratch_notes
            .data
            .staged_in_scope(&scope, &task.slug)
            .len();
        let (icon, label, tip) = if staged_count > 0 {
            (
                IconName::RotateCcw,
                t("Return to scratchpad", "退回随手记"),
                t(
                    "Return staged note to scratchpad and clear input (Alt+S)",
                    "退回随手记并清空输入框（Alt+S）",
                ),
            )
        } else {
            (
                IconName::FilePenLine,
                t("Save to scratchpad", "暂存到随手记"),
                t(
                    "Save current input to scratchpad for later (Alt+S)",
                    "将当前输入暂存到随手记，等验证通过后再做（Alt+S）",
                ),
            )
        };
        let action = Click::Chat(ChatAction::Scratch(ScratchAction::StashComposer(surface)));
        Some(
            Button::new(surface.id("chat-stash-scratchpad"))
                .ghost()
                .icon(icon)
                .size(px(32.))
                .rounded(px(8.))
                .accessibility_label(label)
                .tooltip(tip)
                .disabled(!can_type)
                .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx))),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn scratch_notes_card(
        &self,
        task: &Conversation,
        surface: ChatSurface,
        chat: Option<&Chat>,
        queue_present: bool,
        landing: bool,
        can_type: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let scope = ScratchNotesData::scope_for_session(&self.view.library, &task.slug)?;
        let expanded = self.chats.scratch_notes.is_expanded(surface);
        let notes = self.chats.scratch_notes.data.list(&scope);
        if notes.is_empty() && !expanded {
            return None;
        }

        let frosted = self.settings.appearance.frosted_glass;
        let surfaces = Surfaces::for_mode(frosted, cx);
        let ring = cx.theme().ring;
        let foreground = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let total = notes.len();
        let slug = &task.slug;
        let running = chat.is_some_and(|c| c.core.phase.is_running()) || queue_present;
        let staged_ids = self.chats.scratch_notes.data.staged_in_scope(&scope, slug);
        let staged_count = staged_ids.len();
        let next_unstaged = self.chats.scratch_notes.data.next_unstaged(&scope, slug);
        let compact = surface.is_compact();

        if !expanded {
            let icon_color = if !running || staged_count > 0 {
                ring
            } else {
                surfaces.soft
            };
            let header = if staged_count > 0 {
                let status_text = if let Some((_, next)) = next_unstaged {
                    let preview = single_line_preview(&next.text, if compact { 36 } else { 72 });
                    tf!(
                        "Staged {staged_count} (auto-clears on send) · Next: {preview}",
                        "已带入 {staged_count} 条（发送后自动划掉） · 下一条：{preview}"
                    )
                } else {
                    tf!(
                        "Staged {staged_count} from scratchpad · Auto-clears on send",
                        "已带入 {staged_count} 条随手记 · 发送后自动划掉"
                    )
                };
                panel_header(IconName::FilePenLine, icon_color)
                    .child(
                        row()
                            .id(surface.id("scratch-collapsed-toggle"))
                            .flex_1()
                            .min_w_0()
                            .h(px(26.))
                            .items_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(
                                    Click::Chat(ChatAction::Scratch(ScratchAction::Toggle(
                                        surface,
                                    ))),
                                    w,
                                    cx,
                                );
                            }))
                            .child(
                                label(surface.id("scratch-staged-label"), status_text)
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(ring)
                                    .truncate(),
                            ),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .when(next_unstaged.is_some(), |d| {
                                d.child(
                                    Button::new(surface.id("scratch-append-next"))
                                        .small()
                                        .ghost()
                                        .label(t("+ Next", "+ 追加下一条"))
                                        .tooltip(t(
                                            "Append next note into input (Alt+Up)",
                                            "将下一条追加到输入框（Alt+Up）",
                                        ))
                                        .disabled(!can_type)
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(
                                                Click::Chat(ChatAction::Scratch(
                                                    ScratchAction::BringNext(surface),
                                                )),
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                Button::new(surface.id("scratch-put-back"))
                                    .small()
                                    .ghost()
                                    .icon(IconName::RotateCcw)
                                    .label(t("Put back", "退回"))
                                    .tooltip(t(
                                        "Return to scratchpad and clear input (Alt+S)",
                                        "退回随手记并清空输入框（Alt+S）",
                                    ))
                                    .disabled(!can_type)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Scratch(
                                                ScratchAction::PutBackStaged(surface),
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(surface.id("scratch-unlink"))
                                    .xsmall()
                                    .ghost()
                                    .size(px(24.))
                                    .rounded(px(6.))
                                    .icon(IconName::Close)
                                    .tooltip(t(
                                        "Keep text in input without removing note on send",
                                        "保留输入框文字，发送时不移除原随手记",
                                    ))
                                    .accessibility_label(t("Unlink note", "取消关联随手记"))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Scratch(
                                                ScratchAction::UnlinkStaged(surface),
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(surface.id("scratch-expand-chevron"))
                                    .xsmall()
                                    .ghost()
                                    .size(px(24.))
                                    .rounded(px(6.))
                                    .icon(IconName::ChevronDown)
                                    .tooltip(t("Expand scratchpad", "展开随手记"))
                                    .accessibility_label(t("Expand scratchpad", "展开随手记"))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Scratch(
                                                ScratchAction::Toggle(surface),
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            ),
                    )
            } else if let Some((next_idx, next_note)) = next_unstaged {
                let preview = single_line_preview(&next_note.text, if compact { 44 } else { 96 });
                let full_tip = next_note.text.clone();
                let badge_text = if running {
                    tf!("Scratchpad · {total}", "随手记 · {total} 条")
                } else {
                    tf!("Next ({}/{total})", "下一条（{}/{total}）", next_idx + 1)
                };
                let bring_label = if compact {
                    t("Use", "带入")
                } else if running {
                    t("Fill input", "填入")
                } else {
                    t("Fill input", "带入输入框")
                };
                panel_header(IconName::FilePenLine, icon_color)
                    .child(
                        row()
                            .id(surface.id("scratch-collapsed-toggle"))
                            .flex_1()
                            .min_w_0()
                            .h(px(26.))
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .tooltip(move |w, cx| Tooltip::new(full_tip.clone()).build(w, cx))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(
                                    Click::Chat(ChatAction::Scratch(ScratchAction::Toggle(
                                        surface,
                                    ))),
                                    w,
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if running { foreground } else { ring })
                                    .child(badge_text),
                            )
                            .child(
                                label(surface.id("scratch-next-preview"), preview)
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(if running { surfaces.sub } else { foreground })
                                    .truncate(),
                            ),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child({
                                let btn = Button::new(surface.id("scratch-bring-next"))
                                    .small()
                                    .icon(IconName::ArrowDown)
                                    .label(bring_label)
                                    .tooltip(t(
                                        "Bring next idea into chat input (Alt+Up)",
                                        "将下一条想法带入会话输入框（Alt+Up）",
                                    ))
                                    .disabled(!can_type)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Scratch(
                                                ScratchAction::BringNext(surface),
                                            )),
                                            w,
                                            cx,
                                        );
                                    }));
                                if running {
                                    btn.ghost()
                                } else {
                                    btn.ghost()
                                        .border_1()
                                        .border_color(surfaces.accent_edge)
                                        .bg(surfaces.tint)
                                }
                            })
                            .child(
                                Button::new(surface.id("scratch-quick-plus"))
                                    .xsmall()
                                    .ghost()
                                    .size(px(24.))
                                    .rounded(px(6.))
                                    .icon(IconName::Plus)
                                    .tooltip(t(
                                        "Add another idea (Ctrl+Shift+N)",
                                        "继续记一条想法（Ctrl+Shift+N）",
                                    ))
                                    .accessibility_label(t("Add idea", "添加随手记"))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Scratch(
                                                ScratchAction::OpenQuickAdd(surface),
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(surface.id("scratch-expand-chevron"))
                                    .xsmall()
                                    .ghost()
                                    .size(px(24.))
                                    .rounded(px(6.))
                                    .icon(IconName::ChevronDown)
                                    .tooltip(t("Expand scratchpad", "展开随手记"))
                                    .accessibility_label(t("Expand scratchpad", "展开随手记"))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Scratch(
                                                ScratchAction::Toggle(surface),
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            ),
                    )
            } else {
                panel_header(IconName::FilePenLine, icon_color)
            };

            return Some(
                composer_panel(&surfaces, cx)
                    .id(surface.id("scratch-notes-panel"))
                    .role(Role::Group)
                    .aria_label(t("Scratchpad", "随手记"))
                    .py_1p5()
                    .child(header),
            );
        }

        // Expanded card: Header + Quick-Add Input + Draggable Notes List
        let quick_input = &self.chats.scratch_notes.quick_inputs[surface.index()];
        let quick_has_text = !quick_input.read(cx).value().trim().is_empty();
        let editing_id = self
            .chats
            .scratch_notes
            .editing
            .as_ref()
            .filter(|(s, edit_scope, _)| *s == surface && edit_scope == &scope)
            .map(|(_, _, id)| *id);
        let list_id = drag_sort::SortListId::ScratchNotes(scope.clone());
        let can_reorder = notes.len() > 1 && editing_id.is_none();
        let ids: Vec<Uuid> = notes.iter().map(|n| n.id).collect();

        let mut rows = Vec::with_capacity(notes.len());
        for (index, note) in notes.iter().enumerate() {
            let note_id = note.id;
            let is_staged = self.chats.scratch_notes.data.is_staged(slug, note_id);
            if editing_id == Some(note_id) {
                let edit_entity = &self.chats.scratch_notes.edit_input;
                let can_save = !edit_entity.read(cx).value().trim().is_empty();
                let edit_card =
                    col()
                        .id(SharedString::from(format!("scratch-edit-row-{note_id}")))
                        .key_context("YiScratchInput")
                        .w_full()
                        .gap_1p5()
                        .p_2()
                        .rounded(px(9.))
                        .border_1()
                        .border_color(ring)
                        .bg(surfaces.card)
                        .child(Textarea::new(edit_entity).appearance(false))
                        .child(
                            row()
                                .justify_end()
                                .gap_1()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "scratch-edit-cancel-{note_id}"
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label(t("Cancel", "取消"))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Scratch(
                                                ScratchAction::CancelEdit(surface),
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "scratch-edit-save-{note_id}"
                                    )))
                                    .xsmall()
                                    .primary()
                                    .label(t("Save", "保存"))
                                    .disabled(!can_save)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Scratch(
                                                ScratchAction::SaveEdit(surface),
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                                ),
                        );
                rows.push(edit_card.into_any_element());
                continue;
            }

            let preview = single_line_preview(&note.text, 120);
            let full_text = note.text.clone();
            let motion = drag_sort::slot_motion(&list_id, index, window, cx);
            let drag_list = list_id.clone();
            let drag_scope = scope.clone();
            let spec = drag_sort::GhostSpec {
                label: SharedString::from(preview.clone()),
                subtitle: None,
                icon: drag_sort::GhostIcon::Asset(IconName::FilePenLine),
                icon_color: Some(ring),
                size: None,
                max_height: Some(px(32.)),
                radius: px(8.),
                compact: true,
                frosted,
            };

            let item = row()
                .id(SharedString::from(format!("scratch-row-{note_id}")))
                .min_h(px(32.))
                .w_full()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .pl_1p5()
                .pr_1()
                .rounded(px(8.))
                .when(is_staged, |r| {
                    r.bg(surfaces.tint)
                        .border_1()
                        .border_color(surfaces.accent_edge)
                })
                .hover(|s| s.bg(foreground.opacity(0.05)))
                .when(can_reorder, |r| {
                    r.cursor_grab().on_drag(
                        drag_sort::DragScratchNote {
                            scope: drag_scope,
                            slot: index,
                            spec,
                        },
                        move |drag, _, _, cx| {
                            let mut spec = drag.spec.clone();
                            spec.size = drag_sort::begin_drag(
                                drag_list.clone(),
                                drag_sort::SortAxis::Vertical,
                                drag.slot,
                                cx,
                            );
                            drag_sort::DragGhost::spawn(spec, cx)
                        },
                    )
                })
                .when(can_reorder, |r| {
                    r.child(drag_sort::drag_grip(muted_fg.opacity(0.4)))
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_family(mono_font(cx))
                        .text_color(if is_staged { ring } else { surfaces.sub })
                        .child(if is_staged {
                            t("Staged", "已带入").to_owned()
                        } else {
                            format!("{}.", index + 1)
                        }),
                )
                .child({
                    let tip = full_text.clone();
                    label(
                        SharedString::from(format!("scratch-text-{note_id}")),
                        preview,
                    )
                    .aria_label(full_text)
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .truncate()
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                })
                .child(
                    row()
                        .flex_shrink_0()
                        .items_center()
                        .gap_0p5()
                        .child(if is_staged {
                            Button::new(SharedString::from(format!("scratch-unstage-{note_id}")))
                                .xsmall()
                                .ghost()
                                .label(t("Put back", "退回"))
                                .tooltip(t(
                                    "Return to scratchpad and clear input",
                                    "退回随手记并清空输入框",
                                ))
                                .disabled(!can_type)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(
                                        Click::Chat(ChatAction::Scratch(
                                            ScratchAction::PutBackStaged(surface),
                                        )),
                                        w,
                                        cx,
                                    );
                                }))
                        } else {
                            Button::new(SharedString::from(format!("scratch-use-{note_id}")))
                                .xsmall()
                                .ghost()
                                .icon(IconName::ArrowDown)
                                .label(t("Use", "带入"))
                                .tooltip(t(
                                    "Bring this idea into chat input",
                                    "将这条想法带入会话输入框",
                                ))
                                .disabled(!can_type)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(
                                        Click::Chat(ChatAction::Scratch(ScratchAction::BringNote(
                                            surface, note_id,
                                        ))),
                                        w,
                                        cx,
                                    );
                                }))
                        })
                        .when(index > 0 && !compact, |d| {
                            d.child(
                                Button::new(SharedString::from(format!("scratch-top-{note_id}")))
                                    .xsmall()
                                    .ghost()
                                    .size(px(24.))
                                    .rounded(px(6.))
                                    .icon(IconName::ArrowUpToLine)
                                    .tooltip(t("Move to top", "移到首位"))
                                    .accessibility_label(t("Move to top", "移到首位"))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Scratch(
                                                ScratchAction::MoveToFront(surface, note_id),
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(
                            Button::new(SharedString::from(format!("scratch-edit-{note_id}")))
                                .xsmall()
                                .ghost()
                                .size(px(24.))
                                .rounded(px(6.))
                                .icon(IconName::Pencil)
                                .tooltip(t("Edit", "编辑"))
                                .accessibility_label(t("Edit note", "编辑随手记"))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(
                                        Click::Chat(ChatAction::Scratch(ScratchAction::StartEdit(
                                            surface, note_id,
                                        ))),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("scratch-del-{note_id}")))
                                .xsmall()
                                .ghost()
                                .size(px(24.))
                                .rounded(px(6.))
                                .icon(IconName::Trash)
                                .tooltip(t("Delete", "删除"))
                                .accessibility_label(t("Delete note", "删除随手记"))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(
                                        Click::Chat(ChatAction::Scratch(ScratchAction::Delete(
                                            surface, note_id,
                                        ))),
                                        w,
                                        cx,
                                    );
                                })),
                        ),
                );
            rows.push(drag_sort::wrap_animated_slot(item, motion, px(8.), cx).into_any_element());
        }

        let prepaint_list = list_id.clone();
        let move_list = list_id.clone();
        let drop_list = list_id;
        let move_scope = scope.clone();
        let can_drop_scope = scope.clone();
        let drop_scope = scope;
        let list_col = col()
            .gap_0p5()
            .on_children_prepainted(move |bounds, _, cx| {
                drag_sort::record_layout(
                    prepaint_list.clone(),
                    drag_sort::SortAxis::Vertical,
                    bounds,
                    cx,
                );
            })
            .id(surface.id("scratch-notes-list"))
            .when(can_reorder, |c| {
                c.on_drag_move(cx.listener(
                    move |_, event: &DragMoveEvent<drag_sort::DragScratchNote>, _, cx| {
                        if event.drag(cx).scope == move_scope
                            && drag_sort::update_pointer(&move_list, event.event.position, None, cx)
                        {
                            cx.notify();
                        }
                    },
                ))
                .can_drop(move |drag, _, _| {
                    drag.downcast_ref::<drag_sort::DragScratchNote>()
                        .is_some_and(|d| d.scope == can_drop_scope)
                })
                .on_drop(cx.listener(
                    move |s, drag: &drag_sort::DragScratchNote, w, cx| {
                        if drag.scope != drop_scope {
                            return;
                        }
                        if let Some((from, to)) = drag_sort::take_drop(&drop_list, cx)
                            && from != to
                            && let (Some(&from_id), Some(&to_id)) = (ids.get(from), ids.get(to))
                        {
                            s.click(
                                Click::Chat(ChatAction::Scratch(ScratchAction::Reorder(
                                    drop_scope.clone(),
                                    from_id,
                                    to_id,
                                ))),
                                w,
                                cx,
                            );
                        }
                    },
                ))
            })
            .children(rows);

        let max_list_h = if landing {
            SCRATCH_LIST_LANDING_MAX_HEIGHT
        } else {
            SCRATCH_LIST_MAX_HEIGHT
        };

        let quick_focused = quick_input.focus_handle(cx).is_focused(window);
        let quick_row = row()
            .key_context("YiScratchInput")
            .w_full()
            .items_end()
            .gap_1p5()
            .px_2p5()
            .py_1p5()
            .rounded(px(10.))
            .border_1()
            .border_color(if quick_focused { ring } else { surfaces.line })
            .bg(surfaces.card)
            .child(
                div().flex_1().min_w_0().child(
                    Textarea::new(quick_input)
                        .appearance(false)
                        .aria_label(t("Scratchpad quick input", "随手记速记输入框")),
                ),
            )
            .child(
                Button::new(surface.id("scratch-quick-submit"))
                    .small()
                    .primary()
                    .icon(IconName::Plus)
                    .label(t("Add", "记下"))
                    .tooltip(t("Add to scratchpad (Enter)", "添加到随手记（Enter）"))
                    .disabled(!quick_has_text)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.click(
                            Click::Chat(ChatAction::Scratch(ScratchAction::SubmitQuickAdd(
                                surface,
                            ))),
                            w,
                            cx,
                        );
                    })),
            );

        let subtitle = if compact {
            String::new()
        } else {
            t(
                "Never auto-sent · Bring into chat after verification",
                "不会自动发送 · 等当前任务验证通过后一键带入",
            )
            .to_owned()
        };

        Some(
            composer_panel(&surfaces, cx)
                .id(surface.id("scratch-notes-panel"))
                .role(Role::Group)
                .aria_label(t("Scratchpad", "随手记"))
                .gap_1p5()
                .child(
                    panel_header(IconName::FilePenLine, ring)
                        .child(
                            row()
                                .id(surface.id("scratch-expanded-header-toggle"))
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(
                                        Click::Chat(ChatAction::Scratch(ScratchAction::Toggle(
                                            surface,
                                        ))),
                                        w,
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .child(if total == 0 {
                                            t("Scratchpad", "随手记").to_owned()
                                        } else {
                                            tf!(
                                                "Scratchpad · {total}",
                                                "随手记 · {total} 条"
                                            )
                                        }),
                                )
                                .when(!subtitle.is_empty(), |d| {
                                    d.child(
                                        hint(subtitle, cx)
                                            .text_xs()
                                            .font_weight(FontWeight::NORMAL)
                                            .truncate(),
                                    )
                                }),
                        )
                        .child(
                            Button::new(surface.id("scratch-collapse-btn"))
                                .xsmall()
                                .ghost()
                                .size(px(24.))
                                .rounded(px(6.))
                                .icon(if total == 0 {
                                    IconName::Close
                                } else {
                                    IconName::ChevronUp
                                })
                                .tooltip(t("Collapse (Esc)", "收起（Esc）"))
                                .accessibility_label(t("Collapse scratchpad", "收起随手记"))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(
                                        Click::Chat(ChatAction::Scratch(ScratchAction::Toggle(
                                            surface,
                                        ))),
                                        w,
                                        cx,
                                    );
                                })),
                        ),
                )
                .child(quick_row)
                .child(if total == 0 {
                    div()
                        .px_2()
                        .py_1p5()
                        .text_xs()
                        .text_color(surfaces.sub)
                        .child(t(
                            "No notes yet. Jot down follow-up ideas while the session runs, or press Alt+S in the chat box to stash your draft.",
                            "暂无随手记 · 会话运行时可随时记下新想法，或在主输入框按 Alt+S 暂存当前草稿",
                        ))
                        .into_any_element()
                } else {
                    scroll_edges::VerticalScroll::new(list_col)
                        .max_h(px(max_list_h))
                        .into_any_element()
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{ScratchNotesData, StashOutcome, single_line_preview};

    #[::core::prelude::v1::test]
    fn roundtrips_scratch_notes_and_handles_fifo_staging_and_consumption() {
        let temp = tempfile::tempdir().unwrap();
        let mut data = ScratchNotesData::default();
        let scope = "workspace:ws-1";
        let slug = "chat-1";

        assert_eq!(data.add(scope, "   \n  ", Some(slug)), None);
        let id1 = data
            .add(scope, "1. 导出支持 CSV 格式\n带表头", Some(slug))
            .unwrap();
        let id2 = data.add(scope, "2. 导出完成后弹提示", Some(slug)).unwrap();
        let id3 = data.add(scope, "3. 补充导出单元测试", Some(slug)).unwrap();
        assert_eq!(data.count(scope), 3);

        // FIFO: next unstaged starts at #1
        assert_eq!(data.next_unstaged(scope, slug).unwrap().1.id, id1);

        // Stage #1 -> next unstaged advances to #2 while #1 remains persisted until send!
        let staged_text = data.stage_note(scope, slug, id1).unwrap();
        assert_eq!(staged_text, "1. 导出支持 CSV 格式\n带表头");
        assert!(data.is_staged(slug, id1));
        assert_eq!(data.count(scope), 3);
        assert_eq!(data.next_unstaged(scope, slug).unwrap().1.id, id2);

        // Persist across disk reload before sending: neither note nor staged marker is lost
        data.save(temp.path()).unwrap();
        let mut reloaded = ScratchNotesData::load(temp.path());
        assert_eq!(reloaded, data);
        assert!(reloaded.is_staged(slug, id1));

        // Verification failed -> put back (with user's slight edit!) preserves position #1
        assert_eq!(
            reloaded.stash_or_put_back(
                scope,
                slug,
                "1. 导出支持 CSV 与 TSV 格式\n带表头",
                Some(slug),
            ),
            StashOutcome::PutBack
        );
        assert!(!reloaded.is_staged(slug, id1));
        assert_eq!(
            reloaded.list(scope)[0].text,
            "1. 导出支持 CSV 与 TSV 格式\n带表头"
        );
        assert_eq!(reloaded.count(scope), 3);

        // Verification passed -> stage #1 and #2 together, then send -> both consumed!
        reloaded.stage_note(scope, slug, id1).unwrap();
        reloaded.stage_note(scope, slug, id2).unwrap();
        assert_eq!(reloaded.consume_staged(scope, slug), 2);
        assert_eq!(reloaded.count(scope), 1);
        assert_eq!(reloaded.list(scope)[0].id, id3);
    }

    #[::core::prelude::v1::test]
    fn clearing_composer_unlinks_staged_without_deleting_note() {
        let mut data = ScratchNotesData::default();
        let scope = "workspace:ws-1";
        let slug = "chat-1";
        let id1 = data.add(scope, "新想法 A", Some(slug)).unwrap();

        data.stage_note(scope, slug, id1).unwrap();
        assert!(data.is_staged(slug, id1));

        // User clears composer text manually -> unstages automatically, note stays intact
        assert!(data.on_composer_text_changed(slug, "   "));
        assert!(!data.is_staged(slug, id1));
        assert_eq!(data.count(scope), 1);
        assert_eq!(data.consume_staged(scope, slug), 0);
        assert_eq!(data.count(scope), 1);
    }

    #[::core::prelude::v1::test]
    fn reorder_move_to_front_and_preview_formatting_work() {
        let mut data = ScratchNotesData::default();
        let scope = "session:scratch-1";
        let id1 = data.add(scope, "第一条", None).unwrap();
        let id2 = data.add(scope, "第二条", None).unwrap();
        let id3 = data.add(scope, "第三条", None).unwrap();

        assert!(data.move_to_front(scope, id3));
        assert_eq!(
            data.list(scope).iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![id3, id1, id2]
        );

        assert!(data.reorder(scope, id3, id2));
        assert_eq!(
            data.list(scope).iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![id1, id2, id3]
        );

        assert_eq!(
            single_line_preview("第一行\n\n  第二行  \n第三行", 50),
            "第一行 · 第二行 · 第三行"
        );
    }

    #[gpui::test]
    fn scratchpad_shortcuts_soft_consumption_and_queue_demotion_work_end_to_end(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::{ChatAction, ChatSurface, Phase, QueuedAction};
        use crate::{
            agent::Agent,
            store::{Checkout, QueuedMessage, Store},
            ui::{Click, Workspace},
        };
        use gpui::Focusable as _;
        use std::collections::VecDeque;
        use uuid::Uuid;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let data_dir = root.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let project_dir = root.path().join("demo-project");
        std::fs::create_dir_all(&project_dir).unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.add_with_name(&project_dir, None).unwrap();
        let project_idx = store.library.selected.unwrap();
        store
            .create_workspace(project_idx, "默认".into(), Checkout::Project)
            .unwrap();
        store
            .new_session(project_idx, 0, Agent::AntigravityChat)
            .unwrap();
        let slug1 = store.library.session().unwrap().slug.clone();
        let queued_id = Uuid::new_v4();
        let mut queues = store.open_message_queues().unwrap();
        queues
            .replace(
                &slug1,
                VecDeque::from([QueuedMessage {
                    id: queued_id,
                    text: "4. 从队列撤回的想法".into(),
                    notification: false,
                    origin_turn: None,
                    steer_attempted: false,
                    attachments: Default::default(),
                }]),
            )
            .unwrap();

        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let generation = Uuid::new_v4();

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.ui_state_dir = data_dir.clone();
            ws.error = None;
            ws.view.library = store.library.clone();
            ws.view.work_dir = Some(project_dir.clone());
            ws.settings.general.escape_stops_agent = true;
            ws.chats.queues = Ok(queues);
            let chat = ws.chats.tasks.entry(slug1.clone()).or_default();
            chat.generation = generation;
            chat.core.phase = Phase::Prompting;
            ws.chats.input.focus_handle(cx).focus(w, cx);
            ws
        });

        let scope = workspace.read_with(cx, |ws, _| {
            ScratchNotesData::scope_for_session(&ws.view.library, &slug1).unwrap()
        });
        assert!(scope.starts_with("workspace:"));

        // 1. While session is running (Phase::Prompting), press Ctrl+Shift+N to jot 2 notes, then Esc.
        cx.simulate_keystrokes("ctrl-shift-n");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.scratch_notes.is_expanded(ChatSurface::Main));
        });
        cx.simulate_input("1. 验证通过后加 CSV 导出");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_input("2. 导出完弹提示");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(!ws.chats.scratch_notes.is_expanded(ChatSurface::Main));
            assert_eq!(ws.chats.scratch_notes.data.count(&scope), 2);
            // Esc inside scratchpad must NOT cancel the running turn!
            assert_eq!(ws.chats.tasks[&slug1].core.phase, Phase::Prompting);
        });

        // 2. Type in main composer while running and press Alt+S to stash to scratchpad.
        cx.simulate_input("3. 顺便支持导出快捷键");
        cx.run_until_parked();
        cx.simulate_keystrokes("alt-s");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert_eq!(ws.chats.input.read(cx).value(), "");
            assert_eq!(ws.chats.scratch_notes.data.count(&scope), 3);
        });

        // 3. Demote queued message into scratchpad ("转为随手记").
        workspace.update_in(cx, |ws, w, cx| {
            ws.click(
                Click::Chat(ChatAction::Queued(
                    slug1.clone(),
                    generation,
                    queued_id,
                    QueuedAction::MoveToScratchpad,
                )),
                w,
                cx,
            );
        });
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.pending_messages(&slug1).is_none());
            assert_eq!(ws.chats.scratch_notes.data.count(&scope), 4);
        });

        // 4. Turn finishes (Phase::Idle). Bring next (#1) via Alt+Up, then simulate verification failure -> Alt+S puts it back!
        workspace.update_in(cx, |ws, _, cx| {
            ws.chats.tasks.get_mut(&slug1).unwrap().core.phase = Phase::Idle;
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("alt-up");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert_eq!(ws.chats.input.read(cx).value(), "1. 验证通过后加 CSV 导出");
            assert_eq!(
                ws.chats
                    .scratch_notes
                    .data
                    .staged_in_scope(&scope, &slug1)
                    .len(),
                1
            );
        });

        // Verification failed! Put back with Alt+S -> clears composer and keeps all 4 notes intact at #1.
        cx.simulate_keystrokes("alt-s");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert_eq!(ws.chats.input.read(cx).value(), "");
            assert!(
                ws.chats
                    .scratch_notes
                    .data
                    .staged_in_scope(&scope, &slug1)
                    .is_empty()
            );
            assert_eq!(ws.chats.scratch_notes.data.count(&scope), 4);
            assert_eq!(
                ws.chats.scratch_notes.data.list(&scope)[0].text,
                "1. 验证通过后加 CSV 导出"
            );
        });

        // 5. Verification passed! Bring #1 and #2 into composer via Alt+Up twice, then consume on send.
        cx.simulate_keystrokes("alt-up");
        cx.run_until_parked();
        cx.simulate_keystrokes("alt-up");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert_eq!(
                ws.chats.input.read(cx).value(),
                "1. 验证通过后加 CSV 导出\n\n2. 导出完弹提示"
            );
            assert_eq!(
                ws.chats
                    .scratch_notes
                    .data
                    .staged_in_scope(&scope, &slug1)
                    .len(),
                2
            );
        });

        workspace.update_in(cx, |ws, _, _| {
            ws.consume_staged_scratch_notes(&slug1);
        });
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.chats.scratch_notes.data.count(&scope), 2);
            assert_eq!(
                ws.chats.scratch_notes.data.list(&scope)[0].text,
                "3. 顺便支持导出快捷键"
            );
        });

        // Persisted on disk & shared across a newly created session in the same project workspace!
        let persisted = ScratchNotesData::load(&data_dir);
        assert_eq!(persisted.count(&scope), 2);

        store
            .commit_draft(&slug1, Some("第一个会话".into()))
            .unwrap();
        store
            .new_session(project_idx, 0, Agent::AntigravityChat)
            .unwrap();
        let slug2 = store.library.session().unwrap().slug.clone();
        assert_ne!(slug1, slug2);
        assert_eq!(
            ScratchNotesData::scope_for_session(&store.library, &slug2).as_deref(),
            Some(scope.as_str())
        );

        workspace.update_in(cx, |ws, w, cx| {
            ws.view.library = store.library.clone();
            ws.chats.tasks.entry(slug2.clone()).or_default().core.phase = Phase::Connecting;
            ws.chats.input.update(cx, |i, cx| i.set_value("", w, cx));
            ws.chats.input.focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("alt-up");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert_eq!(ws.chats.input.read(cx).value(), "3. 顺便支持导出快捷键");
        });
    }
}
