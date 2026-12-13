use crate::{
    agent::Agent,
    git::Area,
    store::{Checkout, Store},
    workspace::{Backend, Command, View},
};
use crate::{
    stream::{
        Channel, Input as TerminalInput, Session, Status as TerminalStatus,
        Update as TerminalUpdate,
    },
    terminal::{CELL_H, CELL_W},
};
use gpui::{
    base::motion::{Spring, spring},
    component::{
        button::*,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
        tooltip::Tooltip,
        *,
    },
    prelude::*,
    *,
};
use std::{collections::HashSet, path::PathBuf, sync::Arc, time::Duration};
use uuid::Uuid;

mod acp_chat;
mod appearance;
mod bots;
mod cli_commands;
mod file_preview;
mod file_tree;
mod math;
mod navigation;
mod review;
mod scroll_edges;
mod settings;
mod side_panels;
mod terminal_pane;
use acp_chat::{ChatAction, Chats};
use appearance::{Accent, Appearance, DEFAULT_FONT, Surfaces, ThemeChoice};
use bots::BotEditor;
use settings::{SendKey, Settings};
use side_panels::{SIDE_PANEL_INSET, SidePanels, SideTab};
use terminal_pane::Pane;

const PANEL_GAP: f32 = 6.;
const NAV_ROW_INSET: Pixels = px(8.);
const LEFT_SIDEBAR_WIDTH: f32 = 216.;
const LEFT_SIDEBAR_MIN: f32 = 204.;
const LEFT_SIDEBAR_MAX: f32 = 360.;
const RIGHT_SIDEBAR_MIN: f32 = 260.;
const SIDEBAR_HANDLE: f32 = 8.;
const CENTER_MIN: f32 = 320.;
const SIDEBAR_SPRING: Spring = Spring::new(Duration::from_millis(331)).with_epsilon(0.001);
const ACTION_HEIGHT: f32 = 36.;
const MONO: &str = "Consolas";

gpui::actions!(
    yi_code,
    [
        AddProject,
        NewSession,
        Refresh,
        Terminal,
        Changes,
        FocusInput,
        SendChat,
        FocusTerminal,
        OpenTerminalPanel,
        OpenFilesPanel,
        ToggleLeftSidebar,
        CancelForm,
        CloseSettings
    ]
);
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-o", AddProject, Some("YiWorkspace")),
        KeyBinding::new("ctrl-n", NewSession, Some("YiWorkspace")),
        KeyBinding::new("f6", FocusTerminal, Some("YiWorkspace")),
        KeyBinding::new("f5", Refresh, Some("YiWorkspace")),
        KeyBinding::new("ctrl-1", Terminal, Some("YiWorkspace")),
        KeyBinding::new("ctrl-2", Changes, Some("YiWorkspace")),
        KeyBinding::new("ctrl-b", ToggleLeftSidebar, Some("YiWorkspace")),
        KeyBinding::new("ctrl-l", FocusInput, Some("YiChat")),
        KeyBinding::new("ctrl-enter", SendChat, Some("YiChatInput > Input")),
        KeyBinding::new("escape", CancelForm, Some("YiWorkspace")),
        KeyBinding::new("escape", CloseSettings, Some("YiSettings")),
        KeyBinding::new("t", OpenTerminalPanel, Some("YiPanelPicker")),
        KeyBinding::new("f", OpenFilesPanel, Some("YiPanelPicker")),
        KeyBinding::new("d", Changes, Some("YiPanelPicker")),
    ]);
}
#[derive(Clone, PartialEq, Eq)]
enum Form {
    Project,
    WorkArea(usize),
    EditWorkspace(String),
    DeleteWorkspace(String),
    Archives(String),
    Delete(String, String),
    Bots(String),
    BotEditor(String, Option<Uuid>),
    DeleteBot(String, Uuid),
    Commit,
}
#[derive(Clone)]
enum Click {
    Run(Command),
    Form(Form),
    Browse,
    Save,
    Cancel,
    NewSession(usize, usize),
    CloseSession(String),
    ConfigureSession(String, Agent),
    RunBot(String, Uuid),
    SelectFile(crate::git::Change),
    ToggleLeftSidebar,
    ToggleSidebar,
    SideTab(SideTab),
    ChoosePanel,
    ClosePanel(SideTab),
    ToggleProject(usize),
    Chat(ChatAction),
}

enum PendingCommand {
    Selection,
    Operation,
}

struct WorkspaceMenu {
    position: Point<Pixels>,
    menu: Entity<PopupMenu>,
    _dismiss: Subscription,
}

