use super::*;
use crate::{
    shells::{DetectedShell, TerminalShell},
    terminal::TerminalTheme,
};
use gpui::{
    assets::IconName as Asset,
    component::scroll::{ScrollableMask, Scrollbar, ScrollbarHandle},
};
use state_store::{SavedTerminalGroup, SavedTerminalTab};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ops::Range,
    rc::Rc,
    time::Instant,
};

pub(super) fn is_idle_terminal_tab(update: &TerminalUpdate) -> bool {
    match update.status {
        TerminalStatus::Starting => false,
        TerminalStatus::Exited(_) => true,
        TerminalStatus::Running => !update.busy,
    }
}

pub(super) fn resolve_terminal_dir(
    dir: PathBuf,
    active_work_dir: Option<&std::path::Path>,
) -> (PathBuf, bool) {
    let canonical = dir.canonicalize().unwrap_or(dir);
    if let Some(work_dir) = active_work_dir
        && (work_dir == canonical.as_path()
            || work_dir
                .canonicalize()
                .is_ok_and(|active| active == canonical))
    {
        return (work_dir.to_path_buf(), true);
    }
    (canonical, false)
}

const SCRIPT_DISPATCH_BUSY_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScriptTerminalState {
    Busy(Uuid),
    Idle(Uuid),
    Exited(Uuid),
}

pub(super) struct TerminalTab {
    pub(super) id: Uuid,
    pub(super) title: String,
    pub(super) script_id: Option<Uuid>,
    pub(super) last_script_dispatched: Option<Instant>,
    pub(super) session: Session,
}

impl TerminalTab {
    pub(super) fn is_busy(&self) -> bool {
        let update = self.session.updates.borrow();
        if matches!(update.status, TerminalStatus::Exited(_)) {
            return false;
        }
        if matches!(update.status, TerminalStatus::Starting) || update.busy {
            return true;
        }
        self.last_script_dispatched
            .is_some_and(|at| at.elapsed() < SCRIPT_DISPATCH_BUSY_GRACE)
    }
}

#[derive(Default)]
pub(super) struct TerminalGroup {
    pub(super) tabs: Vec<TerminalTab>,
    pub(super) active: usize,
    next_index: usize,
}

impl TerminalGroup {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_tab_with_title(
        &mut self,
        dir: PathBuf,
        title: String,
        script_id: Option<Uuid>,
        theme: TerminalTheme,
        shell: Option<DetectedShell>,
        preferred: TerminalShell,
        state_path: PathBuf,
    ) -> &TerminalTab {
        self.next_index += 1;
        let tab = TerminalTab {
            id: Uuid::new_v4(),
            title,
            script_id,
            last_script_dispatched: script_id.map(|_| Instant::now()),
            session: Session::start(dir, theme, shell, preferred, state_path),
        };
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        &self.tabs[self.active]
    }

    pub(super) fn spawn_tab(
        &mut self,
        dir: PathBuf,
        theme: TerminalTheme,
        shell: Option<DetectedShell>,
        preferred: TerminalShell,
        state_path: PathBuf,
    ) -> &TerminalTab {
        self.next_index += 1;
        let base_title = shell
            .as_ref()
            .map_or_else(|| preferred.tab_title(), |detected| detected.tab_title);
        let title = if self.next_index == 1 {
            base_title.to_owned()
        } else {
            format!("{base_title} {}", self.next_index)
        };
        let tab = TerminalTab {
            id: Uuid::new_v4(),
            title,
            script_id: None,
            last_script_dispatched: None,
            session: Session::start(dir, theme, shell, preferred, state_path),
        };
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        &self.tabs[self.active]
    }

    pub(super) fn attach_saved_tabs(&mut self, saved: SavedTerminalGroup, theme: TerminalTheme) {
        if saved.tabs.is_empty() {
            return;
        }
        let had_existing = !self.tabs.is_empty();
        let mut restored = Vec::with_capacity(saved.tabs.len());
        for tab in saved.tabs {
            let shell_name = if tab.shell_name.trim().is_empty() {
                tab.shell.label().to_owned()
            } else {
                tab.shell_name
            };
            let title = if tab.title.trim().is_empty() {
                tab.shell.tab_title().to_owned()
            } else {
                tab.title
            };
            restored.push(TerminalTab {
                id: Uuid::new_v4(),
                title,
                script_id: tab.script_id,
                last_script_dispatched: None,
                session: Session::attach(tab.worker_id, theme, tab.shell, shell_name),
            });
        }
        let restored_len = restored.len();
        self.next_index = self.next_index.max(saved.next_index).max(restored_len);
        if had_existing {
            // 用户在异步恢复完成前已手动新开标签时，把恢复的标签放到前面并保持用户当前选中项。
            let prev = std::mem::replace(&mut self.tabs, restored);
            self.tabs.extend(prev);
            self.active += restored_len;
        } else {
            self.tabs = restored;
            self.active = saved.active.min(self.tabs.len().saturating_sub(1));
        }
    }

    pub(super) fn script_state(&self, script_id: Uuid) -> Option<ScriptTerminalState> {
        let mut idle = None;
        let mut exited = None;
        for tab in self.tabs.iter().rev() {
            if tab.script_id != Some(script_id) {
                continue;
            }
            if tab.is_busy() {
                return Some(ScriptTerminalState::Busy(tab.id));
            }
            let is_exited = matches!(
                tab.session.updates.borrow().status,
                TerminalStatus::Exited(_)
            );
            if is_exited {
                exited.get_or_insert(tab.id);
            } else {
                idle.get_or_insert(tab.id);
            }
        }
        idle.map(ScriptTerminalState::Idle)
            .or_else(|| exited.map(ScriptTerminalState::Exited))
    }

    pub(super) fn script_counts(&self) -> (usize, usize) {
        let mut busy = HashSet::new();
        let mut open = HashSet::new();
        for tab in &self.tabs {
            if let Some(id) = tab.script_id {
                open.insert(id);
                if tab.is_busy() {
                    busy.insert(id);
                }
            }
        }
        (busy.len(), open.len())
    }

    pub(super) fn script_state_snapshot(&self) -> Vec<(Uuid, ScriptTerminalState)> {
        let mut ids = HashSet::new();
        for tab in &self.tabs {
            if let Some(id) = tab.script_id {
                ids.insert(id);
            }
        }
        let mut snapshot: Vec<(Uuid, ScriptTerminalState)> = ids
            .into_iter()
            .filter_map(|id| self.script_state(id).map(|state| (id, state)))
            .collect();
        snapshot.sort_by_key(|(id, _)| *id);
        snapshot
    }

    pub(super) fn reconcile_script_links(
        &mut self,
        scripts: &[crate::store::ProjectScript],
    ) -> bool {
        if scripts.is_empty() {
            return false;
        }
        let mut changed = false;
        for tab in &mut self.tabs {
            if tab.script_id.is_some() {
                continue;
            }
            let title = tab.title.trim();
            if title.is_empty() {
                continue;
            }
            let mut matched = scripts
                .iter()
                .filter(|script| script.name.trim().eq_ignore_ascii_case(title));
            if let (Some(script), None) = (matched.next(), matched.next()) {
                tab.script_id = Some(script.id);
                changed = true;
            }
        }
        changed
    }

    /// 查找可复用的归属该脚本的终端：优先复用空闲运行中的，其次原地重启已退出的；全部忙碌时返回 None（由调用方新开）。
    pub(super) fn reusable_script_tab(&self, script_id: Uuid) -> Option<(usize, bool)> {
        let mut exited = None;
        for (idx, tab) in self.tabs.iter().enumerate().rev() {
            if tab.script_id != Some(script_id) {
                continue;
            }
            if tab.is_busy() {
                continue;
            }
            let is_exited = matches!(
                tab.session.updates.borrow().status,
                TerminalStatus::Exited(_)
            );
            if !is_exited {
                return Some((idx, false));
            }
            exited.get_or_insert(idx);
        }
        exited.map(|idx| (idx, true))
    }

    /// 查找点击「重启脚本」时应原地重启的终端：优先忙碌中的，其次任意关联该脚本的最近终端。
    pub(super) fn script_restart_target(&self, script_id: Uuid) -> Option<usize> {
        let mut fallback = None;
        for (idx, tab) in self.tabs.iter().enumerate().rev() {
            if tab.script_id != Some(script_id) {
                continue;
            }
            if tab.is_busy() {
                return Some(idx);
            }
            fallback.get_or_insert(idx);
        }
        fallback
    }

    pub(super) fn active_tab(&self) -> Option<&TerminalTab> {
        self.tabs.get(self.active).or_else(|| self.tabs.first())
    }

    pub(super) fn tab_by_worker_id(&self, worker_id: Uuid) -> Option<&TerminalTab> {
        self.tabs
            .iter()
            .find(|tab| tab.session.worker_id == worker_id)
    }

    pub(super) fn select(&mut self, id: Uuid) -> bool {
        if let Some(idx) = self.tabs.iter().position(|tab| tab.id == id) {
            self.active = idx;
            true
        } else {
            false
        }
    }

