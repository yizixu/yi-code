use super::*;
use crate::{
    shells::{DetectedShell, TerminalShell},
    terminal::TerminalTheme,
};
use gpui::{assets::IconName as Asset, component::scroll::ScrollableMask};
use state_store::{SavedTerminalGroup, SavedTerminalTab};
use std::{cell::RefCell, collections::BTreeMap, ops::Range, rc::Rc, time::Instant};

pub(super) struct TerminalTab {
    pub(super) id: Uuid,
    pub(super) title: String,
    pub(super) session: Session,
}

#[derive(Default)]
pub(super) struct TerminalGroup {
    pub(super) tabs: Vec<TerminalTab>,
    pub(super) active: usize,
    next_index: usize,
}

impl TerminalGroup {
    pub(super) fn spawn_tab_with_title(
        &mut self,
        dir: PathBuf,
        title: String,
        theme: TerminalTheme,
        shell: Option<DetectedShell>,
        preferred: TerminalShell,
        state_path: PathBuf,
    ) -> &TerminalTab {
        self.next_index += 1;
        let tab = TerminalTab {
            id: Uuid::new_v4(),
            title,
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

    pub(super) fn active_tab(&self) -> Option<&TerminalTab> {
        self.tabs.get(self.active).or_else(|| self.tabs.first())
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
            let base_title = shell
                .as_ref()
                .map_or_else(|| preferred.tab_title(), |detected| detected.tab_title);
            tab.title = base_title.to_owned();
            tab.session = Session::start(dir, theme, shell, preferred, state_path);
        } else {
            self.spawn_tab(dir, theme, shell, preferred, state_path);
        }
    }

    pub(super) fn close_tab(&mut self, id: Uuid) -> bool {
        if let Some(idx) = self.tabs.iter().position(|tab| tab.id == id) {
            self.tabs.remove(idx);
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len().saturating_sub(1);
            }
            true
        } else {
            false
        }
    }

    pub(super) fn reorder_slot(&mut self, from: usize, to: usize) -> bool {
        if !crate::store::move_vec_item(&mut self.tabs, from, to) {
            return false;
        }
        self.active =
            crate::store::remap_reordered_index(Some(self.active), from, to).unwrap_or(0);
        true
    }
}