impl WorkspaceMenu {
    fn element(&self) -> impl IntoElement + use<> {
        deferred(
            anchored()
                .position(self.position + point(px(0.), px(4.)))
                .snap_to_window_with_margin(px(8.))
                .child(self.menu.clone()),
        )
        .with_priority(gpui::base::POPUP_PRIORITY)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarSide {
    Left,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarRow {
    Project(usize),
    Workspace(usize, usize),
}

#[derive(Clone, Copy)]
struct SidebarResize {
    side: SidebarSide,
    start_x: Pixels,
    start_width: f32,
    preview_width: Option<f32>,
}

pub struct Workspace {
    view: View,
    tx: Option<std::sync::mpsc::Sender<Command>>,
    pending_command: Option<PendingCommand>,
    pending_cli: Option<cli_commands::Pending>,
    cli_dir: Option<PathBuf>,
    terminal: Pane,
    terminals: std::collections::HashMap<PathBuf, Session>,
    error: Option<String>,
    focus: FocusHandle,
    chats: Chats,
    bot_editor: BotEditor,
    context_menu: Option<WorkspaceMenu>,
    settings: Settings,
    path: Entity<InputState>,
    workspace_name: Entity<InputState>,
    checkout: Checkout,
    worktree_choices: Option<Result<Vec<crate::git::Worktree>, String>>,
    worktree_lookup: Option<Task<()>>,
    message: Entity<InputState>,
    draft_slug: Option<String>,
    right_anim_seq: u64,
    panels: SidePanels,
    inactive_panels: std::collections::HashMap<PathBuf, SidePanels>,
    picker_focus: FocusHandle,
    session_tab_scroll: ScrollHandle,
    left_sidebar_open: bool,
    left_sidebar_scroll: ScrollHandle,
    conversation_scroll: ScrollHandle,
    reveal_conversation: Option<usize>,
    left_resize_focus: FocusHandle,
    sidebar_resize: Option<SidebarResize>,
    form: Option<Form>,
    agent: Agent,
    expanded_projects: HashSet<usize>,
    pressed_sidebar_row: Option<SidebarRow>,
    diff_preview: Option<Entity<gpui::component::diff::DiffState>>,
    diff_cache: std::collections::HashMap<crate::git::Change, Arc<str>>,
    diff_loading: bool,
}
impl Workspace {
    pub fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = cx.new(|cx| InputState::new(window, cx).placeholder(r"D:\code\project"));
        let workspace_name = cx.new(|cx| InputState::new(window, cx).placeholder("输入工作区名称"));
        let message = cx
            .new(|cx| InputState::new(window, cx).placeholder("例如：fix: 修复任务名称为空的问题"));
        for field in [&path, &workspace_name, &message] {
            cx.subscribe_in(field, window, |s, _, e, w, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    s.click(Click::Save, w, cx);
                }
            })
            .detach();
        }
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let terminal = Pane::new(window, cx);
        let settings = Settings::new(&dir, window, cx);
        let store = Store::open(dir.clone());
        let queues = store
            .as_ref()
            .map_err(|e| format!("{e:#}"))
            .and_then(|store| store.open_message_queues().map_err(|e| format!("{e:#}")));
        let reply_timing_dir = store.as_ref().ok().map(Store::reply_timing_dir);
        let chats = Chats::new(
            settings.general.send_key,
            queues,
            reply_timing_dir,
            dir.join("attachments"),
            window,
            cx,
        );
        cx.observe_window_appearance(window, |s, w, cx| {
            if s.settings.appearance.theme == ThemeChoice::System {
                s.settings.appearance.apply(w, cx);
            }
        })
        .detach();
        cx.observe_global::<Theme>(|s, cx| s.sync_terminal_theme(cx))
            .detach();
        let mut this = Self {
            view: View::default(),
            tx: None,
            pending_command: None,
            pending_cli: None,
            cli_dir: None,
            terminal,
            terminals: Default::default(),
            error: None,
            focus,
            chats,
            bot_editor: BotEditor::new(window, cx),
            context_menu: None,
            settings,
            path,
            workspace_name,
            checkout: Checkout::Project,
            worktree_choices: None,
            worktree_lookup: None,
            message,
            draft_slug: None,
            right_anim_seq: 0,
            panels: SidePanels::default(),
            inactive_panels: Default::default(),
            picker_focus: cx.focus_handle(),
            session_tab_scroll: ScrollHandle::new(),
            left_sidebar_open: true,
            left_sidebar_scroll: ScrollHandle::new(),
            conversation_scroll: ScrollHandle::new(),
            reveal_conversation: None,
            left_resize_focus: cx.focus_handle().tab_stop(true),
            sidebar_resize: None,
            form: None,
            agent: Agent::AntigravityChat,
            expanded_projects: HashSet::new(),
            pressed_sidebar_row: None,
            diff_preview: None,
            diff_cache: std::collections::HashMap::new(),
            diff_loading: false,
        };
        let store = match store {
            Ok(s) => s,
            Err(e) => {
                this.error = Some(format!("{e:#}"));
                return this;
            }
        };
        let (tx, rx) = std::sync::mpsc::channel::<Command>();
        let (updates, events) = async_channel::unbounded();
        std::thread::spawn(move || {
            let mut backend = Backend::new(store);
            while let Ok(cmd) = rx.recv() {
                let (view, error) = backend.execute(cmd.clone());
                if updates.send_blocking((cmd, view, error)).is_err() {
                    break;
                }
            }
        });
        this.tx = Some(tx);
        cx.spawn_in(window, async move |this, cx| {
            while let Ok((cmd, view, error)) = events.recv().await {
                if this
                    .update_in(cx, |s, w, cx| {
                        if let Command::SaveAcp(slug, _, generation) = &cmd {
                            let mode = view
                                .library
                                .sessions()
                                .find(|task| task.slug == *slug)
                                .and_then(|task| task.permission_mode.as_ref());
                            let focus_input = s.chats.saved(slug, *generation, error, mode);
                            s.view.library = view.library;
                            if focus_input
                                && !s.settings.open
                                && s.form.is_none()
                                && !s.terminal.focus.is_focused(w)
                                && acp_chat::task(&s.view).is_some_and(|t| t.slug == *slug)
                            {
                                s.chats.input.focus_handle(cx).focus(w, cx);
                            }
                            cx.notify();
                            return;
                        }
                        if let Command::SavePermissionMode(slug, _, _, _, generation) = &cmd {
                            if error.is_none() {
                                s.view.library = view.library;
                            }
                            s.chats.permission_mode_saved(slug, *generation, error);
                            cx.notify();
                            return;
                        }
                        if matches!(cmd, Command::CommitDraft(..)) {
                            if error.is_none() {
                                s.view.library = view.library;
                            } else {
                                s.error = error;
                            }
                            cx.notify();
                            return;
                        }
                        if let Command::File(file) = &cmd {
                            if error.is_none() {
                                s.diff_cache.insert(file.clone(), view.patch.clone());
                            }
                            if s.view.file.as_ref() == Some(file) {
                                s.diff_loading = false;
                                if let Some(err) = error {
                                    s.view.git_error = err;
                                } else {
                                    s.set_patch(view.file, view.patch, cx);
                                    s.view.git_error.clear();
                                }
                                cx.notify();
                            }
                            return;
                        }
                        if matches!(cmd, Command::RefreshGit) {
                            s.diff_cache.clear();
                            if let Some(file) = &view.file {
                                s.diff_cache.insert(file.clone(), view.patch.clone());
                            }
                            s.diff_loading = false;
                            let changed = s.view.is_git != view.is_git
                                || s.view.branch != view.branch
                                || s.view.head != view.head
                                || s.view.files != view.files
                                || s.view.file != view.file
                                || s.view.patch != view.patch
                                || s.view.git_error != view.git_error;
                            if changed {
                                s.view.is_git = view.is_git;
                                s.view.branch = view.branch;
                                s.view.head = view.head;
                                s.view.files = view.files;
                                s.set_patch(view.file, view.patch, cx);
                                s.view.git_error = view.git_error;
                                cx.notify();
                            }
                            return;
                        }
                        s.pending_command = None;
                        s.error = error.clone();
                        if let Command::RunBot(_, _, slug, _)
                        | Command::CreateSession(_, slug, ..)
                        | Command::CommitCliDraft(slug) = &cmd
                        {
                            if error.is_none() {
                                s.chats.arm_queue(slug);
                            } else {
                                s.discard_first_prompt(slug);
                            }
                        }
                        if error.is_none() {
                            match &cmd {
                                Command::Review(slug) => {
                                    s.form = Some(Form::Commit);
                                    if s.draft_slug.as_ref() != Some(slug) {
                                        s.message.update(cx, |i, cx| i.set_value("", w, cx));
                                        s.draft_slug = Some(slug.clone());
                                    }
                                    if !s.settings.open {
                                        s.message.focus_handle(cx).focus(w, cx);
                                    }
                                }
                                Command::Commit(..) | Command::Archive(..) | Command::Delete(_) => {
                                    s.form = None;
                                    s.draft_slug = None;
                                    if !s.settings.open {
                                        s.focus.focus(w, cx);
                                    }
                                }
                                Command::NewWorkspace(..)
                                | Command::EditWorkspace(..)
                                | Command::DeleteWorkspace(..)
                                | Command::NewSession(..)
                                | Command::RunBot(_, _, _, true)
                                | Command::CreateSession(_, _, _, _, true)
                                | Command::Add(..) => {
                                    s.form = None;
                                    s.worktree_lookup = None;
                                    if !s.settings.open {
                                        s.focus.focus(w, cx);
                                    }
                                }
                                Command::SelectWorkspace(..) | Command::SelectSession(..) => {
                                    s.form = None
                                }
                                Command::SaveBot(workspace, _)
                                | Command::DeleteBot(workspace, _)
                                    if s.pending_cli.is_none() =>
                                {
                                    s.form = Some(Form::Bots(workspace.clone()));
                                    s.focus.focus(w, cx);
                                }
                                _ => {}
                            }
                        } else if matches!(cmd, Command::Commit(..)) && !s.settings.open {
                            s.message.focus_handle(cx).focus(w, cx);
                        }
                        let directory_changed = s.view.work_dir != view.work_dir;
                        let refresh_git = view.is_git
                            && view.work_dir.is_some()
                            && (matches!(cmd, Command::Refresh)
                                || directory_changed
                                || s.view.library.directory() != view.library.directory()
                                || s.view.library.workspace().map(|w| &w.id)
                                    != view.library.workspace().map(|w| &w.id));
                        if directory_changed {
                            if let Some(dir) = &s.view.work_dir {
                                s.inactive_panels
                                    .insert(dir.clone(), std::mem::take(&mut s.panels));
                            }
                            s.panels = view
                                .work_dir
                                .as_ref()
                                .and_then(|dir| s.inactive_panels.remove(dir))
                                .unwrap_or_default();
                            s.right_anim_seq = s.right_anim_seq.wrapping_add(1);
                            if s.sidebar_resize
                                .is_some_and(|drag| drag.side == SidebarSide::Right)
                            {
                                s.finish_sidebar_resize();
                            }
                            s.diff_preview = None;
                            s.view.file = None;
                            s.terminal.clear();
                        }
                        let opened_chat = s.change_chat_selection(&view, w, cx);
                        if opened_chat
                            && let Some(project) = view.library.project()
                            && let Some(workspace) = project.workspace()
                            && let Some(active) = workspace.session()
                        {
                            if project.scratch {
                                s.reveal_conversation = workspace
                                    .sessions
                                    .iter()
                                    .rev()
                                    .filter(|session| !session.archived)
                                    .position(|session| session.slug == active.slug);
                            } else if let Some(index) = workspace
                                .open_sessions()
                                .position(|session| session.slug == active.slug)
                            {
                                s.session_tab_scroll.scroll_to_item(index);
                            }
                        }
                        if let Command::Archive(slug, true)
                        | Command::Delete(slug)
                        | Command::ConfigureSession(slug, ..) = &cmd
                            && error.is_none()
                        {
                            s.chats.archive(slug);
                        }
                        if error.is_none() {
                            let deleted_sessions = match &cmd {
                                Command::Delete(slug) => vec![slug.as_str()],
                                Command::DeleteWorkspace(id) => s
                                    .view
                                    .library
                                    .workspace_index(id)
                                    .map(|(p, w)| {
                                        s.view.library.projects[p].workspaces[w]
                                            .sessions
                                            .iter()
                                            .map(|session| session.slug.as_str())
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                _ => Vec::new(),
                            };
                            if !deleted_sessions.is_empty()
                                && let Err(error) = s.chats.delete_session_data(&deleted_sessions)
                            {
                                s.error = Some(format!("部分会话数据清理失败：{error:#}"));
                            }
                        }
                        if directory_changed
                            || s.view.files != view.files
                            || s.view.patch != view.patch
                        {
                            s.diff_cache.clear();
                            if let Some(file) = &view.file {
                                s.diff_cache.insert(file.clone(), view.patch.clone());
                            }
                            s.diff_loading = false;
                        }
                        s.chats.prune(&view.library);
                        s.set_patch(view.file.clone(), view.patch.clone(), cx);
                        if let Some(project) = view.library.selected
                            && view.library.project().is_some_and(|p| !p.scratch)
                            && (s.view.library.selected != Some(project)
                                || matches!(
                                    cmd,
                                    Command::Add(..)
                                        | Command::NewWorkspace(..)
                                        | Command::RunBot(_, _, _, true)
                                        | Command::CreateSession(_, _, _, _, true)
                                        | Command::SelectWorkspace(..)
                                        | Command::Archive(_, false)
                                ))
                        {
                            s.expanded_projects.insert(project);
                        }
                        s.view = view;
                        if matches!(cmd, Command::Refresh | Command::SelectWorkspace(..)) {
                            s.chats.invalidate_file_index();
                        }
                        let defer_open = error.is_none()
                            && s.pending_cli
                                .as_ref()
                                .is_some_and(cli_commands::Pending::defers_open);
                        if error.is_none()
                            && !defer_open
                            && let Command::RunBot(_, _, slug, _)
                            | Command::CreateSession(_, slug, ..) = &cmd
                        {
                            s.open_chat(slug, w, cx);
                        }
                        if error.is_none()
                            && let Command::CommitCliDraft(slug) = &cmd
                        {
                            s.resume_cli_queue(slug, w, cx);
                        }
                        if !defer_open
                            && (opened_chat
                                || matches!(
                                    cmd,
                                    Command::Refresh
                                        | Command::SelectWorkspace(..)
                                        | Command::SelectSession(..)
                                        | Command::ConfigureSession(..)
                                ))
                            && let Some(task) = acp_chat::task(&s.view)
                            && s.view.work_dir.is_some()
                        {
                            let slug = task.slug.clone();
                            s.chat_action(ChatAction::Open(slug), w, cx);
                            if matches!(
                                cmd,
                                Command::NewSession(..) | Command::ConfigureSession(..)
                            ) && !s.settings.open
                                && s.form.is_none()
                            {
                                s.chats.input.focus_handle(cx).focus(w, cx);
                            }
                        }
                        if refresh_git {
                            s.run_silent(Command::RefreshGit);
                        }
                        if s.panels.open
                            && s.active_side_tab() == Some(SideTab::Terminal)
                            && error.is_none()
                        {
                            s.ensure_side_terminal(false, cx);
                        }
                        if let Some(pending) = s.pending_cli.take() {
                            s.finish_cli(pending, &cmd, error, w, cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        this.start_cli(dir, window, cx);
        this.run(Command::Refresh, cx);
        this
    }
    fn run_silent(&self, cmd: Command) {
        if self.pending_command.is_some() {
            return;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }
    fn run(&mut self, cmd: Command, cx: &mut Context<Self>) {
        if self.pending_command.is_some() {
            return;
        }
        if let Some(tx) = &self.tx {
            let refreshing = matches!(cmd, Command::Refresh);
            let pending = if matches!(
                cmd,
                Command::SelectWorkspace(..)
                    | Command::SelectSession(..)
                    | Command::CloseSession(..)
            ) {
                PendingCommand::Selection
            } else {
                PendingCommand::Operation
            };
            if tx.send(cmd).is_ok() {
                if refreshing && let Some(files) = &self.panels.files {
                    files.update(cx, |tree, cx| tree.refresh(cx));
                }
                self.pending_command = Some(pending);
                if matches!(self.pending_command, Some(PendingCommand::Selection)) {
                    return;
                }
            } else {
                self.error = Some("后台工作线程已关闭，请重新打开应用".into());
            }
        }
        cx.notify();
    }
    fn is_processing(&self) -> bool {
        matches!(self.pending_command, Some(PendingCommand::Operation))
    }

    fn show_menu_at(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(PopupMenu) -> PopupMenu,
    ) {
        let previous_focus = window.focused(cx);
        let menu = PopupMenu::build(window, cx, |menu, _, _| {
            build(menu.when_some(previous_focus, |menu, focus| menu.action_context(focus)))
        });
        let dismiss = cx.subscribe_in(&menu, window, |workspace, _, _: &DismissEvent, _, cx| {
            workspace.context_menu = None;
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.context_menu = Some(WorkspaceMenu {
            position,
            menu,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    fn click(&mut self, cmd: Click, w: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            Click::Chat(action) => self.chat_action(action, w, cx),
            Click::Form(f) => {
                if self.pending_command.is_some() || self.tx.is_none() {
                    return;
                }
                self.form = Some(f);
                self.error = None;
                match &self.form {
                    Some(Form::WorkArea(project)) => {
                        self.begin_workspace_form(*project, None, w, cx);
                        return;
                    }
                    Some(Form::EditWorkspace(id)) => {
                        if let Some((project, workspace)) = self.view.library.workspace_index(id) {
                            self.begin_workspace_form(project, Some(workspace), w, cx);
                        } else {
                            self.form = None;
                            self.error = Some("工作区已移除".into());
                            cx.notify();
                        }
                        return;
                    }
                    Some(Form::BotEditor(workspace, bot)) => {
                        let workspace = workspace.clone();
                        self.begin_bot_editor(&workspace, *bot, w, cx);
                        return;
                    }
                    _ => {}
                }
                if matches!(
                    self.form,
                    Some(
                        Form::Delete(..)
                            | Form::DeleteWorkspace(_)
                            | Form::Archives(_)
                            | Form::Bots(_)
                            | Form::DeleteBot(..)
                    )
                ) {
                    self.focus.focus(w, cx);
                    cx.notify();
                    return;
                }
                self.path.update(cx, |i, cx| i.set_value("", w, cx));
                self.path.focus_handle(cx).focus(w, cx);
            }
            Click::Cancel => {
                if self.pending_command.is_some() {
                    return;
                }
                self.form = match self.form.take() {
                    Some(Form::BotEditor(workspace, _) | Form::DeleteBot(workspace, _)) => {
                        self.error = None;
                        Some(Form::Bots(workspace))
                    }
                    _ => None,
                };
                self.worktree_lookup = None;
                self.focus.focus(w, cx);
            }
            Click::Browse => {
                let paths = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("选择项目目录".into()),
                });
                cx.spawn_in(w, async move |this, cx| {
                    let result = paths.await;
                    let _ = this.update_in(cx, |s, w, cx| match result {
                        Ok(Ok(Some(paths))) if !paths.is_empty() => {
                            s.path.update(cx, |i, cx| {
                                i.set_value(paths[0].display().to_string(), w, cx)
                            });
                        }
                        Ok(Err(e)) => {
                            s.error = Some(e.to_string());
                            cx.notify();
                        }
                        _ => {}
                    });
                })
                .detach();
            }
            Click::Save => match self.form.clone() {
                Some(Form::Commit) => {
                    let message = self.message.read(cx).value().to_string();
                    if let Some(review) = self.view.review.clone() {
                        if message.trim().is_empty() {
                            self.error = Some("请输入提交说明".into());
                            self.message.focus_handle(cx).focus(w, cx);
                        } else {
                            self.run(Command::Commit(review, message), cx);
                        }
                    } else if let Some(slug) = &self.draft_slug {
                        self.run(Command::Review(slug.clone()), cx);
                    }
                }
                Some(Form::Delete(session, _)) => self.run(Command::Delete(session), cx),
                Some(Form::WorkArea(project)) => self.run(
                    Command::NewWorkspace(
                        project,
                        self.workspace_name.read(cx).value().to_string(),
                        self.checkout.clone(),
                    ),
                    cx,
                ),
                Some(Form::EditWorkspace(id)) => self.run(
                    Command::EditWorkspace(
                        id,
                        self.workspace_name.read(cx).value().to_string(),
                        self.checkout.clone(),
                    ),
                    cx,
                ),
                Some(Form::DeleteWorkspace(id)) => self.run(Command::DeleteWorkspace(id), cx),
                Some(Form::BotEditor(workspace, id)) => self.save_bot(workspace, id, cx),
                Some(Form::DeleteBot(workspace, id)) => {
                    self.run(Command::DeleteBot(workspace, id), cx);
                }
                Some(Form::Project) => {
                    let path = self.path.read(cx).value();
                    if path.trim().is_empty() {
                        self.error = Some("请选择项目目录".into());
                    } else {
                        self.run(Command::Add(PathBuf::from(path.trim())), cx);
                    }
                }
                None | Some(Form::Archives(_) | Form::Bots(_)) => {}
            },
            Click::NewSession(project, workspace) => {
                if self.pending_command.is_some() || self.tx.is_none() {
                    return;
                }
                let Some(agent) = std::iter::once(self.agent)
                    .chain(Agent::ALL)
                    .find(|agent| self.settings.can_use_provider(*agent))
                else {
                    self.error = Some("请在设置中启用可用的供应商。".into());
                    cx.notify();
                    return;
                };
                self.form = None;
                self.error = None;
                self.run(Command::NewSession(project, workspace, agent), cx);
            }
            Click::CloseSession(slug) => {
                cx.stop_propagation();
                self.run(Command::CloseSession(slug), cx);
                return;
            }
            Click::ConfigureSession(slug, agent) => {
                if self.pending_command.is_some()
                    || self.tx.is_none()
                    || !self.settings.can_use_provider(agent)
                {
                    return;
                }
                if !self
                    .view
                    .library
                    .session()
                    .is_some_and(|t| t.slug == slug && t.agent != agent && t.draft)
                {
                    return;
                }
                self.agent = agent;
                self.run(Command::ConfigureSession(slug, agent), cx);
            }
            Click::RunBot(workspace, id) => self.run_bot(workspace, id, cx),
            Click::SelectFile(file) => {
                if self.pending_command.is_some()
                    || (self.view.file.as_ref() == Some(&file) && !self.diff_loading)
                {
                    return;
                }
                if let Some(lines) = self.diff_cache.get(&file).cloned() {
                    self.set_patch(Some(file.clone()), lines, cx);
                    self.diff_loading = false;
                } else {
                    self.set_patch(Some(file.clone()), Arc::default(), cx);
                    self.diff_loading = true;
                }
                if let Some(tx) = &self.tx {
                    let _ = tx.send(Command::File(file));
                }
            }
            Click::ToggleLeftSidebar => {
                self.left_sidebar_open = !self.left_sidebar_open;
                if !self.left_sidebar_open {
                    self.finish_sidebar_resize();
                    if self.left_resize_focus.is_focused(w) {
                        self.focus.focus(w, cx);
                    }
                }
            }
            Click::ToggleSidebar => {
                let opening = !self.panels.open;
                self.set_right_open(opening, w, cx);
                if opening {
                    self.activate_side_tab(w, cx, true);
                }
            }
            Click::SideTab(tab) => {
                if !tab.available(self.view.is_git) || self.view.work_dir.is_none() {
                    return;
                }
                let opening = !self.panels.open;
                self.panels.select(tab);
                self.set_right_open(true, w, cx);
                self.activate_side_tab(w, cx, opening);
            }
            Click::ChoosePanel => {
                self.panels.choosing = !self.panels.choosing;
                self.activate_side_tab(w, cx, false);
            }
            Click::ClosePanel(tab) => {
                cx.stop_propagation();
                let active = self.active_side_tab();
                self.panels.close(tab);
                if tab == SideTab::Terminal {
                    self.terminal.clear();
                }
                if self.active_side_tab() != active {
                    self.activate_side_tab(w, cx, false);
                }
            }
            Click::ToggleProject(project) => {
                if !self.expanded_projects.insert(project) {
                    self.expanded_projects.remove(&project);
                }
            }
            Click::Run(c) => {
                self.run(c, cx);
                return;
            }
        }
        cx.notify();
    }
    fn release_sidebar_press(&mut self, cx: &mut Context<Self>) {
        let released_resize = self.finish_sidebar_resize();
        if self.pressed_sidebar_row.take().is_some() || released_resize {
            cx.notify();
        }
    }

    fn set_right_open(&mut self, open: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.panels.open == open {
            return;
        }
        if !open
            && self
                .sidebar_resize
                .is_some_and(|drag| drag.side == SidebarSide::Right)
        {
            self.finish_sidebar_resize();
        }
        self.panels.open = open;
        self.right_anim_seq = self.right_anim_seq.wrapping_add(1);
        if !open && (self.terminal.focus.is_focused(w) || self.picker_focus.contains_focused(w, cx))
        {
            self.focus.focus(w, cx);
        }
    }
    fn activate_side_tab(&mut self, w: &mut Window, cx: &mut Context<Self>, defer_review: bool) {
        let tab = self.active_side_tab();
        if self.pending_command.is_some() && tab != Some(SideTab::Files) {
            return;
        }
        match tab {
            None => self.picker_focus.focus(w, cx),
            Some(SideTab::Review) => {
                self.focus.focus(w, cx);
                if defer_review {
                    let seq = self.right_anim_seq;
                    cx.spawn_in(w, async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(260))
                            .await;
                        let _ = this.update(cx, |s, _| {
                            if s.right_anim_seq == seq
                                && s.panels.open
                                && s.active_side_tab() == Some(SideTab::Review)
                            {
                                s.run_silent(Command::RefreshGit);
                            }
                        });
                    })
                    .detach();
                } else {
                    self.run_silent(Command::RefreshGit);
                }
            }
            Some(SideTab::Terminal) => {
                self.terminal.focus.focus(w, cx);
                self.ensure_side_terminal(false, cx);
            }
            Some(SideTab::Files) => {
                self.focus.focus(w, cx);
                if let Some(root) = &self.view.work_dir {
                    self.panels.files.get_or_insert_with(|| {
                        cx.new(|cx| file_tree::FileTree::new(root.clone(), cx))
                    });
                }
            }
        }
    }
    fn sidebar_button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        icon: impl Into<Icon>,
        action: Click,
        selected: bool,
        cx: &Context<Self>,
    ) -> Button {
        let label = label.into();
        Button::new(id)
            .ghost()
            .w_full()
            .px(NAV_ROW_INSET)
            .icon(icon.into())
            .accessibility_label(label.clone())
            .tooltip(label.clone())
            .child(div().ml_1().flex_1().min_w_0().truncate().child(label))
            .selected(selected)
            .when(selected, |b| b.font_weight(FontWeight::MEDIUM))
            .disabled(self.is_processing())
            .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
    }
    fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        action: Click,
        disabled: bool,
        cx: &Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .h(px(ACTION_HEIGHT))
            .px_4()
            .rounded(px(8.))
            .font_weight(FontWeight::MEDIUM)
            .disabled(disabled)
            .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
    }
    fn action(
        &self,
        id: &'static str,
        label: &'static str,
        action: Click,
        cx: &Context<Self>,
    ) -> Button {
        self.button(
            id,
            label,
            action,
            self.is_processing() || self.tx.is_none(),
            cx,
        )
        .primary()
    }
    fn toolbar_button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        icon: impl Into<Icon>,
        action: Click,
        cx: &Context<Self>,
    ) -> Button {
        let label = label.into();
        Button::new(id)
            .icon(icon)
            .accessibility_label(label.clone())
            .tooltip(label)
            .ghost()
            .disabled(self.is_processing() || self.tx.is_none())
            .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
    }
    fn form_panel(&self, cx: &Context<Self>) -> Div {
        if let Some(Form::WorkArea(project)) = &self.form {
            return self.workspace_form(*project, None, cx);
        }
        if let Some(Form::EditWorkspace(id)) = &self.form
            && let Some((project, workspace)) = self.view.library.workspace_index(id)
        {
            return self.workspace_form(project, Some(workspace), cx);
        }
        if let Some(Form::Archives(workspace)) = &self.form {
            return self.archived_sessions(workspace, cx);
        }
        if let Some(Form::Bots(workspace)) = &self.form {
            return self.bot_list(workspace, cx);
        }
        if let Some(Form::BotEditor(_, bot)) = &self.form {
            return self.bot_form(bot.is_some(), cx);
        }
        let deletion = match &self.form {
            Some(Form::Delete(_, name)) => Some((
                format!("删除「{name}」？"),
                "删除会话记录并结束关联的进程。工作树、Git 分支和已写入的文件会保留。",
            )),
            Some(Form::DeleteWorkspace(id)) => self.view.library.workspace_index(id).map(|(p, w)| {
                let workspace = &self.view.library.projects[p].workspaces[w];
                let detail = match (workspace.sessions.is_empty(), workspace.bots.is_empty()) {
                    (true, true) => "项目文件、Git 工作树和分支会保留。",
                    (true, false) => "此工作区的 Bot 将一并删除。项目文件、Git 工作树和分支会保留。",
                    (false, true) => "此工作区的会话和待发消息将一并删除，运行中的会话会结束。项目文件、Git 工作树和分支会保留。",
                    (false, false) => "此工作区的 Bot、会话和待发消息将一并删除，运行中的会话会结束。项目文件、Git 工作树和分支会保留。",
                };
                (format!("删除工作区「{}」？", workspace.name), detail)
            }),
            Some(Form::DeleteBot(workspace, id)) => self.view.library.project_workspace(workspace)
                .and_then(|workspace| workspace.bot(*id))
                .map(|bot| (format!("删除 Bot「{}」？", bot.name), "删除任务配置。已运行的会话仍可查看。")),
            _ => None,
        };
        if let Some((title, detail)) = deletion {
            return col()
                .gap_3()
                .p_4()
                .rounded_lg()
                .bg(Surfaces::new(cx).card)
                .child(heading(title))
                .child(hint(detail, cx))
                .child(
                    row()
                        .gap_2()
                        .child(self.button(
                            "cancel-delete",
                            "取消",
                            Click::Cancel,
                            self.is_processing(),
                            cx,
                        ))
                        .child(
                            self.action("confirm-delete", "确认删除", Click::Save, cx)
                                .danger(),
                        ),
                );
        }
        if self.form == Some(Form::Commit) {
            let review = self.view.review.as_ref();
            return col()
                .min_h_0()
                .gap_2()
                .p_4()
                .rounded_md()
                .bg(Surfaces::new(cx).card)
                .border_1()
                .border_color(cx.theme().border)
                .child(heading("核对本地提交"))
                .when_some(review, |d, r| {
                    d.child(hint(
                        format!(
                            "{} · 基于 {} · 暂存树 {} · 已暂存 {} 个文件",
                            r.branch.trim_start_matches("refs/heads/"),
                            &r.head[..8],
                            &r.tree[..8],
                            r.files.len()
                        ),
                        cx,
                    ))
                    .child(
                        scroll_edges::VerticalScroll::new(
                            col()
                                .id("review-files")
                                .children(r.files.iter().map(|path| hint(path.clone(), cx))),
                        )
                        .max_h(px(130.)),
                    )
                })
                .child(hint("提交说明", cx))
                .child(
                    Input::new(&self.message)
                        .aria_label("提交说明")
                        .disabled(self.is_processing()),
                )
                .child(
                    row()
                        .gap_2()
                        .child(self.action(
                            "confirm-commit",
                            if review.is_some() {
                                "确认提交"
                            } else {
                                "重新核对"
                            },
                            Click::Save,
                            cx,
                        ))
                        .child(self.button(
                            "cancel-commit",
                            "取消",
                            Click::Cancel,
                            self.is_processing(),
                            cx,
                        )),
                );
        }
        col()
            .gap_4()
            .p_5()
            .rounded_lg()
            .bg(Surfaces::new(cx).card)
            .border_1()
            .border_color(cx.theme().border)
            .child(heading("添加本地项目"))
            .child(
                col().gap_1p5().child(hint("项目目录", cx)).child(
                    row()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.path)
                                    .h(px(ACTION_HEIGHT))
                                    .aria_label("项目目录"),
                            ),
                        )
                        .child(
                            self.button("browse", "浏览…", Click::Browse, self.is_processing(), cx)
                                .icon(IconName::FolderOpen),
                        ),
                ),
            )
            .child(
                row()
                    .justify_end()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .pt_3()
                    .gap_2()
                    .child(
                        self.action("commit-form", "添加项目", Click::Save, cx)
                            .icon(IconName::Plus),
                    )
                    .child(self.button(
                        "cancel-form",
                        "取消",
                        Click::Cancel,
                        self.is_processing(),
                        cx,
                    )),
            )
    }
    fn empty_workspace(&self, cx: &Context<Self>) -> Div {
        let v = &self.view;
        let (title, detail, label, action, icon) = match (v.library.selected, v.library.project()) {
            (Some(p), Some(project))
                if project.scratch
                    && let Some(workspace) = project.selected =>
            {
                (
                    "开始新对话",
                    "选择智能体，开始一段对话。",
                    "新建对话",
                    Click::NewSession(p, workspace),
                    gpui::assets::IconName::MessageSquare,
                )
            }
            (Some(p), Some(project)) if project.workspace().is_none() => (
                "创建工作区",
                "先为项目创建工作区，再在其中新建会话。",
                "新建工作区",
                Click::Form(Form::WorkArea(p)),
                gpui::assets::IconName::FolderPlus,
            ),
            (Some(p), Some(project)) if let Some(workspace) = project.selected => (
                "开始新会话",
                "在当前工作区开始与智能体对话。",
                "新建会话",
                Click::NewSession(p, workspace),
                gpui::assets::IconName::MessageSquare,
            ),
            _ => (
                "打开本地项目",
                "选择项目目录后创建工作区。",
                "添加项目",
                Click::Form(Form::Project),
                gpui::assets::IconName::FolderOpen,
            ),
        };
        col().flex_1().min_h_0().gap_2().p_3().child(
            col()
                .flex_1()
                .justify_center()
                .items_center()
                .gap_3()
                .child(
                    Icon::new(icon)
                        .with_size(px(27.))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(heading(title))
                .child(hint(detail, cx))
                .child(self.action("empty-action", label, action, cx)),
        )
    }
}
fn col() -> Div {
    div().flex().flex_col()
}
fn row() -> Div {
    div().flex().flex_row().items_center()
}
const ANTIGRAVITY_ICON_SVG: &[u8] = include_bytes!("../assets/icons/antigravity.svg");
const CODEX_ICON_SVG: &[u8] = include_bytes!("../assets/icons/codex.svg");

fn agent_icon(agent: Agent, cx: &App) -> Icon {
    let svg = match agent {
        Agent::CodexChat => CODEX_ICON_SVG,
        Agent::AntigravityChat => ANTIGRAVITY_ICON_SVG,
    };
    Icon::empty().data(svg).text_color(cx.theme().ring)
}
const BRAND_SLASH_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 100 100"><path d="M 69 24 L 36 77" fill="none" stroke="currentColor" stroke-width="13.5" stroke-linecap="round"/></svg>"#;
const BRAND_DOT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 100 100"><circle cx="33" cy="35" r="9.2" fill="currentColor"/></svg>"#;

fn brand_logo() -> Div {
    div()
        .relative()
        .size(px(24.))
        .rounded(px(5.3))
        .bg(rgb(0x18181b))
        .child(
            div().absolute().inset_0().child(
                Icon::empty()
                    .data(BRAND_SLASH_SVG)
                    .with_size(px(24.))
                    .text_color(rgb(0xfafafa)),
            ),
        )
        .child(
            div().absolute().inset_0().child(
                Icon::empty()
                    .data(BRAND_DOT_SVG)
                    .with_size(px(24.))
                    .text_color(rgb(0x818cf8)),
            ),
        )
}
fn error_message(id: &'static str, message: &str, cx: &App) -> impl IntoElement + use<> {
    div()
        .id(id)
        .role(Role::Alert)
        .aria_label(message.to_owned())
        .text_color(Surfaces::new(cx).negative)
        .text_sm()
        .child(short(message, 360))
}
fn hint(s: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let s = s.into();
    div()
        .id(s.clone())
        .role(Role::Label)
        .aria_value(s.clone())
        .aria_label(s.clone())
        .text_size(rems(0.75))
        .text_color(cx.theme().muted_foreground)
        .child(s)
}
fn heading(s: impl Into<SharedString>) -> Stateful<Div> {
    let s = s.into();
    div()
        .id(s.clone())
        .role(Role::Heading)
        .aria_label(s.clone())
        .text_xl()
        .font_weight(FontWeight::SEMIBOLD)
        .child(s)
}
fn dot(live: bool, cx: &App) -> Div {
    div().size(px(7.)).rounded_full().bg(if live {
        Surfaces::new(cx).positive
    } else {
        cx.theme().muted_foreground
    })
}
fn loading_bars(ink: Hsla, scale: f32) -> Div {
    row()
        .h(px(28. * scale))
        .gap(px(4. * scale))
        .children((0usize..4).map(|i| {
            div()
                .w(px(4. * scale))
                .h(px(12. * scale))
                .rounded_full()
                .bg(ink)
                .with_animation(
                    ("loading-stroke", i),
                    Animation::new(std::time::Duration::from_millis(1500)).repeat(),
                    move |stroke, t| {
                        let wave =
                            0.5 + 0.5 * ((t - i as f32 * 0.13) * std::f32::consts::TAU).cos();
                        stroke
                            .h(px((8. + 16. * wave) * scale))
                            .opacity(0.4 + 0.6 * wave)
                    },
                )
        }))
}
fn connection_indicator(status: &str, dark: bool, cx: &App) -> Div {
    let ink = if dark && !cx.theme().is_dark() {
        rgb(0xbab2ec).into()
    } else {
        cx.theme().ring
    };
    col()
        .gap_2()
        .items_center()
        .child(
            row()
                .gap_1()
                .text_color(ink)
                .child(Icon::new(IconName::ChevronLeft).small())
                .child(loading_bars(ink, 1.))
                .child(Icon::new(IconName::ChevronRight).small()),
        )
        .child(hint(status.to_owned(), cx).when(dark, |d| d.text_color(rgb(0xc3c8cf))))
}
fn short(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s.to_owned()
    }
}

fn window_title_bar(title_bar: TitleBar) -> Div {
    div()
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            GlobalState::suppress_text_selection(cx);
        })
        .child(title_bar)
}

impl Workspace {
    fn open_in_editor(&self) -> impl IntoElement {
        let work_dir = self.view.work_dir.clone();
        Button::new("open-in-editor")
            .ghost()
            .w(px(48.))
            .px(px(8.))
            .child(
                row()
                    .gap(px(4.))
                    .child(Icon::new(gpui::assets::IconName::ExternalLink).with_size(px(16.)))
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .with_size(px(12.))
                            .opacity(0.75),
                    ),
            )
            .disabled(work_dir.is_none())
            .tooltip("在编辑器中打开")
            .accessibility_label("在编辑器中打开")
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let Some(work_dir) = &work_dir else {
                    return menu;
                };
                for editor in crate::editors::EDITORS {
                    let Some(exe) = editor.locate() else { continue };
                    let label = format!("在 {} 中打开", editor.name);
                    let dir = work_dir.clone();
                    menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                        move |_, window, cx| {
                            let (exe, dir) = (exe.clone(), dir.clone());
                            let task = cx
                                .background_executor()
                                .spawn(async move { crate::editors::open(&exe, &dir) });
                            let label = label.clone();
                            window
                                .spawn(cx, async move |cx| {
                                    if let Err(err) = task.await {
                                        let _ = cx.update(|window, cx| {
                                            window.push_notification(
                                                notification::Notification::error(format!(
                                                    "{label}失败（{err:#}）"
                                                )),
                                                cx,
                                            );
                                        });
                                    }
                                })
                                .detach();
                        },
                    ));
                }
                if menu.is_empty() {
                    menu.label("没有可用的编辑器")
                } else {
                    menu
                }
            })
    }

    fn sidebar_toggle(&self, side: SidebarSide, cx: &Context<Self>) -> Button {
        let (id, label, icon, action) = match (side, self.left_sidebar_open, self.panels.open) {
            (SidebarSide::Left, true, _) => (
                "toggle-left-sidebar",
                "收起左侧栏",
                IconName::PanelLeftClose,
                Click::ToggleLeftSidebar,
            ),
            (SidebarSide::Left, false, _) => (
                "toggle-left-sidebar",
                "展开左侧栏",
                IconName::PanelLeftOpen,
                Click::ToggleLeftSidebar,
            ),
            (SidebarSide::Right, _, true) => (
                "toggle-right-sidebar",
                "收起右侧栏",
                IconName::PanelRightClose,
                Click::ToggleSidebar,
            ),
            (SidebarSide::Right, _, false) => (
                "toggle-right-sidebar",
                "展开右侧栏",
                IconName::PanelRightOpen,
                Click::ToggleSidebar,
            ),
        };
        Button::new(id)
            .ghost()
            .icon(icon)
            .accessibility_label(label)
            .tooltip(if side == SidebarSide::Left {
                format!("{label}（Ctrl+B）")
            } else {
                label.to_owned()
            })
            .disabled(side == SidebarSide::Right && (self.is_processing() || self.tx.is_none()))
            .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
    }

    fn title_bar(&self, left_extent: f32, cx: &Context<Self>) -> TitleBar {
        let v = &self.view;
        let p = v.library.project();
        let workspace = v.library.workspace();
        let standalone = p.filter(|p| p.scratch).and(workspace);
        let title = standalone
            .and_then(|w| w.session())
            .map(|session| session.name.clone())
            .or_else(|| workspace.map(|w| w.name.clone()))
            .or_else(|| p.map(|p| p.name()))
            .unwrap_or_else(|| "对话".into());
        TitleBar::new()
            .h(px(42.))
            .pl(px(PANEL_GAP))
            .bg(transparent_black())
            .border_b(px(0.))
            .child(
                row()
                    .flex_shrink_0()
                    .pl(px(6.))
                    .pr_1()
                    .gap_2()
                    .min_w(px(left_extent))
                    .child(brand_logo())
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("yi-code"),
                    )
                    .child(
                        row()
                            .occlude()
                            .gap_1()
                            .child(self.sidebar_toggle(SidebarSide::Left, cx))
                            .child(self.settings_button(cx)),
                    ),
            )
            .child(
                row()
                    .pl_3()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .when_some(p.filter(|p| workspace.is_some() && !p.scratch), |d, p| {
                        d.child(
                            div()
                                .text_size(rems(0.9375))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().muted_foreground)
                                .max_w(px(180.))
                                .truncate()
                                .child(p.name()),
                        )
                        .child(
                            div()
                                .text_size(rems(0.9375))
                                .text_color(cx.theme().muted_foreground)
                                .child("/"),
                        )
                    })
                    .child(
                        Icon::new(if p.is_some_and(|p| p.scratch) {
                            gpui::assets::IconName::MessageSquare
                        } else if workspace.is_some_and(|w| w.worktree.is_some()) {
                            gpui::assets::IconName::GitBranch
                        } else {
                            gpui::assets::IconName::Folder
                        })
                        .small(),
                    )
                    .child(heading(title.clone()).text_size(rems(0.9375)).truncate()),
            )
            .child(
                row()
                    .id("title-actions")
                    .occlude()
                    .px_2()
                    .gap_1()
                    .child(self.open_in_editor())
                    .child({
                        let changes = v.files.chunk_by(|a, b| a.path == b.path).count();
                        div()
                            .relative()
                            .child(self.sidebar_toggle(SidebarSide::Right, cx))
                            .when(changes > 0 && !self.panels.open, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top(px(3.))
                                        .right(px(3.))
                                        .size(px(6.))
                                        .rounded_full()
                                        .bg(cx.theme().ring),
                                )
                            })
                    })
                    .child(self.toolbar_button(
                        "refresh",
                        "刷新（F5）",
                        IconName::RefreshCw,
                        Click::Run(Command::Refresh),
                        cx,
                    )),
            )
    }

    fn left_sidebar_max(viewport: f32, right_mounted: bool) -> f32 {
        let right = if right_mounted {
            RIGHT_SIDEBAR_MIN + SIDEBAR_HANDLE
        } else {
            0.
        };
        (viewport - 2. * PANEL_GAP - SIDEBAR_HANDLE - CENTER_MIN - right)
            .clamp(LEFT_SIDEBAR_MIN, LEFT_SIDEBAR_MAX)
    }

    fn left_sidebar_width(&self, viewport: f32, right_mounted: bool) -> f32 {
        self.sidebar_preview_width(SidebarSide::Left)
            .unwrap_or(self.settings.sidebar_widths.left)
            .clamp(
                LEFT_SIDEBAR_MIN,
                Self::left_sidebar_max(viewport, right_mounted),
            )
    }

    fn right_sidebar_max(viewport: f32, left_reserved: f32) -> f32 {
        (viewport - 2. * PANEL_GAP - left_reserved - SIDEBAR_HANDLE - CENTER_MIN)
            .max(RIGHT_SIDEBAR_MIN)
    }

    fn sidebar_preview_width(&self, side: SidebarSide) -> Option<f32> {
        self.sidebar_resize
            .filter(|drag| drag.side == side)
            .and_then(|drag| drag.preview_width)
    }

    fn set_sidebar_width(&mut self, side: SidebarSide, width: Option<f32>) {
        let widths = &mut self.settings.sidebar_widths;
        let changed = match side {
            SidebarSide::Left => {
                let width = width.unwrap_or(LEFT_SIDEBAR_WIDTH);
                std::mem::replace(&mut widths.left, width) != width
            }
            SidebarSide::Right => {
                let Some(dir) = &self.view.work_dir else {
                    return;
                };
                if let Some(width) = width {
                    widths.right.insert(dir.clone(), width) != Some(width)
                } else {
                    widths.right.remove(dir).is_some()
                }
            }
        };
        if changed && self.tx.is_some() {
            self.settings.save_sidebar_widths();
        }
    }

    fn finish_sidebar_resize(&mut self) -> bool {
        let Some(drag) = self.sidebar_resize.take() else {
            return false;
        };
        if let Some(width) = drag.preview_width {
            self.set_sidebar_width(drag.side, Some(width));
        }
        true
    }

    fn resize_handle(&self, side: SidebarSide, width: f32, cx: &Context<Self>) -> Stateful<Div> {
        let id = match side {
            SidebarSide::Left => "left-sidebar-resize",
            SidebarSide::Right => "right-sidebar-resize",
        };
        let dragging = self.sidebar_resize.is_some_and(|drag| drag.side == side);
        let active = cx.theme().ring.opacity(0.74);
        div()
            .id(id)
            .group(id)
            .w(px(SIDEBAR_HANDLE))
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, event: &MouseDownEvent, _, cx| {
                    if !match side {
                        SidebarSide::Left => s.left_sidebar_open,
                        SidebarSide::Right => s.panels.open,
                    } {
                        return;
                    }
                    if event.click_count >= 2 {
                        s.sidebar_resize = None;
                        s.set_sidebar_width(side, None);
                    } else {
                        s.sidebar_resize = Some(SidebarResize {
                            side,
                            start_x: event.position.x,
                            start_width: width,
                            preview_width: None,
                        });
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .role(Role::Splitter)
            .aria_label(match side {
                SidebarSide::Left => "调整左侧栏宽度",
                SidebarSide::Right => "调整右侧栏宽度",
            })
            .aria_value(format!("{width:.0}"))
            .when(side == SidebarSide::Left, |d| {
                d.aria_description("使用左、右方向键调整宽度")
                    .track_focus(&self.left_resize_focus)
                    .focus_visible(|style| style.bg(active.opacity(0.22)))
                    .on_key_down(cx.listener(move |s, event: &KeyDownEvent, w, cx| {
                        let max = Self::left_sidebar_max(
                            f32::from(w.viewport_size().width),
                            s.panels.open,
                        );
                        let next = match event.keystroke.key.as_str() {
                            "left" => width - 16.,
                            "right" => width + 16.,
                            "home" => LEFT_SIDEBAR_MIN,
                            "end" => max,
                            _ => return,
                        };
                        s.set_sidebar_width(
                            SidebarSide::Left,
                            Some(next.clamp(LEFT_SIDEBAR_MIN, max)),
                        );
                        cx.stop_propagation();
                        cx.notify();
                    }))
            })
            .child(
                div()
                    .w(px(3.))
                    .h(px(36.))
                    .rounded_full()
                    .bg(if dragging {
                        active
                    } else if side == SidebarSide::Left {
                        cx.theme().muted_foreground.opacity(0.21)
                    } else {
                        transparent_black()
                    })
                    .group_hover(id, |style| {
                        style.bg(if dragging {
                            active
                        } else {
                            cx.theme().muted_foreground.opacity(0.48)
                        })
                    }),
            )
    }
}
impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.settings.open {
            return self.settings_page(cx).into_any_element();
        }
        let v = &self.view;
        let chat = acp_chat::task(v);
        let viewport_w = f32::from(window.viewport_size().width);
        let left_progress = spring(
            "left-sidebar-drawer",
            if self.left_sidebar_open { 1. } else { 0. },
            SIDEBAR_SPRING,
            window,
            cx,
        )
        .clamp(0.0_f32, 1.);
        let drawer_id = v
            .work_dir
            .as_deref()
            .map(|dir| ElementId::from(Arc::<std::path::Path>::from(dir)))
            .unwrap_or_else(|| "right-sidebar-drawer".into());
        let right_progress = spring(
            drawer_id,
            if self.panels.open { 1. } else { 0. },
            SIDEBAR_SPRING,
            window,
            cx,
        )
        .clamp(0.0_f32, 1.);
        let right_mounted = self.panels.open || right_progress > 0.;
        let left_width = self.left_sidebar_width(viewport_w, right_mounted);
        let left_full_extent = left_width + SIDEBAR_HANDLE;
        let left_extent = left_full_extent * left_progress;
        let left_reserved = if self.left_sidebar_open || left_progress > 0. {
            left_full_extent
        } else {
            0.
        };
        let default_drawer_w = (viewport_w * 0.36).clamp(340.0, 500.0);
        let drawer_w = self
            .sidebar_preview_width(SidebarSide::Right)
            .or_else(|| {
                v.work_dir
                    .as_ref()
                    .and_then(|dir| self.settings.sidebar_widths.right.get(dir).copied())
            })
            .unwrap_or(default_drawer_w)
            .clamp(
                RIGHT_SIDEBAR_MIN,
                Self::right_sidebar_max(viewport_w, left_reserved),
            );
        let right_extent = (drawer_w + SIDEBAR_HANDLE) * right_progress;
        let location = v
            .library
            .directory()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "对话".into());
        col()
            .size_full()
            .bg(self.settings.appearance.window_color(cx))
            .text_color(cx.theme().foreground)
            .font_family(cx.theme().font_family.clone())
            .text_size(rems(0.875))
            .when(self.sidebar_resize.is_some(), |d| d.cursor_col_resize())
            .on_mouse_move(cx.listener(|s, event: &MouseMoveEvent, window, cx| {
                if event.pressed_button != Some(MouseButton::Left)
                    && s.pressed_sidebar_row.take().is_some()
                {
                    cx.notify();
                }
                let Some(drag) = s.sidebar_resize else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    s.finish_sidebar_resize();
                    cx.notify();
                    return;
                }
                let viewport = f32::from(window.viewport_size().width);
                let delta = f32::from(event.position.x - drag.start_x);
                let width = match drag.side {
                    SidebarSide::Left => {
                        (drag.start_width + delta)
                            .clamp(LEFT_SIDEBAR_MIN, Self::left_sidebar_max(viewport, s.panels.open))
                    }
                    SidebarSide::Right => {
                        let left = if s.left_sidebar_open {
                            s.left_sidebar_width(viewport, true) + SIDEBAR_HANDLE
                        } else {
                            0.
                        };
                        (drag.start_width - delta)
                            .clamp(RIGHT_SIDEBAR_MIN, Self::right_sidebar_max(viewport, left))
                    }
                };
                s.sidebar_resize = Some(SidebarResize {
                    preview_width: (width != drag.start_width).then_some(width),
                    ..drag
                });
                cx.notify();
            }))
            .capture_any_mouse_up(cx.listener(|s, event: &MouseUpEvent, _, cx| {
                if event.button == MouseButton::Left {
                    s.release_sidebar_press(cx);
                }
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| s.release_sidebar_press(cx)),
            )
            .key_context("YiWorkspace")
            .track_focus(&self.focus)
            .on_action(
                cx.listener(|s, _: &AddProject, w, cx| s.click(Click::Form(Form::Project), w, cx)),
            )
            .on_action(cx.listener(|s, _: &NewSession, w, cx| {
                if let Some(p) = s.view.library.selected {
                    let action = s.view.library.project().and_then(|p| p.selected)
                        .map_or(Click::Form(Form::WorkArea(p)), |workspace| Click::NewSession(p, workspace));
                    s.click(action, w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &Refresh, _, cx| s.run(Command::Refresh, cx)))
            .on_action(cx.listener(|s, _: &ToggleLeftSidebar, w, cx| {
                s.click(Click::ToggleLeftSidebar, w, cx);
            }))
            .on_action(cx.listener(|s, _: &Terminal, w, cx| {
                s.set_right_open(false, w, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|s, _: &Changes, w, cx| {
                if s.panels.open && s.active_side_tab() == Some(SideTab::Review) {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::Review), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &OpenTerminalPanel, w, cx| {
                s.click(Click::SideTab(SideTab::Terminal), w, cx);
            }))
            .on_action(cx.listener(|s, _: &OpenFilesPanel, w, cx| {
                s.click(Click::SideTab(SideTab::Files), w, cx);
            }))
            .on_action(cx.listener(|s, _: &CancelForm, w, cx| {
                if s.form.is_none() && s.panels.open && s.panels.choosing && s.picker_focus.contains_focused(w, cx) {
                    s.click(Click::ChoosePanel, w, cx);
                } else if s.form.is_none() && s.settings.general.escape_stops_agent {
                    s.stop_active_chat(w, cx);
                } else {
                    s.click(Click::Cancel, w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &FocusTerminal, w, cx| {
                if s.form.is_none() {
                    if s.panels.open && s.active_side_tab() == Some(SideTab::Terminal) {
                        s.terminal.focus.focus(w, cx);
                    }
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|s, _: &FocusInput, w, cx| {
                if s.form.is_none() && acp_chat::task(&s.view).is_some() {
                    s.chats.input.focus_handle(cx).focus(w, cx);
                    cx.notify();
                }
            }))
            .child(window_title_bar(self.title_bar(left_extent, cx)))
            .children(self.context_menu.as_ref().map(WorkspaceMenu::element))
            .child(
                row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .px(px(PANEL_GAP))
                    .pb(px(PANEL_GAP))
                    .when(left_progress > 0., |d| {
                        d.child(
                            div()
                                .w(px(left_extent))
                                .flex_shrink_0()
                                .h_full()
                                .overflow_hidden()
                                .opacity(left_progress)
                                .child(
                                    row()
                                        .w(px(left_full_extent))
                                        .h_full()
                                        .items_stretch()
                                        .child(self.sidebar(left_width, cx))
                                        .child(self.resize_handle(SidebarSide::Left, left_width, cx)),
                                ),
                        )
                    })
                    .child(
                        row()
                            .items_stretch()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .rounded_md()
                                    .overflow_hidden()
                                    .bg(Surfaces::new(cx).content)
                                    .when_some(v.library.project().filter(|p| !p.scratch).and_then(|p| p.workspace()), |d, workspace| {
                                        d.child(self.session_tabs(workspace, cx))
                                    })
                                    .child(
                                        col()
                                            .flex_1()
                                            .min_h_0()
                                            .when_some(
                                                self.error.as_ref().or(v.workspace_error.as_ref()),
                                                |d, e| {
                                                    let column = if chat.is_some() && self.form.is_none() {
                                                        acp_chat::chat_column()
                                                    } else {
                                                        div().px_4()
                                                    };
                                                    d.child(
                                                        column.py_1().child(error_message(
                                                            "command-error",
                                                            e, cx)),
                                                    )
                                                },
                                            )
                                            .when(
                                                self.form.is_none() && !v.notice.is_empty(),
                                                |d| d.child(hint(v.notice.clone(), cx).px_4().py_1()),
                                            )
                                            .when(self.form.is_some(), |d| {
                                                d.child(
                                                    scroll_edges::VerticalScroll::new(
                                                        col().id("form-scroll")
                                                            .items_center()
                                                            .p_4()
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .max_w(px(620.))
                                                                    .child(self.form_panel(cx)),
                                                            ),
                                                    ).flex_1(),
                                                )
                                            })
                                            .when(self.form.is_none(), |d| {
                                                let main = if let Some(chat) = chat {
                                                    self.render_chat(chat, window, cx)
                                                } else {
                                                    self.empty_workspace(cx)
                                                };
                                                d.child(main)
                                            }),
                                    )
                                    .when(v.is_git && (chat.is_none() || self.form.is_some()), |d| {
                                        d.child(
                                            div().flex_shrink_0().pb_1().child(
                                                row()
                                                    .h(px(26.))
                                                    .w_full()
                                                    .px_4()
                                                    .gap_2()
                                                    .child(
                                                        row()
                                                            .id("workspace-branch")
                                                            .min_w_0()
                                                            .gap_1p5()
                                                            .when(!location.is_empty(), |d| {
                                                                let tip = location.clone();
                                                                d.tooltip(move |w, cx| {
                                                                    Tooltip::new(tip.clone())
                                                                        .build(w, cx)
                                                                })
                                                            })
                                                            .child(
                                                                Icon::new(
                                                                    gpui::assets::IconName::GitBranch,
                                                                )
                                                                .xsmall()
                                                                .text_color(cx.theme().muted_foreground),
                                                            )
                                                            .child(
                                                                hint(if self.is_processing() {
                                                                    "处理中…"
                                                                } else if !v.branch.is_empty() {
                                                                    &v.branch
                                                                } else {
                                                                    "本地"
                                                                }, cx)
                                                                .truncate(),
                                                            ),
                                                    ),
                                            ),
                                        )
                                    }),
                            )
                            .when(right_progress > 0., |d| {
                                d.child(div()
                                    .w(px(right_extent))
                                    .h_full()
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .opacity(right_progress)
                                    .child(
                                        row()
                                            .w(px(drawer_w + SIDEBAR_HANDLE))
                                            .h_full()
                                            .items_stretch()
                                            .child(self.resize_handle(SidebarSide::Right, drawer_w, cx))
                                            .child(
                                                col()
                                                    .w(px(drawer_w))
                                                    .h_full()
                                                    .rounded_md()
                                                    .overflow_hidden()
                                                    .bg(Surfaces::new(cx).content)
                                                    .child(self.right_sidebar(cx)),
                                            ),
                                    ))
                            }),
                    ),
            )
            .into_any_element()
    }
}