    pub(super) fn restart_active(
        &mut self,
        dir: PathBuf,
        theme: TerminalTheme,
        shell: Option<DetectedShell>,
        preferred: TerminalShell,
        state_path: PathBuf,
    ) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            if tab.script_id.is_none() {
                let base_title = shell
                    .as_ref()
                    .map_or_else(|| preferred.tab_title(), |detected| detected.tab_title);
                tab.title = base_title.to_owned();
            }
            tab.last_script_dispatched = None;
            tab.session = Session::start(dir, theme, shell, preferred, state_path);
        } else {
            self.spawn_tab(dir, theme, shell, preferred, state_path);
        }
    }

    pub(super) fn close_tab(&mut self, id: Uuid) -> bool {
        self.close_tabs(&[id], None)
    }

    pub(super) fn close_tabs(&mut self, ids: &[Uuid], keep_active: Option<Uuid>) -> bool {
        if ids.is_empty() {
            return false;
        }
        let prev_active = self.active_tab().map(|tab| tab.id);
        let before = self.tabs.len();
        self.tabs.retain(|tab| !ids.contains(&tab.id));
        if self.tabs.len() == before {
            return false;
        }
        if let Some(target) = keep_active.or(prev_active)
            && let Some(idx) = self.tabs.iter().position(|tab| tab.id == target)
        {
            self.active = idx;
        } else {
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
        true
    }

    pub(super) fn reorder_slot(&mut self, from: usize, to: usize) -> bool {
        if !crate::store::move_vec_item(&mut self.tabs, from, to) {
            return false;
        }
        self.active = crate::store::remap_reordered_index(Some(self.active), from, to).unwrap_or(0);
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TerminalTarget {
    Side,
    Provider,
}

struct TerminalLine {
    line: Arc<crate::terminal::Line>,
    cell_w: f32,
    cell_h: f32,
}

impl Render for TerminalLine {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        row()
            .size_full()
            .children(self.line.spans.iter().map(|span| {
                div()
                    .w(px(f32::from(span.width) * self.cell_w))
                    .flex_shrink_0()
                    .h(px(self.cell_h))
                    .whitespace_nowrap()
                    .text_color(rgb(span.fg))
                    .when_some(span.bg, |d, bg| d.bg(rgb(bg)))
                    .when(span.bold, |d| d.font_weight(FontWeight::BOLD))
                    .child(span.text.clone())
            }))
    }
}

fn terminal_lines(
    grid: &crate::terminal::Screen,
    target: TerminalTarget,
    cell_w: f32,
    cell_h: f32,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let key = match target {
        TerminalTarget::Provider => "provider-terminal-lines",
        TerminalTarget::Side => "side-terminal-lines",
    };
    let views = window.use_keyed_state(key, cx, |_, _| Vec::<Entity<TerminalLine>>::new());
    views.update(cx, |views, cx| {
        views.truncate(grid.lines.len());
        for (index, line) in grid.lines.iter().enumerate() {
            if let Some(view) = views.get(index) {
                let previous = view.read(cx);
                if Arc::ptr_eq(line, &previous.line)
                    && previous.cell_w == cell_w
                    && previous.cell_h == cell_h
                {
                    continue;
                }
            }
            let view = cx.new(|_| TerminalLine {
                line: line.clone(),
                cell_w,
                cell_h,
            });
            if index == views.len() {
                views.push(view);
            } else {
                views[index] = view;
            }
        }
        let style = StyleRefinement::default()
            .w_full()
            .h(px(cell_h))
            .flex_shrink_0();
        col()
            .size_full()
            .children(views.iter().map(|view| view.clone().cached(style.clone())))
    })
}

pub(super) fn terminal_theme(cx: &App) -> TerminalTheme {
    let theme = cx.theme();
    TerminalTheme {
        dark: theme.is_dark(),
        foreground: u32::from(theme.foreground.to_rgb()) >> 8,
        background: u32::from(Surfaces::new(cx).terminal.to_rgb()) >> 8,
        cursor: u32::from(theme.caret.to_rgb()) >> 8,
    }
}

#[derive(Default, PartialEq, Eq)]
struct TerminalTabReveal {
    work_dir: PathBuf,
    active_id: Option<Uuid>,
    active_index: usize,
    tab_count: usize,
    viewport_px: i32,
    epoch: u64,
}

const TERMINAL_SCROLLBAR_PENDING_TIMEOUT: Duration = Duration::from_millis(150);

#[derive(Default)]
struct TerminalScrollbarState {
    viewport_bounds: Bounds<Pixels>,
    scroll: crate::terminal::ScrollState,
    channel: Option<Channel>,
    dragging: bool,
    optimistic_offset_y: Option<Pixels>,
    pending_target_row: Option<u64>,
    pending_since: Option<Instant>,
    last_sent_row: Option<u64>,
}

impl TerminalScrollbarState {
    fn clear_optimistic(&mut self) {
        self.optimistic_offset_y = None;
        self.pending_target_row = None;
        self.pending_since = None;
        self.last_sent_row = None;
    }

    fn max_rows(&self) -> u64 {
        self.scroll.total.saturating_sub(self.scroll.len)
    }

    fn extent_f64(&self) -> f64 {
        let viewport_h = f32::from(self.viewport_bounds.size.height) as f64;
        if viewport_h <= 0.0 || !self.scroll.has_scrollback() {
            return 0.0;
        }
        viewport_h * (self.max_rows() as f64 / self.scroll.len as f64)
    }

    fn offset_y_for_row(&self, row: u64) -> Pixels {
        let extent = self.extent_f64();
        let max_rows = self.max_rows();
        if extent <= 0.0 || max_rows == 0 {
            return px(0.);
        }
        let progress = (row.min(max_rows) as f64 / max_rows as f64).clamp(0.0, 1.0);
        px(-(progress * extent) as f32)
    }

    fn row_for_offset_y(&self, offset_y: Pixels) -> u64 {
        let extent = self.extent_f64();
        let max_rows = self.max_rows();
        if extent <= 0.0 || max_rows == 0 {
            return 0;
        }
        let progress = ((-f32::from(offset_y)) as f64 / extent).clamp(0.0, 1.0);
        (progress * max_rows as f64)
            .round()
            .clamp(0.0, max_rows as f64) as u64
    }
}

#[derive(Clone, Default)]
pub(in crate::ui) struct TerminalScrollbarHandle(Rc<RefCell<TerminalScrollbarState>>);

impl TerminalScrollbarHandle {
    pub(in crate::ui) fn new() -> Self {
        Self::default()
    }

    pub(in crate::ui) fn reset(&self) {
        let mut state = self.0.borrow_mut();
        state.scroll = crate::terminal::ScrollState::default();
        state.channel = None;
        state.dragging = false;
        state.clear_optimistic();
    }

    fn clear_optimistic(&self) {
        let mut state = self.0.borrow_mut();
        if !state.dragging {
            state.clear_optimistic();
        }
    }

    fn sync(&self, scroll: crate::terminal::ScrollState, channel: Option<Channel>) {
        let mut state = self.0.borrow_mut();
        let same_session = match (&state.channel, &channel) {
            (Some(a), Some(b)) => a.same_session(b),
            (None, None) => true,
            _ => false,
        };
        if !same_session {
            state.dragging = false;
            state.clear_optimistic();
        }
        state.channel = channel;
        state.scroll = scroll;

        if !scroll.has_scrollback() || state.channel.is_none() {
            state.dragging = false;
            state.clear_optimistic();
            return;
        }

        if state.dragging {
            let max_extent = px(state.extent_f64() as f32);
            if let Some(y) = state.optimistic_offset_y.as_mut() {
                *y = (*y).clamp(-max_extent, px(0.));
            }
            return;
        }

        if let Some(target_row) = state.pending_target_row {
            let clamped_target = target_row.min(state.max_rows());
            let timed_out = state
                .pending_since
                .is_some_and(|at| at.elapsed() >= TERMINAL_SCROLLBAR_PENDING_TIMEOUT);
            if scroll.offset == clamped_target || timed_out {
                state.clear_optimistic();
            }
        }
    }

    fn set_viewport_bounds(&self, bounds: Bounds<Pixels>) {
        let mut state = self.0.borrow_mut();
        let prev_h = f32::from(state.viewport_bounds.size.height) as f64;
        let next_h = f32::from(bounds.size.height) as f64;
        state.viewport_bounds = bounds;
        let max_extent = px(state.extent_f64() as f32);
        if let Some(y) = state.optimistic_offset_y.as_mut() {
            if prev_h > 0.0 && next_h > 0.0 && (next_h - prev_h).abs() > 0.01 {
                *y = px(((f32::from(*y) as f64) * (next_h / prev_h)) as f32);
            }
            *y = (*y).clamp(-max_extent, px(0.));
        }
    }
}

impl ScrollbarHandle for TerminalScrollbarHandle {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().viewport_bounds
    }

    fn offset(&self) -> Point<Pixels> {
        let state = self.0.borrow();
        let extent = state.extent_f64();
        if extent <= 0.0 {
            return point(px(0.), px(0.));
        }
        if let Some(y) = state.optimistic_offset_y {
            let expired = !state.dragging
                && state
                    .pending_since
                    .is_some_and(|at| at.elapsed() >= TERMINAL_SCROLLBAR_PENDING_TIMEOUT);
            if !expired {
                return point(px(0.), y.clamp(px(-(extent as f32)), px(0.)));
            }
        }
        point(px(0.), state.offset_y_for_row(state.scroll.offset))
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        let mut state = self.0.borrow_mut();
        let extent = state.extent_f64();
        let max_rows = state.max_rows();
        if extent <= 0.0 || max_rows == 0 {
            return;
        }
        let Some(channel) = state.channel.clone() else {
            return;
        };
        let clamped_y = offset.y.clamp(px(-(extent as f32)), px(0.));
        let target_row = state.row_for_offset_y(clamped_y);
        state.optimistic_offset_y = Some(if state.dragging {
            clamped_y
        } else {
            state.offset_y_for_row(target_row)
        });
        state.pending_target_row = Some(target_row);
        state.pending_since = Some(Instant::now());

        let should_send = state.last_sent_row != Some(target_row)
            || (!state.dragging && state.scroll.offset != target_row);
        if should_send {
            state.last_sent_row = Some(target_row);
            let input = if target_row >= max_rows {
                TerminalInput::ScrollToBottom
            } else {
                TerminalInput::ScrollTo(target_row)
            };
            let _ = channel.send(input);
        }
    }

    fn content_size(&self) -> gpui::Size<Pixels> {
        let state = self.0.borrow();
        let viewport = state.viewport_bounds.size;
        let extent = state.extent_f64();
        if extent <= 0.0 {
            viewport
        } else {
            size(
                viewport.width,
                px((f32::from(viewport.height) as f64 + extent) as f32),
            )
        }
    }

    fn start_drag(&self) {
        let mut state = self.0.borrow_mut();
        if state.channel.is_some() && state.scroll.has_scrollback() {
            state.dragging = true;
            state.last_sent_row = Some(state.scroll.offset);
        }
    }

    fn end_drag(&self) {
        let mut state = self.0.borrow_mut();
        state.dragging = false;
        state.last_sent_row = None;
        if state.pending_target_row.is_some() {
            state.pending_since = Some(Instant::now());
        }
    }
}

struct TerminalScrollbarOverlay {
    handle: TerminalScrollbarHandle,
    child: AnyElement,
}

impl TerminalScrollbarOverlay {
    fn new(id: impl Into<ElementId>, handle: TerminalScrollbarHandle) -> Self {
        let child = div()
            .absolute()
            .inset_0()
            .debug_selector(|| "terminal-scrollbar-overlay".to_string())
            .child(Scrollbar::vertical(&handle).id(id).viewport_from_layout())
            .into_any_element();
        Self { handle, child }
    }
}

impl Element for TerminalScrollbarOverlay {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.handle.set_viewport_bounds(bounds);
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalKeyAction {
    Copy { clear_selection: bool },
    Paste,
    SelectAll,
    ScrollPage { up: bool },
    ForwardToPty,
}

fn classify_terminal_key(k: &Keystroke, has_selection: bool, cx: &App) -> TerminalKeyAction {
    let is_explicit_copy =
        (k.modifiers.platform && !k.modifiers.control && !k.modifiers.alt && k.key == "c")
            || (k.modifiers.control
                && k.modifiers.shift
                && !k.modifiers.alt
                && !k.modifiers.platform
                && k.key == "c")
            || (k.modifiers.control
                && !k.modifiers.shift
                && !k.modifiers.alt
                && !k.modifiers.platform
                && k.key == "insert");
    if is_explicit_copy {
        return TerminalKeyAction::Copy {
            clear_selection: false,
        };
    }
    if has_selection
        && k.modifiers.control
        && !k.modifiers.shift
        && !k.modifiers.alt
        && !k.modifiers.platform
        && k.key == "c"
    {
        return TerminalKeyAction::Copy {
            clear_selection: true,
        };
    }
    if (k.modifiers.platform && !k.modifiers.control && !k.modifiers.alt && k.key == "a")
        || (k.modifiers.control
            && k.modifiers.shift
            && !k.modifiers.alt
            && !k.modifiers.platform
            && k.key == "a")
    {
        return TerminalKeyAction::SelectAll;
    }
    if (k.modifiers.secondary(cx) && k.key == "v")
        || (k.modifiers.control
            && k.modifiers.shift
            && !k.modifiers.alt
            && !k.modifiers.platform
            && k.key == "v")
        || (k.modifiers.shift && !k.modifiers.control && !k.modifiers.alt && k.key == "insert")
    {
        return TerminalKeyAction::Paste;
    }
    if k.modifiers.shift
        && !k.modifiers.control
        && !k.modifiers.alt
        && matches!(k.key.as_str(), "pageup" | "pagedown")
    {
        return TerminalKeyAction::ScrollPage {
            up: k.key == "pageup",
        };
    }
    TerminalKeyAction::ForwardToPty
}

#[derive(Default)]
struct TerminalPointerInner {
    cells_bounds: Bounds<Pixels>,
    cell_w: f32,
    cell_h: f32,
    selecting: bool,
}

#[derive(Clone, Default)]
pub(in crate::ui) struct TerminalPointerState(Rc<RefCell<TerminalPointerInner>>);

impl TerminalPointerState {
    pub(in crate::ui) fn new() -> Self {
        Self::default()
    }

    pub(in crate::ui) fn reset(&self) {
        self.0.borrow_mut().selecting = false;
    }

    fn set_metrics(&self, bounds: Bounds<Pixels>, cell_w: f32, cell_h: f32) {
        let mut inner = self.0.borrow_mut();
        inner.cells_bounds = bounds;
        inner.cell_w = cell_w;
        inner.cell_h = cell_h;
    }

    fn set_selecting(&self, selecting: bool) {
        self.0.borrow_mut().selecting = selecting;
    }

    fn is_selecting(&self) -> bool {
        self.0.borrow().selecting
    }

    fn cell_coords(&self, position: Point<Pixels>) -> Option<(f32, f32)> {
        let inner = self.0.borrow();
        if inner.cell_w <= 0.0
            || inner.cell_h <= 0.0
            || f32::from(inner.cells_bounds.size.width) <= 0.0
            || f32::from(inner.cells_bounds.size.height) <= 0.0
        {
            return None;
        }
        let rel_x = f32::from(position.x - inner.cells_bounds.origin.x);
        let rel_y = f32::from(position.y - inner.cells_bounds.origin.y);
        Some((rel_x / inner.cell_w, rel_y / inner.cell_h))
    }
}

pub(super) struct Pane {
    pub focus: FocusHandle,
    marked: Rc<RefCell<String>>,
    scroll_remainder: Cell<f32>,
    scrollbar: TerminalScrollbarHandle,
    pointer: TerminalPointerState,
    channel: Option<Channel>,
    updates: TerminalUpdate,
    watcher: Option<Task<()>>,
    script_watcher: Option<Task<()>>,
    last_script_snapshot: (Option<PathBuf>, Vec<(Uuid, ScriptTerminalState)>),
    tab_scroll: ScrollHandle,
    tab_reveal: TerminalTabReveal,
    tab_reveal_epoch: u64,
}

impl Pane {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let focus = cx.focus_handle();
        cx.on_blur(&focus, window, |s, _, cx| {
            s.terminal.marked.borrow_mut().clear();
            cx.notify();
        })
        .detach();
        Self {
            focus,
            marked: Default::default(),
            scroll_remainder: Cell::new(0.),
            scrollbar: TerminalScrollbarHandle::new(),
            pointer: TerminalPointerState::new(),
            channel: None,
            updates: TerminalUpdate::default(),
            watcher: None,
            script_watcher: None,
            last_script_snapshot: (None, Vec::new()),
            tab_scroll: ScrollHandle::new(),
            tab_reveal: TerminalTabReveal::default(),
            tab_reveal_epoch: 0,
        }
    }

    fn bump_tab_reveal(&mut self) {
        self.tab_reveal_epoch = self.tab_reveal_epoch.wrapping_add(1);
    }

    pub(super) fn clear(&mut self) {
        self.watcher = None;
        self.channel = None;
        self.updates = TerminalUpdate::default();
        self.marked.borrow_mut().clear();
        self.scroll_remainder.set(0.);
        self.scrollbar.reset();
        self.pointer.reset();
    }

    fn is_session(&self, channel: &Channel) -> bool {
        self.channel
            .as_ref()
            .is_some_and(|selected| selected.same_session(channel))
    }

    fn input(&self) -> Option<&Channel> {
        matches!(self.updates.status, TerminalStatus::Running)
            .then_some(self.channel.as_ref())
            .flatten()
    }
}

// The shell owns the editable line. Only the uncommitted IME composition lives here.
struct GridIme {
    target: TerminalTarget,
    marked: Rc<RefCell<String>>,
    caret: Bounds<Pixels>,
    channel: Channel,
    workspace: WeakEntity<Workspace>,
}