fn terminal_theme(cx: &App) -> TerminalTheme {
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

pub(super) struct Pane {
    pub focus: FocusHandle,
    marked: Rc<RefCell<String>>,
    channel: Option<Channel>,
    updates: TerminalUpdate,
    watcher: Option<Task<()>>,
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
            channel: None,
            updates: TerminalUpdate::default(),
            watcher: None,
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
                if s.terminal.is_session(&self.channel) {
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
        action: yi_code::cli::Terminal,
        sender: Option<&str>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<serde_json::Value> {
        use anyhow::{Context as _, ensure};
        use serde_json::json;
        use yi_code::cli::Terminal as T;
        let id = match &action {
            T::Open { workspace }
            | T::Read { workspace }
            | T::Send { workspace, .. }
            | T::Close { workspace } => workspace,
        };
        let (project, workspace) = self
            .view
            .library
            .workspaces()
            .find(|(_, w)| &w.id == id)
            .context("找不到指定工作区")?;
        let dir = workspace.directory(project).canonicalize()?;
        match action {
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
                Ok(json!({"workspace_id": id, "accepted": true}))
            }
            T::Read { .. } => {
                let state = self
                    .terminals
                    .get(&dir)
                    .and_then(TerminalGroup::active_tab)
                    .context("请先打开工作区终端")?
                    .session
                    .updates
                    .borrow();
                let (status, detail) = match &state.status {
                    TerminalStatus::Starting => ("starting", None),
                    TerminalStatus::Running => ("running", None),
                    TerminalStatus::Exited(detail) => ("exited", Some(detail)),
                };
                Ok(
                    json!({"status": status, "detail": detail, "screen": state.screen.as_ref().map(|screen| &screen.text)}),
                )
            }
            T::Send {
                mut text, enter, ..
            } => {
                super::cli_commands::require_terminal_user(sender, "终端输入")?;
                ensure!(
                    !text.chars().any(char::is_control),
                    "终端输入含控制字符，请使用单行文本和 --enter"
                );
                let terminal = &self
                    .terminals
                    .get(&dir)
                    .and_then(TerminalGroup::active_tab)
                    .context("请先打开工作区终端")?
                    .session;
                ensure!(
                    matches!(terminal.updates.borrow().status, TerminalStatus::Running),
                    "工作区终端还未就绪"
                );
                if enter {
                    text.push('\r');
                }
                terminal.channel.send(TerminalInput::Text(text))?;
                Ok(json!({"accepted": true}))
            }
            T::Close { .. } => {
                super::cli_commands::require_terminal_user(sender, "关闭终端")?;
                self.terminals.remove(&dir).context("工作区终端尚未打开")?;
                if self.view.work_dir.as_ref() == Some(&dir) {
                    self.terminal.clear();
                    self.panels.close(SideTab::Terminal);
                } else if let Some(panels) = self.inactive_panels.get_mut(&dir) {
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
                    s.terminals
                        .entry(dir.clone())
                        .or_default()
                        .attach_saved_tabs(group, theme);
                    if s.view.work_dir.as_ref() == Some(&dir) {
                        s.attach_active_terminal(&dir, cx);
                        s.terminal.bump_tab_reveal();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn prepare_terminal_shutdown(
        &mut self,
    ) -> (bool, BTreeMap<PathBuf, SavedTerminalGroup>) {
        let keep = self.cli_host || self.settings.general.keep_terminals_in_background;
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

    pub(super) fn run_script_in_terminal(
        &mut self,
        dir: PathBuf,
        name: String,
        command: String,
        activate_panel: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Uuid {
        let theme = terminal_theme(cx);
        let preferred = self.settings.general.terminal_shell;
        let shell = self.settings.resolve_terminal_shell();
        let state_path = UiState::path(&self.ui_state_dir);
        let group = self.terminals.entry(dir.clone()).or_default();
        let tab = group.spawn_tab_with_title(dir.clone(), name, theme, shell, preferred, state_path);
        let tab_id = tab.id;
        let channel = tab.session.channel.clone();
        let mut updates = tab.session.updates.clone();

        if activate_panel && self.view.work_dir.as_ref() == Some(&dir) {
            self.panels.select(SideTab::Terminal);
            self.set_right_open(true, w, cx);
            self.attach_active_terminal(&dir, cx);
            self.terminal.focus.focus(w, cx);
            cx.notify();
        } else if self.view.work_dir.as_ref() == Some(&dir) {
            self.attach_active_terminal(&dir, cx);
            cx.notify();
        }

        let mut normalized = command.replace("\r\n", "\r").replace('\n', "\r");
        if !normalized.ends_with('\r') {
            normalized.push('\r');
        }
        cx.spawn(async move |_, cx| {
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
        tab_id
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
        self.terminals
            .entry(dir.clone())
            .or_default()
            .spawn_tab(dir.clone(), theme, shell, preferred, state_path);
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
        let Some(dir) = self.view.work_dir.clone() else {
            return;
        };
        let empty = if let Some(group) = self.terminals.get_mut(&dir) {
            group.close_tab(id);
            group.tabs.is_empty()
        } else {
            return;
        };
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
        cx.notify();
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
                .justify_center()
                .items_center()
                .gap_2()
                .child(hint(
                    if self.view.work_dir.is_some() {
                        "当前没有打开的终端"
                    } else {
                        "选择可用的项目目录后打开终端"
                    },
                    cx,
                ))
                .when(self.view.work_dir.is_some(), |d| {
                    d.child(
                        Button::new("start-side-terminal")
                            .small()
                            .primary()
                            .icon(Asset::Plus)
                            .label("新建终端")
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.spawn_side_terminal_tab(w, cx);
                            })),
                    )
                });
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
            let running = matches!(
                tab.session.updates.borrow().status,
                TerminalStatus::Running
            );
            let title = if selected && exited {
                format!("{} (已退出)", tab.title)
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
                max_height: Some(px(26.)),
                radius: px(7.),
                compact: true,
                frosted,
            };
            let tab_el = row()
                .id(SharedString::from(format!("terminal-tab-{id}")))
                .h(px(26.))
                .px_2()
                .gap_1p5()
                .flex_shrink_0()
                .rounded(px(7.))
                .border_1()
                .text_xs()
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
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.select_side_terminal_tab(id, w, cx);
                }))
                .child(dot(running, cx))
                .child(div().whitespace_nowrap().child(title))
                .child(
                    Button::new(SharedString::from(format!(
                        "close-terminal-tab-{id}"
                    )))
                    .ghost()
                    .xsmall()
                    .size(px(16.))
                    .rounded(px(4.))
                    .icon(
                        Icon::new(IconName::Close)
                            .with_size(px(10.))
                            .text_color(surfaces.mut_fg),
                    )
                    .tooltip("关闭此终端")
                    .accessibility_label("关闭此终端")
                    .on_click(cx.listener(move |s, _, w, cx| {
                        cx.stop_propagation();
                        s.close_side_terminal_tab(id, w, cx);
                    })),
                );
            term_tab_els.push(drag_sort::wrap_animated_tab(tab_el, motion, px(7.), false, cx));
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
            .px(px(SIDE_PANEL_INSET))
            .pt(px(10.))
            .pb_3()
            .child(
                col()
                    .flex_1()
                    .min_h_0()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(surfaces.line)
                    .overflow_hidden()
                    .bg(background.opacity(opacity))
                    .child(
                        row()
                            .h(px(36.))
                            .flex_shrink_0()
                            .gap_1()
                            .px_2()
                            .rounded_t(px(11.))
                            .bg(cx.theme().secondary)
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .on_children_prepainted(cx.processor(move |s, _, window, cx| {
                                let viewport_px = f32::from(
                                    s.terminal.tab_scroll.bounds().size.width,
                                )
                                .round() as i32;
                                let current = TerminalTabReveal {
                                    work_dir: reveal_dir.clone(),
                                    active_id: Some(active_id),
                                    active_index,
                                    tab_count,
                                    viewport_px,
                                    epoch: reveal_epoch,
                                };
                                if s.terminal.tab_reveal != current {
                                    let dir_changed =
                                        s.terminal.tab_reveal.work_dir != current.work_dir;
                                    if dir_changed {
                                        s.terminal
                                            .tab_scroll
                                            .set_offset(point(px(0.), px(0.)));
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
                                    .child(
                                        {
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
                                                        move |s,
                                                              drag: &drag_sort::DragTerminalTab,
                                                              _,
                                                              cx| {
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
                                        },
                                    )
                                    .child(ScrollableMask::vertical_wheel(&self.terminal.tab_scroll)),
                            )
                            .when(exited, |d| {
                                d.child(
                                    Button::new("reopen-side-terminal")
                                        .xsmall()
                                        .ghost()
                                        .h(px(24.))
                                        .px_2()
                                        .rounded(px(6.))
                                        .label("重新打开")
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
                                    .xsmall()
                                    .size(px(24.))
                                    .flex_shrink_0()
                                    .rounded(px(6.))
                                    .icon(Asset::Plus)
                                    .tooltip("新建终端标签")
                                    .accessibility_label("新建终端标签")
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.spawn_side_terminal_tab(w, cx);
                                    })),
                            ),
                    )
                    .child(self.terminal_grid(session, cx)),
            )
    }

    fn terminal_grid(&self, session: &Session, cx: &Context<Self>) -> Stateful<Div> {
        let pane = &self.terminal;
        let size_tx = session.size.clone();
        let grid = pane.updates.screen.as_deref();
        let (col_idx, row_idx) = grid.and_then(|g| g.cursor).unwrap_or_default();
        let caret = point(
            px(f32::from(col_idx) * CELL_W),
            px(f32::from(row_idx) * CELL_H),
        );
        let message = match &pane.updates.status {
            TerminalStatus::Starting => format!("正在启动 {}…", session.shell_name),
            TerminalStatus::Running => session.shell_name.to_owned(),
            TerminalStatus::Exited(message) => message.clone(),
        };
        div()
            .id("side-output")
            .accessibility_id("side-output")
            .role(Role::Log)
            .aria_label(grid.map_or_else(|| message.clone(), |g| g.text.clone()))
            .track_focus(&pane.focus)
            .key_context("YiTerminal")
            .on_click(cx.listener(|s, _, w, cx| {
                s.terminal.focus.focus(w, cx);
                cx.notify();
            }))
            .on_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                if !s.terminal.focus.is_focused(w) {
                    return;
                }
                let Some(channel) = s.terminal.input() else {
                    return;
                };
                let k = &event.keystroke;
                let result = if (k.modifiers.control && k.key == "v")
                    || (k.modifiers.shift && k.key == "insert")
                {
                    cx.read_from_clipboard()
                        .and_then(|c| c.text())
                        .map_or(Ok(()), |text| {
                            TerminalInput::clipboard(&text).and_then(|input| channel.send(input))
                        })
                } else {
                    channel.send(TerminalInput::Key {
                        keystroke: k.clone(),
                        repeat: event.is_held,
                    })
                };
                if let Err(error) = result {
                    s.error = Some(error.to_string());
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_scroll(cx.listener(|s, e: &ScrollEvent, _, cx| {
                let dy: f32 = e.delta.pixel_delta(px(CELL_H)).y.into();
                if dy != 0.
                    && let Some(channel) = s.terminal.input()
                {
                    let _ = channel.send(TerminalInput::Scroll((-dy / CELL_H).round() as i32));
                    cx.stop_propagation();
                }
            }))
            .flex_1()
            .min_h_0()
            .min_w_0()
            .relative()
            .overflow_hidden()
            .rounded_b(px(11.))
            .border_1()
            .border_color(transparent_black())
            .focus(|d| d.border_color(cx.theme().ring))
            .px(px(SIDE_PANEL_INSET))
            .py_2()
            .child(self.terminal_cells(size_tx, caret, grid, &message, cx))
    }

    fn terminal_cells(
        &self,
        size_tx: tokio::sync::watch::Sender<(u16, u16)>,
        caret: Point<Pixels>,
        grid: Option<&crate::terminal::Screen>,
        message: &str,
        cx: &Context<Self>,
    ) -> Div {
        let pane = &self.terminal;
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
                            let w: f32 = b.size.width.into();
                            let h: f32 = b.size.height.into();
                            let next = (
                                (w / CELL_W).floor().clamp(2., 500.) as u16,
                                (h / CELL_H).floor().clamp(2., 250.) as u16,
                            );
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
                col()
                    .font_family(MONO)
                    .text_size(px(14.))
                    .line_height(px(CELL_H))
                    .children(g.lines.iter().map(|line| {
                        row()
                            .h(px(CELL_H))
                            .flex_shrink_0()
                            .children(line.iter().map(|span| {
                                div()
                                    .w(px(f32::from(span.width) * CELL_W))
                                    .flex_shrink_0()
                                    .h(px(CELL_H))
                                    .whitespace_nowrap()
                                    .text_color(rgb(span.fg))
                                    .when_some(span.bg, |d, bg| d.bg(rgb(bg)))
                                    .when(span.bold, |d| d.font_weight(FontWeight::BOLD))
                                    .child(span.text.clone())
                            }))
                    }))
            } else {
                col()
                    .size_full()
                    .justify_center()
                    .items_center()
                    .px_3()
                    .child(if matches!(pane.updates.status, TerminalStatus::Starting) {
                        connection_indicator(message, true, cx).into_any_element()
                    } else {
                        hint(message.to_owned(), cx).into_any_element()
                    })
            })
            .when_some(pane.input().cloned(), |d, channel| {
                let focus = pane.focus.clone();
                let marked = pane.marked.clone();
                let workspace = cx.weak_entity();
                let composition = marked.borrow().clone();
                d.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, w, cx| {
                            w.handle_input(
                                &focus,
                                GridIme {
                                    marked,
                                    caret: Bounds::new(
                                        bounds.origin + caret,
                                        size(px(CELL_W), px(CELL_H)),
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
                            .font_family(MONO)
                            .text_size(px(14.))
                            .line_height(px(CELL_H))
                            .child(composition),
                    )
                })
            })
    }
}