impl InputHandler for GridIme {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        let end = self.marked.borrow().encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }
    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        let len = self.marked.borrow().encode_utf16().count();
        (len > 0).then_some(0..len)
    }
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        let units: Vec<_> = self.marked.borrow().encode_utf16().collect();
        Some(String::from_utf16_lossy(units.get(range)?))
    }
    fn unmark_text(&mut self, window: &mut Window, _: &mut App) {
        self.marked.borrow_mut().clear();
        window.refresh();
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut App,
    ) {
        self.unmark_text(w, cx);
        if !text.is_empty()
            && let Err(error) = self.channel.send(TerminalInput::Text(text.into()))
        {
            let _ = self.workspace.update(cx, |s, cx| {
                if s.terminal_target_is_session(self.target, &self.channel) {
                    s.error = Some(error.to_string());
                }
                cx.notify();
            });
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        w: &mut Window,
        _: &mut App,
    ) {
        *self.marked.borrow_mut() = text.into();
        w.refresh();
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        Some(self.caret)
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }
}

impl Workspace {
    pub(super) fn cli_terminal(
        &mut self,
        action: yi_engine::cli::Terminal,
        sender: Option<&str>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<serde_json::Value> {
        use anyhow::{Context as _, ensure};
        use serde_json::json;
        use yi_engine::cli::Terminal as T;
        if let T::List { workspace } = action {
            let mut items = Vec::new();
            for (project, area) in self.view.library.workspaces() {
                if workspace.as_deref().is_some_and(|id| area.id != id) {
                    continue;
                }
                let raw = area.directory(project);
                let canonical = raw.canonicalize().ok();
                let group = self
                    .terminals
                    .get(raw)
                    .or_else(|| canonical.as_ref().and_then(|dir| self.terminals.get(dir)));
                let Some(group) = group else {
                    continue;
                };
                let active_id = group.active_tab().map(|tab| tab.id);
                for tab in &group.tabs {
                    let state = tab.session.updates.borrow();
                    let status = match &state.status {
                        TerminalStatus::Starting => "starting",
                        TerminalStatus::Running => "running",
                        TerminalStatus::Exited(_) => "exited",
                    };
                    items.push(json!({
                        "workspace_id": area.id,
                        "terminal_id": tab.session.worker_id,
                        "title": tab.title,
                        "shell": tab.session.shell_name,
                        "status": status,
                        "busy": state.busy,
                        "idle": is_idle_terminal_tab(&state),
                        "active": active_id == Some(tab.id),
                    }));
                }
            }
            return Ok(json!({ "terminals": items }));
        }
        let id = match &action {
            T::List { .. } => unreachable!(),
            T::Open { workspace }
            | T::Read { workspace, .. }
            | T::Send { workspace, .. }
            | T::Close { workspace, .. } => workspace,
        };
        let (project, workspace) = self
            .view
            .library
            .workspaces()
            .find(|(_, w)| &w.id == id)
            .context(t("Workspace not found", "找不到指定工作区"))?;
        let dir = workspace.directory(project).canonicalize()?;
        match action {
            T::List { .. } => unreachable!(),
            T::Open { .. } => {
                let theme = terminal_theme(cx);
                let preferred = self.settings.general.terminal_shell;
                let shell = self.settings.resolve_terminal_shell();
                let state_path = UiState::path(&self.ui_state_dir);
                let group = self.terminals.entry(dir.clone()).or_default();
                let exited = group.active_tab().is_some_and(|tab| {
                    matches!(
                        tab.session.updates.borrow().status,
                        TerminalStatus::Exited(_)
                    )
                });
                if exited {
                    group.restart_active(dir.clone(), theme, shell, preferred, state_path);
                } else if group.tabs.is_empty() {
                    group.spawn_tab(dir.clone(), theme, shell, preferred, state_path);
                }
                let active = group.active_tab();
                Ok(json!({
                    "workspace_id": id,
                    "terminal_id": active.map(|tab| tab.session.worker_id),
                    "title": active.map(|tab| tab.title.as_str()),
                    "accepted": true,
                }))
            }
            T::Read { terminal, .. } => {
                let group = self
                    .terminals
                    .get(&dir)
                    .context(t("Open the workspace terminal first", "请先打开工作区终端"))?;
                let tab = match terminal {
                    Some(worker_id) => group
                        .tab_by_worker_id(worker_id)
                        .context(t("Terminal not found", "找不到指定终端"))?,
                    None => group
                        .active_tab()
                        .context(t("Open the workspace terminal first", "请先打开工作区终端"))?,
                };
                let state = tab.session.updates.borrow();
                let (status, detail) = match &state.status {
                    TerminalStatus::Starting => ("starting", None),
                    TerminalStatus::Running => ("running", None),
                    TerminalStatus::Exited(detail) => ("exited", Some(detail)),
                };
                Ok(json!({
                    "terminal_id": tab.session.worker_id,
                    "title": tab.title,
                    "status": status,
                    "busy": state.busy,
                    "detail": detail,
                    "screen": state.screen.as_ref().map(|screen| &screen.text),
                }))
            }
            T::Send {
                terminal,
                mut text,
                enter,
                ..
            } => {
                super::cli_commands::require_terminal_user(
                    sender,
                    t("terminal input", "终端输入"),
                )?;
                ensure!(
                    !text.chars().any(char::is_control),
                    "{}",
                    t(
                        "Terminal input contains control characters; use single-line text with --enter",
                        "终端输入含控制字符，请使用单行文本和 --enter"
                    )
                );
                let group = self
                    .terminals
                    .get(&dir)
                    .context(t("Open the workspace terminal first", "请先打开工作区终端"))?;
                let tab = match terminal {
                    Some(worker_id) => group
                        .tab_by_worker_id(worker_id)
                        .context(t("Terminal not found", "找不到指定终端"))?,
                    None => group
                        .active_tab()
                        .context(t("Open the workspace terminal first", "请先打开工作区终端"))?,
                };
                let session = &tab.session;
                ensure!(
                    matches!(session.updates.borrow().status, TerminalStatus::Running),
                    "{}",
                    t("Workspace terminal is not ready yet", "工作区终端还未就绪")
                );
                if enter {
                    text.push('\r');
                }
                session.channel.send(TerminalInput::Text(text))?;
                Ok(json!({
                    "terminal_id": session.worker_id,
                    "accepted": true,
                }))
            }
            T::Close { terminal, .. } => {
                super::cli_commands::require_terminal_user(
                    sender,
                    t("close terminal", "关闭终端"),
                )?;
                if let Some(worker_id) = terminal {
                    let group = self
                        .terminals
                        .get_mut(&dir)
                        .context(t("Workspace terminal is not open", "工作区终端尚未打开"))?;
                    let tab_id = group
                        .tab_by_worker_id(worker_id)
                        .context(t("Terminal not found", "找不到指定终端"))?
                        .id;
                    group.close_tab(tab_id);
                    let empty = group.tabs.is_empty();
                    if empty {
                        self.terminals.remove(&dir);
                        if self.view.work_dir.as_ref() == Some(&dir) {
                            self.terminal.clear();
                            self.panels.close(SideTab::Terminal);
                        } else if let Some(panels) =
                            self.inactive_panels.get_mut(&Some(dir.clone()))
                        {
                            panels.close(SideTab::Terminal);
                        }
                    } else if self.view.work_dir.as_ref() == Some(&dir) {
                        self.attach_active_terminal(&dir, cx);
                        self.terminal.bump_tab_reveal();
                    }
                    cx.notify();
                    return Ok(json!({"terminal_id": worker_id, "closed": true}));
                }
                self.terminals
                    .remove(&dir)
                    .context(t("Workspace terminal is not open", "工作区终端尚未打开"))?;
                if self.view.work_dir.as_ref() == Some(&dir) {
                    self.terminal.clear();
                    self.panels.close(SideTab::Terminal);
                } else if let Some(panels) = self.inactive_panels.get_mut(&Some(dir.clone())) {
                    panels.close(SideTab::Terminal);
                }
                cx.notify();
                Ok(json!({"closed": true}))
            }
        }
    }

    pub(super) fn restore_background_terminals(&mut self, cx: &mut Context<Self>) {
        if self.ui_state.background_terminals.is_empty() {
            return;
        }
        let saved = std::mem::take(&mut self.ui_state.background_terminals);
        self.schedule_ui_state_save(cx);
        cx.spawn(async move |this, cx| {
            let live = cx
                .background_executor()
                .spawn(async move {
                    let mut live = Vec::new();
                    for (dir, group) in saved {
                        let active_worker = group.tabs.get(group.active).map(|tab| tab.worker_id);
                        let tabs: Vec<SavedTerminalTab> = group
                            .tabs
                            .into_iter()
                            .filter(|tab| crate::stream::worker::is_alive(tab.worker_id))
                            .collect();
                        if tabs.is_empty() {
                            continue;
                        }
                        let active = active_worker
                            .and_then(|id| tabs.iter().position(|tab| tab.worker_id == id))
                            .unwrap_or(0);
                        let dir = dir.canonicalize().unwrap_or(dir);
                        live.push((
                            dir,
                            SavedTerminalGroup {
                                tabs,
                                active,
                                next_index: group.next_index,
                            },
                        ));
                    }
                    live
                })
                .await;
            if live.is_empty() {
                return;
            }
            let _ = this.update(cx, |s, cx| {
                let theme = terminal_theme(cx);
                for (dir, group) in live {
                    let (dir, is_current) = resolve_terminal_dir(dir, s.view.work_dir.as_deref());
                    s.terminals
                        .entry(dir.clone())
                        .or_default()
                        .attach_saved_tabs(group, theme);
                    if is_current {
                        s.attach_active_terminal(&dir, cx);
                        s.terminal.bump_tab_reveal();
                    }
                }
                s.reconcile_script_terminal_links(cx);
                s.sync_script_state_watcher(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn prepare_terminal_shutdown(
        &mut self,
    ) -> (bool, BTreeMap<PathBuf, SavedTerminalGroup>) {
        let keep = self.settings.general.keep_terminals_in_background;
        let mut persisted = BTreeMap::new();
        if keep {
            for (dir, group) in &self.terminals {
                let active_id = group.active_tab().map(|tab| tab.id);
                let mut tabs = Vec::new();
                let mut active = 0usize;
                for tab in &group.tabs {
                    if matches!(
                        tab.session.updates.borrow().status,
                        TerminalStatus::Exited(_)
                    ) {
                        continue;
                    }
                    if Some(tab.id) == active_id {
                        active = tabs.len();
                    }
                    tabs.push(SavedTerminalTab {
                        worker_id: tab.session.worker_id,
                        title: tab.title.clone(),
                        shell: tab.session.shell,
                        shell_name: tab.session.shell_name.clone(),
                        script_id: tab.script_id,
                    });
                }
                if !tabs.is_empty() {
                    persisted.insert(
                        dir.clone(),
                        SavedTerminalGroup {
                            tabs,
                            active,
                            next_index: group.next_index,
                        },
                    );
                }
            }
        }
        let previous = std::mem::replace(&mut self.ui_state.background_terminals, persisted);
        (keep, previous)
    }

    pub(super) fn finish_terminal_shutdown(&mut self, keep: bool) {
        let deadline = Instant::now() + Duration::from_secs(if keep { 5 } else { 2 });
        for group in self.terminals.values_mut() {
            for tab in &mut group.tabs {
                let exited = matches!(
                    tab.session.updates.borrow().status,
                    TerminalStatus::Exited(_)
                );
                if keep && !exited {
                    tab.session.detach();
                } else {
                    tab.session.terminate();
                }
            }
        }
        for group in self.terminals.values_mut() {
            for tab in &mut group.tabs {
                tab.session.wait_stopped(deadline);
            }
        }
    }

    pub(super) fn sync_terminal_theme(&self, cx: &App) {
        let theme = terminal_theme(cx);
        for group in self.terminals.values() {
            for tab in &group.tabs {
                tab.session.theme.send_if_modified(|current| {
                    if *current == theme {
                        return false;
                    }
                    *current = theme;
                    true
                });
            }
        }
    }

    fn attach_active_terminal(&mut self, dir: &PathBuf, cx: &mut Context<Self>) {
        let Some(tab) = self.terminals.get(dir).and_then(TerminalGroup::active_tab) else {
            self.terminal.clear();
            return;
        };
        let channel = tab.session.channel.clone();
        if self.terminal.is_session(&channel) {
            return;
        }
        let mut updates = tab.session.updates.clone();
        self.terminal.clear();
        self.terminal.channel = Some(channel.clone());
        self.terminal.updates = updates.borrow_and_update().clone();
        self.terminal.watcher = Some(cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() {
                let update = updates.borrow_and_update().clone();
                let current = this.update(cx, |s, cx| {
                    if !s.terminal.is_session(&channel) {
                        return false;
                    }
                    s.terminal.updates = update;
                    if s.panels.open && s.active_side_tab() == Some(SideTab::Terminal) {
                        cx.notify();
                    }
                    true
                });
                if !matches!(current, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub(super) fn script_terminal_state(
        &self,
        dir: Option<&std::path::Path>,
        script_id: Uuid,
    ) -> Option<ScriptTerminalState> {
        let dir = dir?;
        let (key, _) = resolve_terminal_dir(dir.to_path_buf(), self.view.work_dir.as_deref());
        self.terminals
            .get(&key)
            .and_then(|group| group.script_state(script_id))
    }

    pub(super) fn script_terminal_counts(&self, dir: Option<&std::path::Path>) -> (usize, usize) {
        let Some(dir) = dir else {
            return (0, 0);
        };
        let (key, _) = resolve_terminal_dir(dir.to_path_buf(), self.view.work_dir.as_deref());
        self.terminals
            .get(&key)
            .map_or((0, 0), TerminalGroup::script_counts)
    }

    fn has_any_script_terminal(&self) -> bool {
        self.terminals
            .values()
            .any(|group| group.tabs.iter().any(|tab| tab.script_id.is_some()))
    }

    fn current_work_dir_script_snapshot(
        &self,
    ) -> (Option<PathBuf>, Vec<(Uuid, ScriptTerminalState)>) {
        let dir = self.view.work_dir.clone();
        let snapshot = dir
            .as_ref()
            .and_then(|key| self.terminals.get(key))
            .map(TerminalGroup::script_state_snapshot)
            .unwrap_or_default();
        (dir, snapshot)
    }

    pub(super) fn reconcile_script_terminal_links(&mut self, cx: &mut Context<Self>) -> bool {
        if self.terminals.is_empty() || self.view.library.projects.is_empty() {
            return false;
        }
        let project_dirs: Vec<(PathBuf, PathBuf, usize)> = self
            .view
            .library
            .projects
            .iter()
            .enumerate()
            .filter(|(_, project)| !project.scripts.is_empty())
            .flat_map(|(project_idx, project)| {
                project.workspaces.iter().map(move |ws| {
                    let raw = ws.directory(project).to_path_buf();
                    let canonical = raw.canonicalize().unwrap_or_else(|_| raw.clone());
                    (raw, canonical, project_idx)
                })
            })
            .collect();
        if project_dirs.is_empty() {
            return false;
        }
        let mut changed = false;
        for (dir, group) in &mut self.terminals {
            if !group.tabs.iter().any(|tab| tab.script_id.is_none()) {
                continue;
            }
            let dir_canon = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            let Some(&(_, _, project_idx)) = project_dirs
                .iter()
                .find(|(raw, canon, _)| raw == dir || canon == &dir_canon)
            else {
                continue;
            };
            if group.reconcile_script_links(&self.view.library.projects[project_idx].scripts) {
                changed = true;
            }
        }
        if changed {
            self.sync_script_state_watcher(cx);
        }
        changed
    }

    pub(super) fn sync_script_state_watcher(&mut self, cx: &mut Context<Self>) {
        if !self.has_any_script_terminal() {
            self.terminal.script_watcher = None;
            self.terminal.last_script_snapshot = (None, Vec::new());
            return;
        }
        self.terminal.last_script_snapshot = self.current_work_dir_script_snapshot();
        if self.terminal.script_watcher.is_some() {
            return;
        }
        self.terminal.script_watcher = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let keep = this.update(cx, |s, cx| {
                    if !s.has_any_script_terminal() {
                        s.terminal.script_watcher = None;
                        s.terminal.last_script_snapshot = (None, Vec::new());
                        return false;
                    }
                    let next = s.current_work_dir_script_snapshot();
                    if next != s.terminal.last_script_snapshot {
                        s.terminal.last_script_snapshot = next;
                        cx.notify();
                    }
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub(super) fn focus_script_terminal(
        &mut self,
        dir: PathBuf,
        script_id: Uuid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (dir, is_current_work_dir) = resolve_terminal_dir(dir, self.view.work_dir.as_deref());
        let Some(tab_id) = self
            .terminals
            .get(&dir)
            .and_then(|group| group.script_state(script_id))
            .map(|state| match state {
                ScriptTerminalState::Busy(id)
                | ScriptTerminalState::Idle(id)
                | ScriptTerminalState::Exited(id) => id,
            })
        else {
            return false;
        };
        if let Some(group) = self.terminals.get_mut(&dir) {
            group.select(tab_id);
        }
        if is_current_work_dir {
            self.panels.select(SideTab::Terminal);
            self.set_right_open(true, w, cx);
            self.attach_active_terminal(&dir, cx);
            self.terminal.bump_tab_reveal();
            self.terminal.focus.focus(w, cx);
            cx.notify();
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn restart_script_terminal(
        &mut self,
        dir: PathBuf,
        script_id: Uuid,
        name: String,
        command: String,
        activate_panel: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Uuid {
        let (resolved_dir, is_current_work_dir) =
            resolve_terminal_dir(dir.clone(), self.view.work_dir.as_deref());
        let existing_idx = self
            .terminals
            .get(&resolved_dir)
            .and_then(|group| group.script_restart_target(script_id));
        let Some(idx) = existing_idx else {
            return self.run_script_in_terminal(
                dir,
                Some(script_id),
                name,
                command,
                activate_panel,
                w,
                cx,
            );
        };
        let theme = terminal_theme(cx);
        let preferred = self.settings.general.terminal_shell;
        let shell = self.settings.resolve_terminal_shell();
        let state_path = UiState::path(&self.ui_state_dir);
        let (tab_id, channel, updates) = {
            let group = self.terminals.entry(resolved_dir.clone()).or_default();
            let tab = &mut group.tabs[idx];
            tab.title = name;
            tab.script_id = Some(script_id);
            tab.last_script_dispatched = Some(Instant::now());
            tab.session = Session::start(resolved_dir.clone(), theme, shell, preferred, state_path);
            group.active = idx;
            (
                tab.id,
                tab.session.channel.clone(),
                tab.session.updates.clone(),
            )
        };
        self.reveal_script_terminal(&resolved_dir, is_current_work_dir, activate_panel, w, cx);
        self.sync_script_state_watcher(cx);
        Self::dispatch_script_command(channel, updates, command, false, cx);
        tab_id
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_script_in_terminal(
        &mut self,
        dir: PathBuf,
        script_id: Option<Uuid>,
        name: String,
        command: String,
        activate_panel: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Uuid {
        let (dir, is_current_work_dir) = resolve_terminal_dir(dir, self.view.work_dir.as_deref());
        let theme = terminal_theme(cx);
        let preferred = self.settings.general.terminal_shell;
        let shell = self.settings.resolve_terminal_shell();
        let state_path = UiState::path(&self.ui_state_dir);
        let reusable = script_id.and_then(|id| {
            self.terminals
                .get(&dir)
                .and_then(|group| group.reusable_script_tab(id))
        });

        let (tab_id, channel, updates, clear_line_first) = match reusable {
            Some((idx, false)) => {
                let group = self.terminals.entry(dir.clone()).or_default();
                let tab = &mut group.tabs[idx];
                tab.title = name;
                tab.last_script_dispatched = Some(Instant::now());
                group.active = idx;
                (
                    tab.id,
                    tab.session.channel.clone(),
                    tab.session.updates.clone(),
                    true,
                )
            }
            Some((idx, true)) => {
                let group = self.terminals.entry(dir.clone()).or_default();
                let tab = &mut group.tabs[idx];
                tab.title = name;
                tab.last_script_dispatched = Some(Instant::now());
                tab.session = Session::start(dir.clone(), theme, shell, preferred, state_path);
                group.active = idx;
                (
                    tab.id,
                    tab.session.channel.clone(),
                    tab.session.updates.clone(),
                    false,
                )
            }
            None => {
                let group = self.terminals.entry(dir.clone()).or_default();
                let tab = group.spawn_tab_with_title(
                    dir.clone(),
                    name,
                    script_id,
                    theme,
                    shell,
                    preferred,
                    state_path,
                );
                (
                    tab.id,
                    tab.session.channel.clone(),
                    tab.session.updates.clone(),
                    false,
                )
            }
        };

        self.reveal_script_terminal(&dir, is_current_work_dir, activate_panel, w, cx);
        self.sync_script_state_watcher(cx);
        Self::dispatch_script_command(channel, updates, command, clear_line_first, cx);
        tab_id
    }

    fn reveal_script_terminal(
        &mut self,
        dir: &PathBuf,
        is_current_work_dir: bool,
        activate_panel: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if activate_panel && is_current_work_dir {
            self.panels.select(SideTab::Terminal);
            self.set_right_open(true, w, cx);
            self.attach_active_terminal(dir, cx);
            self.terminal.bump_tab_reveal();
            self.terminal.focus.focus(w, cx);
            cx.notify();
        } else if is_current_work_dir {
            self.attach_active_terminal(dir, cx);
            self.terminal.bump_tab_reveal();
            cx.notify();
        }
    }

    fn dispatch_script_command(
        channel: Channel,
        mut updates: tokio::sync::watch::Receiver<TerminalUpdate>,
        command: String,
        clear_line_first: bool,
        cx: &mut Context<Self>,
    ) {
        let mut normalized = command.replace("\r\n", "\r").replace('\n', "\r");
        if !normalized.ends_with('\r') {
            normalized.push('\r');
        }
        cx.spawn(async move |_, cx| {
            if clear_line_first {
                // 清空复用终端里可能尚未提交的半截输入，避免与新脚本拼接。
                let _ = channel.send(TerminalInput::Text("\x03".into()));
                cx.background_executor()
                    .timer(Duration::from_millis(60))
                    .await;
                let _ = channel.send(TerminalInput::Text(normalized));
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let status = updates.borrow().status.clone();
                match status {
                    TerminalStatus::Running => break,
                    TerminalStatus::Exited(_) => return,
                    TerminalStatus::Starting => {
                        if Instant::now() >= deadline {
                            return;
                        }
                        if updates.changed().await.is_err() {
                            return;
                        }
                    }
                }
            }
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let _ = channel.send(TerminalInput::Text(normalized));
        })
        .detach();
    }

    pub(super) fn ensure_side_terminal(&mut self, restart: bool, cx: &mut Context<Self>) {
        let Some(dir) = self.view.work_dir.clone() else {
            return;
        };
        let theme = terminal_theme(cx);
        let preferred = self.settings.general.terminal_shell;
        let shell = self.settings.resolve_terminal_shell();
        let state_path = UiState::path(&self.ui_state_dir);
        let group = self.terminals.entry(dir.clone()).or_default();
        if restart
            && group.active_tab().is_some_and(|tab| {
                matches!(
                    tab.session.updates.borrow().status,
                    TerminalStatus::Exited(_)
                )
            })
        {
            group.restart_active(dir.clone(), theme, shell, preferred, state_path);
        } else if group.tabs.is_empty() {
            group.spawn_tab(dir.clone(), theme, shell, preferred, state_path);
        }
        self.attach_active_terminal(&dir, cx);
        self.terminal.bump_tab_reveal();
    }

    fn spawn_side_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.view.work_dir.clone() else {
            return;
        };
        let theme = terminal_theme(cx);
        let preferred = self.settings.general.terminal_shell;
        let shell = self.settings.resolve_terminal_shell();
        let state_path = UiState::path(&self.ui_state_dir);
        self.terminals.entry(dir.clone()).or_default().spawn_tab(
            dir.clone(),
            theme,
            shell,
            preferred,
            state_path,
        );
        self.attach_active_terminal(&dir, cx);
        self.terminal.bump_tab_reveal();
        self.terminal.focus.focus(window, cx);
        cx.notify();
    }

    fn select_side_terminal_tab(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.view.work_dir.clone() else {
            return;
        };
        if let Some(group) = self.terminals.get_mut(&dir)
            && group.select(id)
        {
            self.attach_active_terminal(&dir, cx);
            self.terminal.bump_tab_reveal();
            self.terminal.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn close_side_terminal_tab(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.close_side_terminal_tabs(vec![id], None, window, cx);
    }

    fn close_side_terminal_tabs(
        &mut self,
        ids: Vec<Uuid>,
        keep_active: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.view.work_dir.clone() else {
            return;
        };
        let (changed, empty) = if let Some(group) = self.terminals.get_mut(&dir) {
            let changed = group.close_tabs(&ids, keep_active);
            (changed, group.tabs.is_empty())
        } else {
            return;
        };
        if !changed {
            return;
        }
        if empty {
            self.terminals.remove(&dir);
            self.terminal.clear();
            self.terminal.tab_scroll.set_offset(point(px(0.), px(0.)));
            self.terminal.tab_reveal = TerminalTabReveal::default();
        } else {
            self.attach_active_terminal(&dir, cx);
            self.terminal.bump_tab_reveal();
            self.terminal.focus.focus(window, cx);
        }
        self.sync_script_state_watcher(cx);
        cx.notify();
    }

    pub(super) fn close_workspace_terminals(&mut self, dir: &std::path::Path) {
        let canon = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let keys: Vec<PathBuf> = self
            .terminals
            .keys()
            .filter(|k| k.canonicalize().unwrap_or_else(|_| (*k).clone()) == canon)
            .cloned()
            .collect();
        for key in keys {
            if let Some(mut group) = self.terminals.remove(&key) {
                let tab_ids: Vec<Uuid> = group.tabs.iter().map(|t| t.id).collect();
                group.close_tabs(&tab_ids, None);
            }
            if self.view.work_dir.as_ref() == Some(&key) {
                self.terminal.clear();
                self.terminal.tab_scroll.set_offset(point(px(0.), px(0.)));
                self.terminal.tab_reveal = TerminalTabReveal::default();
            }
        }
    }

    fn show_terminal_tab_menu(
        &mut self,
        tab_id: Uuid,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.view.work_dir.as_ref() else {
            return;
        };
        let Some(group) = self.terminals.get(dir) else {
            return;
        };
        let Some(target) = group.tabs.iter().find(|tab| tab.id == tab_id) else {
            return;
        };
        let terminal_id = target.session.worker_id.to_string();
        let other_ids: Vec<Uuid> = group
            .tabs
            .iter()
            .filter(|tab| tab.id != tab_id)
            .map(|tab| tab.id)
            .collect();
        let all_ids: Vec<Uuid> = group.tabs.iter().map(|tab| tab.id).collect();
        let idle_ids: Vec<Uuid> = group
            .tabs
            .iter()
            .filter(|tab| is_idle_terminal_tab(&tab.session.updates.borrow()))
            .map(|tab| tab.id)
            .collect();
        cx.stop_propagation();
        let weak = cx.weak_entity();
        self.show_menu_at(event.position, window, cx, move |menu| {
            build_terminal_tab_menu_items(
                menu,
                weak,
                tab_id,
                terminal_id,
                other_ids,
                all_ids,
                idle_ids,
            )
        });
    }

    fn reorder_side_terminal_slot(
        &mut self,
        dir: &std::path::Path,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(group) = self.terminals.get_mut(dir)
            && group.reorder_slot(from, to)
        {
            self.terminal.bump_tab_reveal();
            cx.notify();
        }
    }

    pub(super) fn side_terminal(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let group = self
            .view
            .work_dir
            .as_ref()
            .and_then(|dir| self.terminals.get(dir));
        let Some(group) = group else {
            return col()
                .track_focus(&self.terminal.focus)
                .flex_1()
                .min_h_0()
                .min_w_0()
                .child(
                    row()
                        .h(STRIP_HEIGHT)
                        .w_full()
                        .flex_shrink_0()
                        .px(px(8.))
                        .justify_end()
                        .items_center()
                        .child(self.panel_expand_button(
                            "terminal-empty-panel-expand",
                            30.,
                            8.,
                            &surfaces,
                            cx,
                        )),
                )
                .child(
                    col()
                        .flex_1()
                        .justify_center()
                        .items_center()
                        .gap_2()
                        .child(hint(
                            if self.view.work_dir.is_some() {
                                t("No open terminals", "当前没有打开的终端")
                            } else {
                                t(
                                    "Select a valid project directory to open a terminal",
                                    "选择可用的项目目录后打开终端",
                                )
                            },
                            cx,
                        ))
                        .when(self.view.work_dir.is_some(), |d| {
                            d.child(
                                Button::new("start-side-terminal")
                                    .small()
                                    .primary()
                                    .icon(Asset::Plus)
                                    .label(t("New Terminal", "新建终端"))
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.spawn_side_terminal_tab(w, cx);
                                    })),
                            )
                        }),
                );
        };
        let Some(active_tab) = group.active_tab() else {
            return col();
        };
        let work_dir = self.view.work_dir.clone().unwrap();
        let tab_count = group.tabs.len();
        let active_id = active_tab.id;
        let active_index = group
            .tabs
            .iter()
            .position(|tab| tab.id == active_id)
            .unwrap_or(0);
        let reveal_dir = work_dir.clone();
        let reveal_epoch = self.terminal.tab_reveal_epoch;
        let session = &active_tab.session;
        let status = &self.terminal.updates.status;
        let exited = matches!(status, TerminalStatus::Exited(_));
        let background = self.terminal.updates.screen.as_ref().map_or_else(
            || Surfaces::new(cx).terminal,
            |grid| rgb(grid.background).into(),
        );
        let opacity = if self.settings.appearance.frosted_glass {
            0.44
        } else {
            1.
        };
        let hover_bg = surfaces.over;
        let soft_fg = surfaces.soft;
        let term_list_id = drag_sort::SortListId::TerminalTabs(work_dir.clone());
        let frosted = self.settings.appearance.frosted_glass;
        let mut term_tab_els = Vec::with_capacity(tab_count);
        for (tab_index, tab) in group.tabs.iter().enumerate() {
            let id = tab.id;
            let selected = id == active_id;
            let running = matches!(tab.session.updates.borrow().status, TerminalStatus::Running);
            let title = if selected && exited {
                tf!("{} (Exited)", "{} (已退出)", tab.title)
            } else {
                tab.title.clone()
            };
            let motion = drag_sort::slot_motion(&term_list_id, tab_index, window, cx);
            let drag_dir = work_dir.clone();
            let drag_list = term_list_id.clone();
            let ghost = drag_sort::GhostSpec {
                label: SharedString::from(tab.title.clone()),
                subtitle: None,
                icon: drag_sort::GhostIcon::StatusDot(running),
                icon_color: None,
                size: None,
                max_height: Some(px(32.)),
                radius: px(10.),
                compact: true,
                frosted,
            };
            let tab_el = row()
                .id(SharedString::from(format!("terminal-tab-{id}")))
                .h(px(32.))
                .px_2p5()
                .gap_1p5()
                .flex_shrink_0()
                .rounded(px(10.))
                .border_1()
                .text_size(rems(0.8125))
                .cursor_pointer()
                .when(selected, |d| {
                    d.bg(surfaces.tint)
                        .border_color(surfaces.accent_edge)
                        .text_color(cx.theme().foreground)
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!selected, |d| {
                    d.border_color(transparent_black())
                        .text_color(surfaces.sub)
                        .hover(move |s| s.bg(hover_bg).text_color(soft_fg))
                })
                .when(tab_count > 1, |d| {
                    d.on_drag(
                        drag_sort::DragTerminalTab {
                            dir: drag_dir,
                            slot: tab_index,
                            spec: ghost,
                        },
                        move |drag, _, _, cx| {
                            let mut spec = drag.spec.clone();
                            spec.size = drag_sort::begin_drag(
                                drag_list.clone(),
                                drag_sort::SortAxis::Horizontal,
                                drag.slot,
                                cx,
                            );
                            drag_sort::DragGhost::spawn(spec, cx)
                        },
                    )
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |s, event, w, cx| {
                        s.show_terminal_tab_menu(id, event, w, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |s, _, w, cx| {
                        cx.stop_propagation();
                        s.close_side_terminal_tab(id, w, cx);
                    }),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.select_side_terminal_tab(id, w, cx);
                }))
                .child(dot(running, cx))
                .child(div().whitespace_nowrap().child(title))
                .child(
                    Button::new(SharedString::from(format!("close-terminal-tab-{id}")))
                        .ghost()
                        .xsmall()
                        .size(px(18.))
                        .rounded(px(4.))
                        .icon(
                            Icon::new(IconName::Close)
                                .with_size(px(11.))
                                .text_color(surfaces.mut_fg),
                        )
                        .tooltip(t("Close This Terminal", "关闭此终端"))
                        .accessibility_label(t("Close This Terminal", "关闭此终端"))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.close_side_terminal_tab(id, w, cx);
                        })),
                );
            term_tab_els.push(drag_sort::wrap_animated_tab(
                tab_el,
                motion,
                px(10.),
                false,
                cx,
            ));
        }

        let prepaint_term = term_list_id.clone();
        let move_term = term_list_id.clone();
        let drop_term = term_list_id;
        let move_dir = work_dir.clone();
        let check_dir = work_dir.clone();
        let drop_dir = work_dir.clone();

        col()
            .flex_1()
            .min_h_0()
            .rounded(PANE_RADIUS - px(1.))
            .overflow_hidden()
            .child(
                row()
                    .h(STRIP_HEIGHT)
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .gap_1p5()
                    .px(px(8.))
                    .border_b_1()
                    .border_color(surfaces.line)
                    .on_children_prepainted(cx.processor(move |s, _, window, cx| {
                        let viewport_px =
                            f32::from(s.terminal.tab_scroll.bounds().size.width).round() as i32;
                        let current = TerminalTabReveal {
                            work_dir: reveal_dir.clone(),
                            active_id: Some(active_id),
                            active_index,
                            tab_count,
                            viewport_px,
                            epoch: reveal_epoch,
                        };
                        if s.terminal.tab_reveal != current {
                            let dir_changed = s.terminal.tab_reveal.work_dir != current.work_dir;
                            if dir_changed {
                                s.terminal.tab_scroll.set_offset(point(px(0.), px(0.)));
                            }
                            let mut redraw = dir_changed;
                            if let Some(changed) = scroll_edges::reveal_horizontal_tab(
                                &s.terminal.tab_scroll,
                                active_index,
                            ) {
                                redraw |= changed;
                                s.terminal.tab_reveal = current;
                            }
                            if redraw {
                                let view = cx.entity_id();
                                window.on_next_frame(move |_, cx| cx.notify(view));
                            }
                        }
                    }))
                    .child(
                        row()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child({
                                let term_scroll = self.terminal.tab_scroll.clone();
                                row()
                                    .on_children_prepainted(move |_, _, cx| {
                                        drag_sort::record_scroll_layout(
                                            prepaint_term.clone(),
                                            drag_sort::SortAxis::Horizontal,
                                            &term_scroll,
                                            tab_count,
                                            cx,
                                        );
                                    })
                                    .id("terminal-tab-strip")
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .overflow_x_scroll()
                                    .track_scroll(&self.terminal.tab_scroll)
                                    .when(tab_count > 1, |r| {
                                        r.on_drag_move(cx.listener(
                                            move |_,
                                                  event: &DragMoveEvent<
                                                drag_sort::DragTerminalTab,
                                            >,
                                                  _,
                                                  cx| {
                                                if event.drag(cx).dir == move_dir
                                                    && drag_sort::update_pointer(
                                                        &move_term,
                                                        event.event.position,
                                                        None,
                                                        cx,
                                                    )
                                                {
                                                    cx.notify();
                                                }
                                            },
                                        ))
                                        .can_drop(move |drag, _, _| {
                                            drag.downcast_ref::<drag_sort::DragTerminalTab>()
                                                .is_some_and(|d| d.dir == check_dir)
                                        })
                                        .on_drop(cx.listener(
                                            move |s, drag: &drag_sort::DragTerminalTab, _, cx| {
                                                if drag.dir != drop_dir {
                                                    return;
                                                }
                                                if let Some((from, to)) =
                                                    drag_sort::take_drop(&drop_term, cx)
                                                    && from != to
                                                {
                                                    s.reorder_side_terminal_slot(
                                                        &drop_dir, from, to, cx,
                                                    );
                                                }
                                            },
                                        ))
                                    })
                                    .children(term_tab_els)
                            })
                            .child(ScrollableMask::vertical_wheel(&self.terminal.tab_scroll)),
                    )
                    .when(exited, |d| {
                        d.child(
                            Button::new("reopen-side-terminal")
                                .small()
                                .ghost()
                                .h(px(30.))
                                .px_2p5()
                                .rounded(px(8.))
                                .label(t("Reopen", "重新打开"))
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.ensure_side_terminal(true, cx);
                                    s.terminal.focus.focus(w, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("new-side-terminal-tab")
                            .ghost()
                            .small()
                            .size(px(30.))
                            .flex_shrink_0()
                            .rounded(px(8.))
                            .icon(Asset::Plus)
                            .tooltip(t("New Terminal Tab", "新建终端标签"))
                            .accessibility_label(t("New Terminal Tab", "新建终端标签"))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.spawn_side_terminal_tab(w, cx);
                            })),
                    )
                    .child(self.panel_expand_button(
                        "terminal-panel-expand",
                        30.,
                        8.,
                        &surfaces,
                        cx,
                    )),
            )
            .child(
                self.terminal_grid(session, window, cx)
                    .bg(background.opacity(opacity)),
            )
    }

    fn terminal_metrics(
        &self,
        target: TerminalTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (SharedString, f32, f32, f32) {
        struct TerminalMetricCache {
            family: SharedString,
            font_size_bits: u32,
            cell_w: f32,
        }

        let family = mono_font(cx);
        // Leave room for interactive CLI menus in the fixed-height settings pane.
        let font_size = match target {
            TerminalTarget::Provider => 12.,
            TerminalTarget::Side => f32::from(self.settings.appearance.size).clamp(12., 18.),
        };
        let font_size_bits = font_size.to_bits();
        let fg = cx.theme().foreground;
        let measure = |window: &mut Window, family: SharedString| {
            let sample = "0000000000";
            let run = TextRun {
                len: sample.len(),
                font: Font {
                    family,
                    ..Default::default()
                },
                color: fg,
                ..Default::default()
            };
            let measured = f32::from(
                window
                    .text_system()
                    .shape_line(sample.into(), px(font_size), &[run], None)
                    .width,
            ) / 10.;
            if measured.is_finite() && measured >= 4. {
                measured.clamp(6., 24.)
            } else {
                CELL_W
            }
        };
        let metrics_key = match target {
            TerminalTarget::Provider => "provider-terminal-cell-metrics",
            TerminalTarget::Side => "terminal-cell-metrics",
        };
        let cache = window.use_keyed_state(metrics_key, cx, |window, _| {
            let cell_w = measure(window, family.clone());
            TerminalMetricCache {
                family: family.clone(),
                font_size_bits,
                cell_w,
            }
        });
        let needs_remeasure = {
            let current = cache.read(cx);
            current.family != family || current.font_size_bits != font_size_bits
        };
        if needs_remeasure {
            let cell_w = measure(window, family.clone());
            cache.update(cx, |state, _| {
                state.family = family.clone();
                state.font_size_bits = font_size_bits;
                state.cell_w = cell_w;
            });
        }
        let cell_w = cache.read(cx).cell_w;
        let cell_h = match target {
            TerminalTarget::Provider => 16.,
            TerminalTarget::Side => (font_size * (CELL_H / 14.)).round().clamp(16., 32.),
        };
        (family, font_size, cell_w, cell_h)
    }

    fn terminal_target_focus(&self, target: TerminalTarget) -> &FocusHandle {
        match target {
            TerminalTarget::Side => &self.terminal.focus,
            TerminalTarget::Provider => &self.settings.provider_terminal.focus,
        }
    }

    fn terminal_target_marked(&self, target: TerminalTarget) -> &Rc<RefCell<String>> {
        match target {
            TerminalTarget::Side => &self.terminal.marked,
            TerminalTarget::Provider => &self.settings.provider_terminal.marked,
        }
    }

    fn terminal_target_input(&self, target: TerminalTarget) -> Option<&Channel> {
        match target {
            TerminalTarget::Side => self.terminal.input(),
            TerminalTarget::Provider => self.settings.provider_terminal.input(),
        }
    }

    fn terminal_target_is_session(&self, target: TerminalTarget, channel: &Channel) -> bool {
        match target {
            TerminalTarget::Side => self.terminal.is_session(channel),
            TerminalTarget::Provider => self.settings.provider_terminal.is_session(channel),
        }
    }

    fn terminal_target_scroll_state(&self, target: TerminalTarget) -> crate::terminal::ScrollState {
        match target {
            TerminalTarget::Side => self
                .terminal
                .updates
                .screen
                .as_deref()
                .map_or_default(|g| g.scroll),
            TerminalTarget::Provider => self.settings.provider_terminal.scroll_state(),
        }
    }

    fn terminal_target_scroll_remainder(&self, target: TerminalTarget) -> &Cell<f32> {
        match target {
            TerminalTarget::Side => &self.terminal.scroll_remainder,
            TerminalTarget::Provider => &self.settings.provider_terminal.scroll_remainder,
        }
    }

    fn terminal_target_scrollbar(&self, target: TerminalTarget) -> &TerminalScrollbarHandle {
        match target {
            TerminalTarget::Side => &self.terminal.scrollbar,
            TerminalTarget::Provider => &self.settings.provider_terminal.scrollbar,
        }
    }

    fn terminal_target_pointer(&self, target: TerminalTarget) -> &TerminalPointerState {
        match target {
            TerminalTarget::Side => &self.terminal.pointer,
            TerminalTarget::Provider => &self.settings.provider_terminal.pointer,
        }
    }

    fn terminal_target_screen(&self, target: TerminalTarget) -> Option<&crate::terminal::Screen> {
        match target {
            TerminalTarget::Side => self.terminal.updates.screen.as_deref(),
            TerminalTarget::Provider => self.settings.provider_terminal.screen(),
        }
    }

    fn show_terminal_grid_menu(
        &mut self,
        target: TerminalTarget,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let screen = self.terminal_target_screen(target);
        let selected_text = screen.and_then(|g| g.selection.clone());
        let screen_text = screen
            .map(|g| g.text.trim_end_matches('\n').to_owned())
            .filter(|s| !s.is_empty());
        let channel = self.terminal_target_input(target).cloned();
        let clipboard_text = cx.read_from_clipboard().and_then(|c| c.text());
        let can_copy = selected_text.is_some();
        let can_paste = channel.is_some() && clipboard_text.as_ref().is_some_and(|s| !s.is_empty());
        let can_select_all = channel.is_some() && screen_text.is_some();
        let copy_all_fallback = if channel.is_none() && selected_text.is_none() {
            screen_text
        } else {
            None
        };
        let weak = cx.weak_entity();
        self.show_menu_at(position, window, cx, move |menu| {
            let ws_copy = weak.clone();
            let ws_paste = weak.clone();
            let ws_select = weak.clone();
            let paste_channel = channel.clone();
            let select_channel = channel.clone();
            let menu = menu
                .item(
                    PopupMenuItem::new(t("Copy (Ctrl+C)", "复制（Ctrl+C）"))
                        .icon(Asset::Copy)
                        .disabled(!can_copy)
                        .on_click(move |_, w, cx| {
                            if let Some(text) = selected_text.as_ref() {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            }
                            let _ = ws_copy.update(cx, |s, cx| {
                                s.terminal_target_focus(target).focus(w, cx);
                                cx.notify();
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(t("Paste (Ctrl+V)", "粘贴（Ctrl+V）"))
                        .icon(Asset::FileText)
                        .disabled(!can_paste)
                        .on_click(move |_, w, cx| {
                            if let (Some(ch), Some(text)) =
                                (paste_channel.as_ref(), clipboard_text.as_deref())
                            {
                                let result =
                                    TerminalInput::clipboard(text).and_then(|i| ch.send(i));
                                let _ = ws_paste.update(cx, |s, cx| {
                                    if let Err(error) = result {
                                        s.error = Some(error.to_string());
                                    }
                                    s.terminal_target_focus(target).focus(w, cx);
                                    cx.notify();
                                });
                            }
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(t("Select All (Ctrl+Shift+A)", "全选（Ctrl+Shift+A）"))
                        .icon(Asset::Layers)
                        .disabled(!can_select_all)
                        .on_click(move |_, w, cx| {
                            if let Some(ch) = select_channel.as_ref() {
                                let _ = ch.send(TerminalInput::SelectAll);
                            }
                            let _ = ws_select.update(cx, |s, cx| {
                                s.terminal_target_focus(target).focus(w, cx);
                                cx.notify();
                            });
                        }),
                );
            if let Some(all_text) = copy_all_fallback {
                let ws_all = weak.clone();
                menu.item(
                    PopupMenuItem::new(t("Copy Screen Output", "复制屏幕内容"))
                        .icon(Asset::ScrollText)
                        .on_click(move |_, w, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(all_text.clone()));
                            let _ = ws_all.update(cx, |s, cx| {
                                s.terminal_target_focus(target).focus(w, cx);
                                cx.notify();
                            });
                        }),
                )
            } else {
                menu
            }
        });
    }

    fn terminal_grid(
        &self,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.render_terminal_grid(
            TerminalTarget::Side,
            "side-output",
            session,
            &self.terminal.updates,
            window,
            cx,
        )
    }

    pub(super) fn render_terminal_grid(
        &self,
        target: TerminalTarget,
        id: &'static str,
        session: &Session,
        updates: &TerminalUpdate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let focus = self.terminal_target_focus(target);
        let size_tx = session.size.clone();
        let grid = updates.screen.as_deref();
        let scrollbar_handle = self.terminal_target_scrollbar(target).clone();
        scrollbar_handle.sync(
            grid.map_or_default(|g| g.scroll),
            self.terminal_target_input(target).cloned(),
        );
        let (font_family, font_size, cell_w, cell_h) = self.terminal_metrics(target, window, cx);
        let (col_idx, row_idx) = grid.and_then(|g| g.cursor).unwrap_or_default();
        let caret = point(
            px(f32::from(col_idx) * cell_w),
            px(f32::from(row_idx) * cell_h),
        );
        let message = match &updates.status {
            TerminalStatus::Starting => tf!("Starting {}…", "正在启动 {}…", session.shell_name),
            TerminalStatus::Running => session.shell_name.to_owned(),
            TerminalStatus::Exited(message) => message.clone(),
        };
        div()
            .id(id)
            .accessibility_id(id)
            .role(Role::Log)
            .when(window.is_a11y_active(), |el| {
                el.aria_label(grid.map_or_else(|| message.clone(), |g| g.text.clone()))
            })
            .track_focus(focus)
            .key_context("YiTerminal")
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, event: &MouseDownEvent, w, cx| {
                    s.terminal_target_focus(target).focus(w, cx);
                    let pointer = s.terminal_target_pointer(target).clone();
                    if let Some(channel) = s.terminal_target_input(target)
                        && let Some((x, y)) = pointer.cell_coords(event.position)
                    {
                        pointer.set_selecting(true);
                        let _ = channel.send(TerminalInput::SelectPress {
                            x,
                            y,
                            click_count: event.click_count,
                            shift: event.modifiers.shift,
                            alt: event.modifiers.alt,
                        });
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, event: &MouseDownEvent, w, cx| {
                    s.terminal_target_focus(target).focus(w, cx);
                    cx.stop_propagation();
                    s.show_terminal_grid_menu(target, event.position, w, cx);
                }),
            )
            .on_click(cx.listener(move |s, _, w, cx| {
                s.terminal_target_focus(target).focus(w, cx);
                cx.notify();
            }))
            .on_key_down(cx.listener(move |s, event: &KeyDownEvent, w, cx| {
                if !s.terminal_target_focus(target).is_focused(w) {
                    return;
                }
                let k = &event.keystroke;
                let screen = s.terminal_target_screen(target);
                let has_selection = screen.is_some_and(|g| g.has_selection);
                let selected_text = screen.and_then(|g| g.selection.clone());
                let action = classify_terminal_key(k, has_selection, cx);
                if let TerminalKeyAction::Copy { clear_selection } = action {
                    if let Some(text) = selected_text {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    if clear_selection && let Some(channel) = s.terminal_target_input(target) {
                        let _ = channel.send(TerminalInput::ClearSelection);
                    }
                    cx.stop_propagation();
                    return;
                }

                let Some(channel) = s.terminal_target_input(target) else {
                    return;
                };
                let result = match action {
                    TerminalKeyAction::Copy { .. } => unreachable!(),
                    TerminalKeyAction::SelectAll => channel.send(TerminalInput::SelectAll),
                    TerminalKeyAction::Paste => cx
                        .read_from_clipboard()
                        .and_then(|c| c.text())
                        .map_or(Ok(()), |text| {
                            TerminalInput::clipboard(&text).and_then(|input| channel.send(input))
                        }),
                    TerminalKeyAction::ScrollPage { up } => {
                        let page = s
                            .terminal_target_scroll_state(target)
                            .len
                            .saturating_sub(1)
                            .max(1) as i32;
                        let delta = if up { -page } else { page };
                        s.terminal_target_scrollbar(target).clear_optimistic();
                        channel.send(TerminalInput::Scroll(delta))
                    }
                    TerminalKeyAction::ForwardToPty => {
                        s.terminal_target_scrollbar(target).clear_optimistic();
                        channel.send(TerminalInput::Key {
                            keystroke: k.clone(),
                            repeat: event.is_held,
                        })
                    }
                };
                if let Err(error) = result {
                    s.error = Some(error.to_string());
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_scroll(cx.listener(move |s, e: &ScrollEvent, _, cx| {
                let dy: f32 = e.delta.pixel_delta(px(cell_h)).y.into();
                let remainder_cell = s.terminal_target_scroll_remainder(target);
                if matches!(e.touch_phase, TouchPhase::Ended) {
                    remainder_cell.set(0.);
                    return;
                }
                if dy == 0. {
                    return;
                }
                let Some(channel) = s.terminal_target_input(target) else {
                    remainder_cell.set(0.);
                    return;
                };
                let dir = if dy > 0. { -1 } else { 1 };
                let scroll = s.terminal_target_scroll_state(target);
                // Inline provider terminal sits inside Settings' vertical scroller:
                // only claim the wheel when the terminal itself can scroll in that direction.
                if target == TerminalTarget::Provider && !scroll.can_scroll(dir) {
                    remainder_cell.set(0.);
                    return;
                }
                let mut rem = remainder_cell.get();
                let lines = accumulate_terminal_scroll_lines(&mut rem, dy, cell_h);
                remainder_cell.set(rem);
                if lines != 0 {
                    s.terminal_target_scrollbar(target).clear_optimistic();
                    let _ = channel.send(TerminalInput::Scroll(lines));
                }
                cx.stop_propagation();
            }))
            .flex_1()
            .min_h_0()
            .min_w_0()
            .relative()
            .overflow_hidden()
            .rounded_b(match target {
                TerminalTarget::Side => PANE_RADIUS - px(1.),
                TerminalTarget::Provider => px(11.),
            })
            .border_1()
            .border_color(transparent_black())
            .focus(|d| d.border_color(cx.theme().ring))
            .px(px(SIDE_PANEL_INSET))
            .py_2()
            .child(self.terminal_cells(
                target,
                updates,
                size_tx,
                caret,
                grid,
                &message,
                font_family,
                font_size,
                cell_w,
                cell_h,
                window,
                cx,
            ))
            .when(!window.is_inspector_picking(cx), |d| {
                d.child(TerminalScrollbarOverlay::new(
                    (ElementId::Name(id.into()), "scrollbar"),
                    scrollbar_handle,
                ))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn terminal_cells(
        &self,
        target: TerminalTarget,
        updates: &TerminalUpdate,
        size_tx: tokio::sync::watch::Sender<Option<(u16, u16)>>,
        caret: Point<Pixels>,
        grid: Option<&crate::terminal::Screen>,
        message: &str,
        font_family: SharedString,
        font_size: f32,
        cell_w: f32,
        cell_h: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let focus = self.terminal_target_focus(target).clone();
        let marked = self.terminal_target_marked(target).clone();
        let pointer = self.terminal_target_pointer(target).clone();
        let prepaint_pointer = pointer.clone();
        let scrollbar = self.terminal_target_scrollbar(target).clone();
        let input_channel = self.terminal_target_input(target).cloned();
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(b) = bounds.first() {
                            prepaint_pointer.set_metrics(*b, cell_w, cell_h);
                            let w: f32 = b.size.width.into();
                            let h: f32 = b.size.height.into();
                            let next = Some((
                                (w / cell_w).floor().clamp(2., 500.) as u16,
                                (h / cell_h).floor().clamp(2., 250.) as u16,
                            ));
                            size_tx.send_if_modified(|s| {
                                if *s == next {
                                    return false;
                                }
                                *s = next;
                                true
                            });
                        }
                    })
                    .child(div().size_full()),
            )
            .child(if let Some(g) = grid {
                terminal_lines(g, target, cell_w, cell_h, window, cx)
                    .font_family(font_family.clone())
                    .text_size(px(font_size))
                    .line_height(px(cell_h))
            } else {
                col()
                    .size_full()
                    .justify_center()
                    .items_center()
                    .px_3()
                    .child(if matches!(updates.status, TerminalStatus::Starting) {
                        connection_indicator(message, true, cx).into_any_element()
                    } else {
                        hint(message.to_owned(), cx).into_any_element()
                    })
            })
            .when_some(input_channel, |d, channel| {
                let workspace = cx.weak_entity();
                let composition = marked.borrow().clone();
                d.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, w, cx| {
                            let drag_pointer = pointer.clone();
                            let drag_channel = channel.clone();
                            let drag_scrollbar = scrollbar.clone();
                            let drag_ws = workspace.clone();
                            w.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Bubble || !drag_pointer.is_selecting() {
                                    return;
                                }
                                if event.pressed_button != Some(MouseButton::Left) {
                                    drag_pointer.set_selecting(false);
                                    let coords = drag_pointer.cell_coords(event.position);
                                    let _ =
                                        drag_channel.send(TerminalInput::SelectRelease { coords });
                                    let _ = drag_ws.update(cx, |_, cx| cx.notify());
                                    return;
                                }
                                if let Some((x, y)) = drag_pointer.cell_coords(event.position) {
                                    drag_scrollbar.clear_optimistic();
                                    let _ = drag_channel.send(TerminalInput::SelectDrag {
                                        x,
                                        y,
                                        alt: event.modifiers.alt,
                                    });
                                }
                            });
                            let up_pointer = pointer.clone();
                            let up_channel = channel.clone();
                            let up_ws = workspace.clone();
                            w.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                if phase != DispatchPhase::Bubble
                                    || event.button != MouseButton::Left
                                    || !up_pointer.is_selecting()
                                {
                                    return;
                                }
                                up_pointer.set_selecting(false);
                                let coords = up_pointer.cell_coords(event.position);
                                let _ = up_channel.send(TerminalInput::SelectRelease { coords });
                                let _ = up_ws.update(cx, |_, cx| cx.notify());
                            });
                            w.handle_input(
                                &focus,
                                GridIme {
                                    target,
                                    marked,
                                    caret: Bounds::new(
                                        bounds.origin + caret,
                                        size(px(cell_w), px(cell_h)),
                                    ),
                                    channel,
                                    workspace,
                                },
                                cx,
                            );
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                .when(!composition.is_empty(), |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(caret.x)
                            .top(caret.y)
                            .bg(Surfaces::new(cx).terminal)
                            .text_color(cx.theme().foreground)
                            .font_family(font_family)
                            .text_size(px(font_size))
                            .line_height(px(cell_h))
                            .child(composition),
                    )
                })
            })
    }
}

fn accumulate_terminal_scroll_lines(remainder: &mut f32, dy_px: f32, cell_h: f32) -> i32 {
    if dy_px == 0. || cell_h <= 0. || !dy_px.is_finite() {
        return 0;
    }
    let delta_lines = -dy_px / cell_h;
    if (*remainder > 0. && delta_lines < 0.) || (*remainder < 0. && delta_lines > 0.) {
        *remainder = 0.;
    }
    *remainder += delta_lines;
    let whole = remainder.trunc() as i32;
    *remainder -= whole as f32;
    whole
}

fn build_terminal_tab_menu_items(
    menu: PopupMenu,
    weak: WeakEntity<Workspace>,
    tab_id: Uuid,
    terminal_id: String,
    other_ids: Vec<Uuid>,
    all_ids: Vec<Uuid>,
    idle_ids: Vec<Uuid>,
) -> PopupMenu {
    let close_item =
        |label: &'static str, icon: Asset, ids: Vec<Uuid>, keep_active: Option<Uuid>| {
            let weak = weak.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| {
                    let ids = ids.clone();
                    let _ = weak.update(cx, |workspace, cx| {
                        workspace.close_side_terminal_tabs(ids, keep_active, window, cx);
                    });
                })
        };
    let has_other = !other_ids.is_empty();
    let has_all = !all_ids.is_empty();
    let has_idle = !idle_ids.is_empty();
    menu.item(
        PopupMenuItem::new(t("Copy Terminal ID", "复制终端 ID"))
            .icon(Asset::Copy)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(terminal_id.clone()));
            }),
    )
    .separator()
    .item(close_item(
        t("Close Tab", "关闭标签页"),
        Asset::X,
        vec![tab_id],
        None,
    ))
    .item(
        close_item(
            t("Close Other Tabs", "关闭其他标签页"),
            Asset::CopyX,
            other_ids,
            Some(tab_id),
        )
        .disabled(!has_other),
    )
    .item(
        close_item(
            t("Close All Tabs", "关闭全部标签页"),
            Asset::SquareX,
            all_ids,
            None,
        )
        .disabled(!has_all),
    )
    .item(
        close_item(
            t("Close Idle Tabs", "关闭空闲标签页"),
            Asset::BrushCleaning,
            idle_ids,
            None,
        )
        .disabled(!has_idle),
    )
}

#[cfg(test)]
pub(super) mod tests {
    use super::{
        Session, TerminalGroup, TerminalStatus, TerminalTab, TerminalUpdate, Uuid,
        is_idle_terminal_tab, resolve_terminal_dir,
    };

    pub(in crate::ui) fn mock_tab(title: &str, status: TerminalStatus, busy: bool) -> TerminalTab {
        mock_script_tab(title, None, status, busy)
    }

    fn mock_script_tab(
        title: &str,
        script_id: Option<Uuid>,
        status: TerminalStatus,
        busy: bool,
    ) -> TerminalTab {
        let worker_id = Uuid::new_v4();
        TerminalTab {
            id: Uuid::new_v4(),
            title: title.to_owned(),
            script_id,
            last_script_dispatched: None,
            session: Session::mock_for_test(
                worker_id,
                "PowerShell 7",
                TerminalUpdate {
                    screen: None,
                    status,
                    busy,
                    ..Default::default()
                },
            ),
        }
    }

    #[test]
    fn terminal_idle_classification_matches_status_and_activity() {
        assert!(!is_idle_terminal_tab(&TerminalUpdate {
            screen: None,
            status: TerminalStatus::Starting,
            busy: false,
            ..Default::default()
        }));
        assert!(!is_idle_terminal_tab(&TerminalUpdate {
            screen: None,
            status: TerminalStatus::Running,
            busy: true,
            ..Default::default()
        }));
        assert!(is_idle_terminal_tab(&TerminalUpdate {
            screen: None,
            status: TerminalStatus::Running,
            busy: false,
            ..Default::default()
        }));
        assert!(is_idle_terminal_tab(&TerminalUpdate {
            screen: None,
            status: TerminalStatus::Exited("已退出".into()),
            busy: false,
            ..Default::default()
        }));
    }

    #[test]
    fn terminal_group_close_tabs_handles_idle_other_and_all() {
        let busy = mock_tab("dev", TerminalStatus::Running, true);
        let idle = mock_tab("PowerShell 7", TerminalStatus::Running, false);
        let exited = mock_tab("build", TerminalStatus::Exited("0".into()), false);
        let starting = mock_tab("init", TerminalStatus::Starting, false);

        let busy_id = busy.id;
        let busy_worker = busy.session.worker_id;
        let idle_id = idle.id;
        let exited_id = exited.id;
        let starting_id = starting.id;

        let mut group = TerminalGroup {
            tabs: vec![busy, idle, exited, starting],
            active: 1,
            next_index: 4,
        };

        assert_eq!(
            group.tab_by_worker_id(busy_worker).map(|t| t.id),
            Some(busy_id)
        );

        let idle_ids: Vec<Uuid> = group
            .tabs
            .iter()
            .filter(|tab| is_idle_terminal_tab(&tab.session.updates.borrow()))
            .map(|tab| tab.id)
            .collect();
        assert_eq!(idle_ids, vec![idle_id, exited_id]);
        assert!(group.close_tabs(&idle_ids, None));
        let remaining: Vec<Uuid> = group.tabs.iter().map(|tab| tab.id).collect();
        assert_eq!(remaining, vec![busy_id, starting_id]);
        assert_eq!(group.active_tab().map(|tab| tab.id), Some(starting_id));

        // 关闭其他标签页，保持选中 busy_id
        assert!(group.close_tabs(&[starting_id], Some(busy_id)));
        assert_eq!(group.tabs.len(), 1);
        assert_eq!(group.active_tab().map(|tab| tab.id), Some(busy_id));

        // 关闭全部标签页
        assert!(group.close_tabs(&[busy_id], None));
        assert!(group.tabs.is_empty());
        assert_eq!(group.active, 0);
    }

    #[test]
    fn resolve_terminal_dir_matches_canonical_and_raw_workspace_paths() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let raw_dir = root.path().to_path_buf();
        let canonical_dir = raw_dir.canonicalize().unwrap();
        let other_canonical = other.path().canonicalize().unwrap();

        // UI 传入未 canonicalize 的路径时，应匹配 canonicalize 后的 active_work_dir
        let (resolved, is_current) = resolve_terminal_dir(raw_dir.clone(), Some(&canonical_dir));
        assert_eq!(resolved, canonical_dir);
        assert!(is_current);

        // 带相对段的同一目录也应匹配
        let (resolved, is_current) = resolve_terminal_dir(raw_dir.join("."), Some(&canonical_dir));
        assert_eq!(resolved, canonical_dir);
        assert!(is_current);

        // active_work_dir 未 canonicalize 时仍应匹配并返回 active_work_dir 作为分组 key
        let (resolved, is_current) = resolve_terminal_dir(canonical_dir.clone(), Some(&raw_dir));
        assert_eq!(resolved, raw_dir);
        assert!(is_current);

        // 不同工作区不应误判为当前工作区，但仍规范化分组 key
        let (resolved, is_current) =
            resolve_terminal_dir(other.path().to_path_buf(), Some(&canonical_dir));
        assert_eq!(resolved, other_canonical);
        assert!(!is_current);

        // 当前无活动工作区时返回 canonical 路径且不激活
        let (resolved, is_current) = resolve_terminal_dir(raw_dir, None);
        assert_eq!(resolved, canonical_dir);
        assert!(!is_current);
    }

    #[test]
    fn script_terminal_reuse_state_and_restart_selection() {
        use super::{Instant, ScriptTerminalState};

        let build_id = Uuid::new_v4();
        let dev_id = Uuid::new_v4();
        let other_id = Uuid::new_v4();

        let dev_busy = mock_script_tab("dev", Some(dev_id), TerminalStatus::Running, true);
        let build_exited = mock_script_tab(
            "build",
            Some(build_id),
            TerminalStatus::Exited("0".into()),
            false,
        );
        let build_idle = mock_script_tab("build", Some(build_id), TerminalStatus::Running, false);
        let plain = mock_script_tab("PowerShell 7", None, TerminalStatus::Running, false);

        let dev_busy_id = dev_busy.id;
        let build_idle_id = build_idle.id;

        let mut group = TerminalGroup {
            tabs: vec![dev_busy, build_exited, build_idle, plain],
            active: 3,
            next_index: 4,
        };

        // 忙碌脚本：状态为 Busy，不复用（由调用方新开），重启命中该忙碌标签
        assert_eq!(
            group.script_state(dev_id),
            Some(ScriptTerminalState::Busy(dev_busy_id))
        );
        assert_eq!(group.reusable_script_tab(dev_id), None);
        assert_eq!(group.script_restart_target(dev_id), Some(0));

        // 同时有已退出与空闲运行中标签：优先复用空闲运行中标签
        assert_eq!(
            group.script_state(build_id),
            Some(ScriptTerminalState::Idle(build_idle_id))
        );
        assert_eq!(group.reusable_script_tab(build_id), Some((2, false)));

        // 刚派发命令 1 秒内防抖判忙，不重复塞入同一标签，改由已退出标签原地重启
        group.tabs[2].last_script_dispatched = Some(Instant::now());
        assert_eq!(
            group.script_state(build_id),
            Some(ScriptTerminalState::Busy(build_idle_id))
        );
        assert_eq!(group.reusable_script_tab(build_id), Some((1, true)));
        assert_eq!(group.script_restart_target(build_id), Some(2));

        // 无匹配脚本
        assert_eq!(group.script_state(other_id), None);
        assert_eq!(group.reusable_script_tab(other_id), None);
    }

    #[test]
    fn reconcile_script_links_and_counts_restore_legacy_tabs() {
        use super::ScriptTerminalState;
        use crate::store::ProjectScript;

        let build_id = Uuid::new_v4();
        let serve_id = Uuid::new_v4();
        let scripts = vec![
            ProjectScript {
                id: build_id,
                name: "编译 Release".into(),
                command: "cargo build --release".into(),
                description: String::new(),
            },
            ProjectScript {
                id: serve_id,
                name: "启动官网服务".into(),
                command: "node serve.mjs".into(),
                description: String::new(),
            },
        ];

        // 模拟旧版本保活终端：编译 Release 缺少 script_id，启动官网服务已带 script_id，另有一个普通终端
        let legacy_build = mock_script_tab("编译 Release", None, TerminalStatus::Running, false);
        let serve_busy = mock_script_tab(
            "启动官网服务",
            Some(serve_id),
            TerminalStatus::Running,
            true,
        );
        let plain = mock_script_tab("PowerShell 7", None, TerminalStatus::Running, false);

        let build_tab_id = legacy_build.id;
        let serve_tab_id = serve_busy.id;

        let mut group = TerminalGroup {
            tabs: vec![legacy_build, serve_busy, plain],
            active: 0,
            next_index: 3,
        };

        assert_eq!(group.script_counts(), (1, 1));
        assert!(group.reconcile_script_links(&scripts));
        assert!(!group.reconcile_script_links(&scripts));

        assert_eq!(group.tabs[0].script_id, Some(build_id));
        assert_eq!(group.tabs[1].script_id, Some(serve_id));
        assert_eq!(group.tabs[2].script_id, None);
        assert_eq!(group.script_counts(), (1, 2));
        assert_eq!(
            group.script_state(build_id),
            Some(ScriptTerminalState::Idle(build_tab_id))
        );
        assert_eq!(
            group.script_state(serve_id),
            Some(ScriptTerminalState::Busy(serve_tab_id))
        );

        let mut expected = vec![
            (build_id, ScriptTerminalState::Idle(build_tab_id)),
            (serve_id, ScriptTerminalState::Busy(serve_tab_id)),
        ];
        expected.sort_by_key(|(id, _)| *id);
        assert_eq!(group.script_state_snapshot(), expected);
    }

    #[test]
    fn terminal_scroll_accumulator_handles_touchpad_and_wheel_deltas() {
        let mut rem = 0.;
        // Touchpad micro-deltas accumulate instead of rounding to 0 and getting dropped.
        assert_eq!(
            super::accumulate_terminal_scroll_lines(&mut rem, 6., 20.),
            0
        );
        assert_eq!(
            super::accumulate_terminal_scroll_lines(&mut rem, 6., 20.),
            0
        );
        assert_eq!(
            super::accumulate_terminal_scroll_lines(&mut rem, 6., 20.),
            0
        );
        assert_eq!(
            super::accumulate_terminal_scroll_lines(&mut rem, 6., 20.),
            -1
        );

        // Direction reversal clears stale remainder immediately.
        assert_eq!(
            super::accumulate_terminal_scroll_lines(&mut rem, -20., 20.),
            1
        );
        assert_eq!(rem, 0.);

        // Standard 3-line mouse wheel notch translates 1:1.
        assert_eq!(
            super::accumulate_terminal_scroll_lines(&mut rem, 60., 20.),
            -3
        );
        assert_eq!(
            super::accumulate_terminal_scroll_lines(&mut rem, -60., 20.),
            3
        );
    }

    #[gpui::test]
    fn terminal_scrollbar_supports_dragging_thumb_and_clicking_track(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{TerminalScrollbarHandle, TerminalScrollbarOverlay};
        use crate::{
            stream::{Channel, Input as TerminalInput},
            terminal::ScrollState,
        };
        use gpui::{
            Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton, MouseDownEvent,
            MouseMoveEvent, MouseUpEvent, ParentElement as _, Render,
            StatefulInteractiveElement as _, Styled as _, Window, canvas,
            component::scroll::{ScrollbarHandle as _, ScrollbarMode},
            div, point, px,
        };
        use std::{cell::Cell, rc::Rc};

        struct ScrollbarHarness {
            handle: TerminalScrollbarHandle,
            scroll: ScrollState,
            channel: Channel,
            parent_clicks: Rc<Cell<usize>>,
        }

        impl Render for ScrollbarHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.handle.sync(self.scroll, Some(self.channel.clone()));
                let parent_clicks = self.parent_clicks.clone();
                div()
                    .id("test-terminal-grid")
                    .relative()
                    .overflow_hidden()
                    .w(px(300.))
                    .h(px(200.))
                    .px(px(super::SIDE_PANEL_INSET))
                    .py_2()
                    .on_click(move |_, _, _| {
                        parent_clicks.set(parent_clicks.get() + 1);
                    })
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .overflow_hidden()
                            .child(canvas(|_, _, _| (), |_, _, _, _| ()).absolute().inset_0()),
                    )
                    .child(TerminalScrollbarOverlay::new(
                        "test-terminal-scrollbar",
                        self.handle.clone(),
                    ))
            }
        }

        cx.update(|cx| {
            gpui::component::init(cx);
            gpui::component::Theme::set_scrollbar_mode(ScrollbarMode::Hover, cx);
        });

        let (channel, mut rx) = Channel::test_channel();
        let handle = TerminalScrollbarHandle::new();
        let parent_clicks = Rc::new(Cell::new(0));
        let initial_scroll = ScrollState {
            total: 100,
            offset: 80,
            len: 20,
        };

        let (view, cx) = cx.add_window_view({
            let handle = handle.clone();
            let parent_clicks = parent_clicks.clone();
            move |_, _| ScrollbarHarness {
                handle,
                scroll: initial_scroll,
                channel,
                parent_clicks,
            }
        });

        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
        };

        draw(cx);

        // At bottom: content_size = 200 * (100 / 20) = 1000, offset.y = -800.
        assert!((f32::from(handle.content_size().height) - 1000.0).abs() < 0.5);
        assert!((f32::from(handle.offset().y) - (-800.0)).abs() < 0.5);

        // Hover over the right-edge track first (verifies Windows Hover auto-hide mode too).
        let thumb_pos = point(px(294.), px(180.));
        cx.simulate_event(MouseMoveEvent {
            position: thumb_pos,
            pressed_button: None,
            modifiers: Modifiers::default(),
        });
        draw(cx);

        // Press on the thumb near the bottom right and drag upward toward the top.
        cx.simulate_event(MouseDownEvent {
            position: thumb_pos,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        draw(cx);

        let mid_pos = point(px(294.), px(100.));
        cx.simulate_event(MouseMoveEvent {
            position: mid_pos,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
        draw(cx);

        let dragged_mid_y = f32::from(handle.offset().y);
        assert!(
            dragged_mid_y > -600.0 && dragged_mid_y < -200.0,
            "dragging thumb upward should update offset immediately, got {dragged_mid_y}"
        );

        let top_pos = point(px(294.), px(10.));
        cx.simulate_event(MouseMoveEvent {
            position: top_pos,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
        cx.simulate_event(MouseUpEvent {
            position: top_pos,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        draw(cx);

        assert_eq!(
            parent_clicks.get(),
            0,
            "scrollbar drag should stop propagation and not trigger grid on_click"
        );

        let mut received = Vec::new();
        while let Ok(input) = rx.try_recv() {
            received.push(input);
        }
        assert!(
            received
                .iter()
                .any(|i| matches!(i, TerminalInput::ScrollTo(r) if *r < 80)),
            "dragging thumb upward should send ScrollTo commands"
        );
        assert!(
            matches!(received.last(), Some(TerminalInput::ScrollTo(0))),
            "dragging to top should settle at row 0"
        );

        // Backend catches up to row 0.
        view.update(cx, |this, cx| {
            this.scroll.offset = 0;
            cx.notify();
        });
        draw(cx);
        assert!(f32::from(handle.offset().y).abs() < 0.5);

        // Clicking near the bottom of the track jumps straight back to the bottom.
        cx.simulate_event(MouseDownEvent {
            position: point(px(294.), px(190.)),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        draw(cx);

        let mut after_click = Vec::new();
        while let Ok(input) = rx.try_recv() {
            after_click.push(input);
        }
        assert!(
            matches!(after_click.last(), Some(TerminalInput::ScrollToBottom)),
            "clicking bottom of track should send ScrollToBottom"
        );
    }

    #[gpui::test]
    fn terminal_mouse_drag_and_ctrl_c_copy_selection_without_sigint(cx: &mut gpui::TestAppContext) {
        use super::{TerminalKeyAction, TerminalPointerState, classify_terminal_key};
        use crate::stream::{Channel, Input as TerminalInput};
        use gpui::{
            ClipboardItem, Context, DispatchPhase, FocusHandle, InteractiveElement as _,
            IntoElement, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
            MouseMoveEvent, MouseUpEvent, ParentElement as _, Render, Styled as _, Window, canvas,
            div, point, px,
        };

        struct SelectionHarness {
            focus: FocusHandle,
            pointer: TerminalPointerState,
            channel: Channel,
            selected: Option<String>,
        }

        impl Render for SelectionHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let pointer = self.pointer.clone();
                let prepaint_pointer = pointer.clone();
                let channel = self.channel.clone();
                div()
                    .id("test-selectable-terminal")
                    .track_focus(&self.focus)
                    .w(px(300.))
                    .h(px(200.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, w, cx| {
                            this.focus.focus(w, cx);
                            if let Some((x, y)) = this.pointer.cell_coords(event.position) {
                                this.pointer.set_selecting(true);
                                let _ = this.channel.send(TerminalInput::SelectPress {
                                    x,
                                    y,
                                    click_count: event.click_count,
                                    shift: event.modifiers.shift,
                                    alt: event.modifiers.alt,
                                });
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        let has_sel = this.selected.is_some();
                        match classify_terminal_key(&event.keystroke, has_sel, cx) {
                            TerminalKeyAction::Copy { clear_selection } => {
                                if let Some(text) = this.selected.clone() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                }
                                if clear_selection {
                                    this.selected = None;
                                    let _ = this.channel.send(TerminalInput::ClearSelection);
                                }
                            }
                            TerminalKeyAction::SelectAll => {
                                let _ = this.channel.send(TerminalInput::SelectAll);
                            }
                            _ => {
                                let _ = this.channel.send(TerminalInput::Key {
                                    keystroke: event.keystroke.clone(),
                                    repeat: false,
                                });
                            }
                        }
                    }))
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(b) = bounds.first() {
                                    prepaint_pointer.set_metrics(*b, 10., 20.);
                                }
                            })
                            .child(div().size_full())
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    move |_, _, w, _| {
                                        let drag_ptr = pointer.clone();
                                        let drag_ch = channel.clone();
                                        w.on_mouse_event(move |e: &MouseMoveEvent, phase, _, _| {
                                            if phase != DispatchPhase::Bubble
                                                || !drag_ptr.is_selecting()
                                            {
                                                return;
                                            }
                                            if let Some((x, y)) = drag_ptr.cell_coords(e.position) {
                                                let _ = drag_ch.send(TerminalInput::SelectDrag {
                                                    x,
                                                    y,
                                                    alt: e.modifiers.alt,
                                                });
                                            }
                                        });
                                        let up_ptr = pointer.clone();
                                        let up_ch = channel.clone();
                                        w.on_mouse_event(move |e: &MouseUpEvent, phase, _, _| {
                                            if phase != DispatchPhase::Bubble
                                                || e.button != MouseButton::Left
                                                || !up_ptr.is_selecting()
                                            {
                                                return;
                                            }
                                            up_ptr.set_selecting(false);
                                            let coords = up_ptr.cell_coords(e.position);
                                            let _ =
                                                up_ch.send(TerminalInput::SelectRelease { coords });
                                        });
                                    },
                                )
                                .absolute()
                                .inset_0(),
                            ),
                    )
            }
        }

        let (channel, mut rx) = Channel::test_channel();
        let pointer = TerminalPointerState::new();
        let (view, cx) = cx.add_window_view({
            let pointer = pointer.clone();
            move |_, cx| SelectionHarness {
                focus: cx.focus_handle(),
                pointer,
                channel,
                selected: None,
            }
        });

        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
        };
        draw(cx);

        // Press inside grid, drag OUTSIDE the bottom-right bounds, and release outside.
        cx.simulate_event(MouseDownEvent {
            position: point(px(25.), px(10.)),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(MouseMoveEvent {
            position: point(px(340.), px(240.)),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
        cx.simulate_event(MouseUpEvent {
            position: point(px(340.), px(240.)),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        draw(cx);

        assert!(!pointer.is_selecting());
        let mut events = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            events.push(msg);
        }
        assert!(matches!(
            events.first(),
            Some(TerminalInput::SelectPress { .. })
        ));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, TerminalInput::SelectDrag { .. }))
        );
        assert!(matches!(
            events.last(),
            Some(TerminalInput::SelectRelease { .. })
        ));

        // Simulate active selection: first Ctrl+C copies to clipboard & clears selection (NO SIGINT);
        // second Ctrl+C (with no active selection) forwards key to PTY.
        view.update(cx, |this, cx| {
            this.selected = Some("copied from terminal".into());
            cx.notify();
        });
        draw(cx);

        let ctrl_c = Keystroke {
            modifiers: Modifiers {
                control: true,
                ..Default::default()
            },
            key: "c".into(),
            key_char: None,
        };
        cx.simulate_event(KeyDownEvent {
            keystroke: ctrl_c.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        draw(cx);

        let clip = cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(clip.as_deref(), Some("copied from terminal"));
        assert!(matches!(rx.try_recv(), Ok(TerminalInput::ClearSelection)));

        // Second Ctrl+C without selection forwards to PTY instead of being swallowed.
        cx.simulate_event(KeyDownEvent {
            keystroke: ctrl_c,
            is_held: false,
            prefer_character_input: false,
        });
        draw(cx);
        assert!(matches!(rx.try_recv(), Ok(TerminalInput::Key { .. })));

        // Plain Ctrl+A still forwards to shell, whereas Ctrl+Shift+A triggers SelectAll.
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers {
                    control: true,
                    ..Default::default()
                },
                key: "a".into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers {
                    control: true,
                    shift: true,
                    ..Default::default()
                },
                key: "a".into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        });
        draw(cx);
        assert!(matches!(rx.try_recv(), Ok(TerminalInput::Key { .. })));
        assert!(matches!(rx.try_recv(), Ok(TerminalInput::SelectAll)));
    }
}
