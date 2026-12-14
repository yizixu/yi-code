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
mod memory_panel;
mod navigation;
mod notices;
mod review;
mod scroll_edges;
mod settings;
mod side_panels;
mod state_store;
mod terminal_pane;
use acp_chat::{ChatAction, Chats};
use appearance::{Accent, Appearance, DEFAULT_FONT, Surfaces, ThemeChoice};
use bots::BotEditor;
use memory_panel::{MemoryAction, MemoryPanelState};
use settings::{SendKey, Settings};
use side_panels::{SIDE_PANEL_INSET, SidePanels, SideTab};
pub(crate) use state_store::initial_window_bounds;
use state_store::{SavedWindowBounds, UiState};
use terminal_pane::Pane;

const PANEL_GAP: f32 = 10.;
const PANE_RADIUS: Pixels = px(18.);
const STRIP_HEIGHT: Pixels = px(48.);
const NAV_ROW_INSET: Pixels = px(10.);
const LEFT_SIDEBAR_WIDTH: f32 = 256.;
const LEFT_SIDEBAR_MIN: f32 = 216.;
const LEFT_SIDEBAR_MAX: f32 = 360.;
const RIGHT_SIDEBAR_MIN: f32 = 280.;
const SIDEBAR_HANDLE: f32 = 10.;
const CENTER_MIN: f32 = 320.;
const SIDEBAR_SPRING: Spring = Spring::new(Duration::from_millis(331)).with_epsilon(0.001);
const ACTION_HEIGHT: f32 = 36.;
const MONO: &str = "Consolas";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum WorkspaceStatusGroup {
    Pending,
    Running,
    Unread,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SessionListTab {
    #[default]
    Open,
    Closed,
    Archived,
}

gpui::actions!(
    yi_code,
    [
        AddProject,
        NewSession,
        Refresh,
        Changes,
        FocusInput,
        FocusSearch,
        FindInChat,
        SendChat,
        FocusTerminal,
        OpenTerminalPanel,
        OpenFilesPanel,
        ToggleLeftSidebar,
        OpenSettings,
        CancelForm,
        CloseSettings,
        PopupUp,
        PopupDown,
        PopupConfirm,
        PopupDismiss
    ]
);
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-o", AddProject, Some("YiWorkspace")),
        KeyBinding::new("ctrl-n", NewSession, Some("YiWorkspace")),
        KeyBinding::new("ctrl-k", FocusSearch, Some("YiWorkspace")),
        KeyBinding::new("ctrl-b", ToggleLeftSidebar, Some("YiWorkspace")),
        KeyBinding::new("ctrl-,", OpenSettings, Some("YiWorkspace")),
        KeyBinding::new("ctrl-,", CloseSettings, Some("YiSettings")),
        KeyBinding::new("f5", Refresh, Some("YiWorkspace")),
        KeyBinding::new("ctrl-1", OpenFilesPanel, Some("YiWorkspace")),
        KeyBinding::new("ctrl-2", Changes, Some("YiWorkspace")),
        KeyBinding::new("ctrl-3", OpenTerminalPanel, Some("YiWorkspace")),
        KeyBinding::new("f6", FocusTerminal, Some("YiWorkspace")),
        KeyBinding::new("ctrl-l", FocusInput, Some("YiWorkspace && !YiTerminal")),
        KeyBinding::new("ctrl-f", FindInChat, Some("YiWorkspace")),
        KeyBinding::new("ctrl-f", FindInChat, Some("YiWorkspace > Input")),
        KeyBinding::new("ctrl-enter", SendChat, Some("YiChatInput > Input")),
        KeyBinding::new("up", PopupUp, Some("YiChatPopup > Input")),
        KeyBinding::new("down", PopupDown, Some("YiChatPopup > Input")),
        KeyBinding::new("tab", PopupConfirm, Some("YiChatPopup > Input")),
        KeyBinding::new("enter", PopupConfirm, Some("YiChatPopup > Input")),
        KeyBinding::new("escape", PopupDismiss, Some("YiChatPopup > Input")),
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
    AllArchives,
    RenameSession(String, String),
    Delete(String, String),
    NewBranch(String),
    DiscardFiles(String, Vec<crate::git::Change>),
    Bots,
    BotEditor(Option<Uuid>),
    DeleteBot(Uuid),
    Memory {
        scope: crate::memory::MemoryScope,
        return_to: Option<Box<Form>>,
    },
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
    CloseSessions(Vec<String>, Option<String>),
    ConfigureSession(String, Agent),
    AssignSessionBot(String, Option<Uuid>),
    OpenBot(Uuid),
    NewBotTopic(Uuid),
    StartBotInWorkspace(Uuid, String),
    ToggleBotTopics(Uuid),
    Memory(MemoryAction),
    SelectFile(crate::git::Change),
    ToggleLeftSidebar,
    ToggleSidebar,
    ToggleTheme,
    ToggleDiffModal,
    OpenImagePreview(acp_chat::ImagePreview),
    StepImagePreview(isize),
    CloseImagePreview,
    ClearSearch,
    SideTab(SideTab),
    ChoosePanel,
    ClosePanel(SideTab),
    ToggleProject(usize),
    ToggleWorkspaceStatus(String, WorkspaceStatusGroup),
    Chat(ChatAction),
}

enum PendingCommand {
    Selection,
    Operation,
    GitRefresh,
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

#[derive(Default, PartialEq, Eq)]
struct SessionTabReveal {
    workspace_id: String,
    active_slug: Option<String>,
    open_count: usize,
    viewport_px: i32,
}

pub struct Workspace {
    view: View,
    tx: Option<std::sync::mpsc::Sender<Command>>,
    pending_command: Option<PendingCommand>,
    pending_cli: Option<cli_commands::Pending>,
    cli_dir: Option<PathBuf>,
    terminal: Pane,
    terminals: std::collections::HashMap<PathBuf, terminal_pane::TerminalGroup>,
    error: Option<String>,
    notices: notices::NoticeCenter,
    last_notice_seq: u64,
    focus: FocusHandle,
    chats: Chats,
    bot_editor: BotEditor,
    memory_panel: MemoryPanelState,
    last_editor: Option<crate::editors::EditorKind>,
    ui_state_dir: PathBuf,
    ui_state: UiState,
    ui_state_save_task: Option<Task<()>>,
    projects_hydrated: bool,
    context_menu: Option<WorkspaceMenu>,
    settings: Settings,
    path: Entity<InputState>,
    workspace_name: Entity<InputState>,
    checkout: Checkout,
    worktree_choices: Option<Result<Vec<crate::git::Worktree>, String>>,
    worktree_lookup: Option<Task<()>>,
    message: Entity<InputState>,
    review_message: Entity<TextareaState>,
    sidebar_search: Entity<InputState>,
    draft_slug: Option<String>,
    right_anim_seq: u64,
    diff_modal_open: bool,
    image_preview: Option<acp_chat::ImagePreview>,
    review_fetch_last: std::collections::HashMap<PathBuf, std::time::Instant>,
    review_fetching: Option<PathBuf>,
    panels: SidePanels,
    inactive_panels: std::collections::HashMap<PathBuf, SidePanels>,
    picker_focus: FocusHandle,
    session_tab_scroll: ScrollHandle,
    session_tab_reveal: SessionTabReveal,
    session_list_tab: SessionListTab,
    left_sidebar_open: bool,
    left_sidebar_scroll: ScrollHandle,
    conversation_scroll: ScrollHandle,
    reveal_conversation: Option<usize>,
    left_resize_focus: FocusHandle,
    sidebar_resize: Option<SidebarResize>,
    form: Option<Form>,
    agent: Agent,
    expanded_projects: HashSet<usize>,
    expanded_bots: HashSet<Uuid>,
    expanded_workspace_groups: std::collections::HashMap<String, WorkspaceStatusGroup>,
    pressed_sidebar_row: Option<SidebarRow>,
    diff_preview: Option<Entity<gpui::component::diff::DiffState>>,
    diff_cache: std::collections::HashMap<crate::git::Change, Arc<str>>,
    review_selected: HashSet<crate::git::Change>,
    review_last_checked: Option<crate::git::Change>,
    review_collapsed: HashSet<Area>,
    review_ai_task: Option<Task<()>>,
    review_ai_generating: bool,
    diff_loading: bool,
}
impl Workspace {
    pub fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = cx.new(|cx| InputState::new(window, cx).placeholder(r"D:\code\project"));
        let workspace_name = cx.new(|cx| InputState::new(window, cx).placeholder("输入工作区名称"));
        let message = cx
            .new(|cx| InputState::new(window, cx).placeholder("例如：fix: 修复任务名称为空的问题"));
        let review_message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 3)
                .placeholder("填写提交说明…")
        });
        let sidebar_search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索"));
        cx.subscribe_in(&sidebar_search, window, |_, _, _: &InputEvent, _, cx| {
            cx.notify();
        })
        .detach();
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
        let ui_state = UiState::load(&dir);
        let last_editor = ui_state.last_editor;
        let store = Store::open(dir.clone());
        let queues = store
            .as_ref()
            .map_err(|e| format!("{e:#}"))
            .and_then(|store| store.open_message_queues().map_err(|e| format!("{e:#}")));
        let reply_timing_dir = store.as_ref().ok().map(Store::reply_timing_dir);
        let mut chats = Chats::new(
            settings.general.send_key,
            queues,
            reply_timing_dir,
            dir.join("attachments"),
            window,
            cx,
        );
        chats.load_persisted_drafts(&ui_state.drafts);
        cx.observe_window_appearance(window, |s, w, cx| {
            if s.settings.appearance.theme == ThemeChoice::System {
                s.settings.appearance.apply(w, cx);
            }
        })
        .detach();
        cx.observe_window_bounds(window, |s, w, cx| {
            let next = SavedWindowBounds::from_gpui(w.window_bounds(), s.ui_state.window_bounds);
            if next != s.ui_state.window_bounds {
                s.ui_state.window_bounds = next;
                s.schedule_ui_state_save(cx);
            }
        })
        .detach();
        let weak_close = cx.weak_entity();
        window.on_window_should_close(cx, move |w, cx| {
            let _ = weak_close.update(cx, |s, cx| {
                s.flush_ui_state_on_close(w, cx);
            });
            true
        });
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
            notices: notices::NoticeCenter::default(),
            last_notice_seq: 0,
            focus,
            chats,
            bot_editor: BotEditor::new(window, cx),
            memory_panel: MemoryPanelState::new(window, cx),
            last_editor,
            ui_state_dir: dir.clone(),
            ui_state,
            ui_state_save_task: None,
            projects_hydrated: false,
            context_menu: None,
            settings,
            path,
            workspace_name,
            checkout: Checkout::Project,
            worktree_choices: None,
            worktree_lookup: None,
            message,
            review_message,
            sidebar_search,
            draft_slug: None,
            right_anim_seq: 0,
            diff_modal_open: false,
            image_preview: None,
            review_fetch_last: Default::default(),
            review_fetching: None,
            panels: SidePanels::default(),
            inactive_panels: Default::default(),
            picker_focus: cx.focus_handle(),
            session_tab_scroll: ScrollHandle::new(),
            session_tab_reveal: SessionTabReveal::default(),
            session_list_tab: SessionListTab::Open,
            left_sidebar_open: true,
            left_sidebar_scroll: ScrollHandle::new(),
            conversation_scroll: ScrollHandle::new(),
            reveal_conversation: None,
            left_resize_focus: cx.focus_handle().tab_stop(true),
            sidebar_resize: None,
            form: None,
            agent: Agent::AntigravityChat,
            expanded_projects: HashSet::new(),
            expanded_bots: HashSet::new(),
            expanded_workspace_groups: std::collections::HashMap::new(),
            pressed_sidebar_row: None,
            diff_preview: None,
            diff_cache: std::collections::HashMap::new(),
            review_selected: HashSet::new(),
            review_last_checked: None,
            review_collapsed: HashSet::new(),
            review_ai_task: None,
            review_ai_generating: false,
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
                            let cleared_pending =
                                matches!(s.pending_command, Some(PendingCommand::GitRefresh));
                            if cleared_pending {
                                s.pending_command = None;
                            }
                            s.diff_cache.clear();
                            if let Some(file) = &view.file {
                                s.diff_cache.insert(file.clone(), view.patch.clone());
                            }
                            s.diff_loading = false;
                            let changed = s.view.is_git != view.is_git
                                || s.view.branch != view.branch
                                || s.view.sync != view.sync
                                || s.view.branches != view.branches
                                || s.view.commits != view.commits
                                || s.view.head != view.head
                                || s.view.files != view.files
                                || s.view.file_stats != view.file_stats
                                || s.view.file != view.file
                                || s.view.patch != view.patch
                                || s.view.git_error != view.git_error;
                            if changed {
                                s.view.is_git = view.is_git;
                                s.view.branch = view.branch;
                                s.view.sync = view.sync;
                                s.view.branches = view.branches;
                                s.view.commits = view.commits;
                                s.view.head = view.head;
                                s.view.files = view.files;
                                s.view.file_stats = view.file_stats;
                                s.set_patch(view.file, view.patch, cx);
                                s.view.git_error = view.git_error;
                            }
                            if changed || cleared_pending {
                                s.finish_failed_cli_creation(cx);
                                cx.notify();
                            }
                            return;
                        }
                        s.pending_command = None;
                        s.error = error.clone();
                        if let Some(err) = &error {
                            s.push_notice(notices::NoticeLevel::Error, err.clone(), cx);
                        }
                        if let Command::RunGlobalBot(_, _, slug, _)
                        | Command::CreateSession(_, slug, ..)
                        | Command::ForkSession(_, slug, ..)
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
                                    if s.form != Some(Form::Commit) || s.draft_slug.as_ref() != Some(slug) {
                                        let draft = s.review_message.read(cx).value().to_string();
                                        s.message.update(cx, |i, cx| i.set_value(draft, w, cx));
                                    }
                                    s.form = Some(Form::Commit);
                                    s.draft_slug = Some(slug.clone());
                                    if !s.settings.open {
                                        s.message.focus_handle(cx).focus(w, cx);
                                    }
                                }
                                Command::Commit(..) => {
                                    s.close_form(w, cx);
                                    s.draft_slug = None;
                                    s.review_message.update(cx, |i, cx| i.set_value("", w, cx));
                                }
                                Command::Archive(..) | Command::Delete(_) if s.pending_cli.is_none() => {
                                    s.close_form(w, cx);
                                    s.draft_slug = None;
                                }
                                Command::NewWorkspace(..)
                                | Command::EditWorkspace(..)
                                | Command::DeleteWorkspace(..)
                                | Command::NewSession(..)
                                | Command::RunGlobalBot(_, _, _, true)
                                | Command::CreateSession(_, _, _, _, true)
                                | Command::ForkSession(..)
                                | Command::Add(..) => {
                                    s.close_form(w, cx);
                                    s.worktree_lookup = None;
                                }
                                Command::RenameSession(id, _) if matches!(&s.form, Some(Form::RenameSession(slug, _)) if id == slug) => {
                                    s.close_form(w, cx);
                                }
                                Command::CheckoutBranch(id, _, true) if matches!(&s.form, Some(Form::NewBranch(wid)) if id == wid) => {
                                    s.close_form(w, cx);
                                }
                                Command::Discard(id, _) | Command::DiscardBatch(id, _) if matches!(&s.form, Some(Form::DiscardFiles(wid, _)) if id == wid) => {
                                    s.close_form(w, cx);
                                }
                                Command::SelectWorkspace(..) | Command::SelectSession(..) => {
                                    s.form = None
                                }
                                Command::SaveGlobalBot(_) if s.pending_cli.is_none() => {
                                    s.form = Some(Form::Bots);
                                    s.focus.focus(w, cx);
                                }
                                Command::DeleteGlobalBot(id) => {
                                    crate::memory::MemoryStore::new(&s.ui_state_dir)
                                        .delete_scope_files(&crate::memory::MemoryScope::Bot(*id));
                                    if s.pending_cli.is_none() {
                                        s.form = Some(Form::Bots);
                                        s.focus.focus(w, cx);
                                    }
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
                                s.panels.review_draft = s.review_message.read(cx).value().to_string();
                                s.inactive_panels
                                    .insert(dir.clone(), std::mem::take(&mut s.panels));
                            }
                            s.panels = view
                                .work_dir
                                .as_ref()
                                .and_then(|dir| s.inactive_panels.remove(dir))
                                .unwrap_or_default();
                            let draft = std::mem::take(&mut s.panels.review_draft);
                            s.review_message.update(cx, |input, cx| input.set_value(draft, w, cx));
                            s.draft_slug = None;
                            s.review_selected.clear();
                            s.review_last_checked = None;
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
                        if error.is_none() {
                            match &cmd {
                                Command::Archive(slug, true)
                                | Command::Delete(slug)
                                | Command::ConfigureSession(slug, ..)
                                | Command::AssignSessionBot(slug, ..) => {
                                    s.chats.archive(slug);
                                }
                                Command::ArchiveSessions(slugs, true)
                                | Command::DeleteSessions(slugs) => {
                                    for slug in slugs {
                                        s.chats.archive(slug);
                                    }
                                }
                                _ => {}
                            }
                            let deleted_sessions: Vec<&str> = match &cmd {
                                Command::Delete(slug) => vec![slug.as_str()],
                                Command::DeleteSessions(slugs) => {
                                    slugs.iter().map(String::as_str).collect()
                                }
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
                        let valid_slugs: HashSet<&str> = view
                            .library
                            .sessions()
                            .map(|session| session.slug.as_str())
                            .collect();
                        let had_stale_drafts = s
                            .ui_state
                            .drafts
                            .keys()
                            .any(|slug| !valid_slugs.contains(slug.as_str()));
                        if had_stale_drafts {
                            s.ui_state
                                .drafts
                                .retain(|slug, _| valid_slugs.contains(slug.as_str()));
                        }
                        s.set_patch(view.file.clone(), view.patch.clone(), cx);
                        let mut expanded_changed = false;
                        if !s.projects_hydrated {
                            s.projects_hydrated = true;
                            if error.is_none() && let Err(err) = crate::updater::acknowledge_update_startup() {
                                s.push_notice(notices::NoticeLevel::Error, format!("{err:#}"), cx);
                            }
                            if !s.ui_state.expanded_projects.is_empty() {
                                for (idx, project) in view.library.projects.iter().enumerate() {
                                    if !project.scratch
                                        && s.ui_state.expanded_projects.contains(&project.dir)
                                    {
                                        s.expanded_projects.insert(idx);
                                    }
                                }
                            } else if let Some(project) = view.library.selected
                                && view.library.project().is_some_and(|p| !p.scratch)
                            {
                                s.expanded_projects.insert(project);
                                expanded_changed = true;
                            }
                        } else if let Some(project) = view.library.selected
                            && view.library.project().is_some_and(|p| !p.scratch)
                            && (s.view.library.selected != Some(project)
                                || matches!(
                                    cmd,
                                    Command::Add(..)
                                        | Command::NewWorkspace(..)
                                        | Command::RunGlobalBot(_, _, _, true)
                                        | Command::CreateSession(_, _, _, _, true)
                                        | Command::ForkSession(..)
                                        | Command::SelectWorkspace(..)
                                        | Command::Archive(_, false)
                                ))
                            && s.expanded_projects.insert(project)
                        {
                            expanded_changed = true;
                        }
                        let work_dir_changed = s.view.work_dir != view.work_dir;
                        let notice_to_push = (view.notice_seq != s.last_notice_seq)
                            .then(|| {
                                s.last_notice_seq = view.notice_seq;
                                view.notice.clone()
                            })
                            .filter(|msg| !msg.trim().is_empty());
                        s.view = view;
                        if let Some(notice) = notice_to_push {
                            s.push_notice(notices::NoticeLevel::Success, notice, cx);
                        }
                        if expanded_changed {
                            s.sync_expanded_projects_state();
                        }
                        if expanded_changed || had_stale_drafts {
                            s.save_ui_state_now();
                        }
                        if work_dir_changed || s.view.file.is_none() {
                            s.set_diff_modal_open(false, cx);
                        }
                        if work_dir_changed {
                            s.review_ai_task = None;
                            s.review_ai_generating = false;
                        }
                        s.review_selected.retain(|item| s.view.files.contains(item));
                        if !s
                            .review_last_checked
                            .as_ref()
                            .is_some_and(|item| s.view.files.contains(item))
                        {
                            s.review_last_checked = None;
                        }
                        if matches!(cmd, Command::Refresh | Command::SelectWorkspace(..)) {
                            s.chats.invalidate_file_index();
                        }
                        let defer_open = error.is_none()
                            && s.pending_cli
                                .as_ref()
                                .is_some_and(cli_commands::Pending::defers_open);
                        if error.is_none()
                            && !defer_open
                            && let Command::RunGlobalBot(_, _, slug, _)
                            | Command::CreateSession(_, slug, ..)
                            | Command::ForkSession(_, slug, ..) = &cmd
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
                                        | Command::AssignSessionBot(..)
                                ))
                            && let Some(task) = acp_chat::task(&s.view)
                            && s.view.work_dir.is_some()
                        {
                            let slug = task.slug.clone();
                            s.chat_action(ChatAction::Open(slug), w, cx);
                            if matches!(
                                cmd,
                                Command::NewSession(..)
                                    | Command::ConfigureSession(..)
                                    | Command::AssignSessionBot(..)
                                    | Command::RunGlobalBot(_, _, _, true)
                            ) && !s.settings.open
                                && s.form.is_none()
                            {
                                s.chats.input.focus_handle(cx).focus(w, cx);
                            }
                        }
                        if refresh_git {
                            s.run_silent(Command::RefreshGit);
                            if s.panels.open && s.active_side_tab() == Some(SideTab::Review) {
                                s.maybe_auto_fetch_git(false, cx);
                            }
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
                        s.finish_failed_cli_creation(cx);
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
        this.start_auto_update_check(cx);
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
            let pending = if matches!(cmd, Command::RefreshGit) {
                PendingCommand::GitRefresh
            } else if matches!(
                cmd,
                Command::SelectWorkspace(..)
                    | Command::SelectSession(..)
                    | Command::CloseSession(..)
                    | Command::CloseSessionAvoid(..)
                    | Command::CloseSessionsAvoid(..)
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
        matches!(
            self.pending_command,
            Some(PendingCommand::Operation | PendingCommand::GitRefresh)
        )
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

    fn close_form(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        if !self.settings.open {
            self.focus.focus(w, cx);
        }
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
                    Some(Form::BotEditor(bot)) => {
                        self.begin_bot_editor(*bot, w, cx);
                        return;
                    }
                    Some(Form::Memory { .. }) => {
                        self.memory_panel.reset(w, cx);
                        self.memory_panel.add_input.focus_handle(cx).focus(w, cx);
                        cx.notify();
                        return;
                    }
                    Some(Form::RenameSession(_, current)) => {
                        let current = current.clone();
                        self.workspace_name
                            .update(cx, |i, cx| i.set_value(current, w, cx));
                        self.workspace_name.focus_handle(cx).focus(w, cx);
                        cx.notify();
                        return;
                    }
                    Some(Form::NewBranch(_)) => {
                        self.workspace_name
                            .update(cx, |i, cx| i.set_value("", w, cx));
                        self.workspace_name.focus_handle(cx).focus(w, cx);
                        cx.notify();
                        return;
                    }
                    _ => {}
                }
                if matches!(
                    self.form,
                    Some(
                        Form::Delete(..)
                            | Form::DeleteWorkspace(_)
                            | Form::DiscardFiles(..)
                            | Form::AllArchives
                            | Form::Bots
                            | Form::DeleteBot(_)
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
                    Some(Form::Commit) => {
                        let draft = self.message.read(cx).value().to_string();
                        self.review_message
                            .update(cx, |input, cx| input.set_value(draft, w, cx));
                        self.draft_slug = None;
                        None
                    }
                    Some(Form::BotEditor(_) | Form::DeleteBot(_)) => {
                        self.error = None;
                        Some(Form::Bots)
                    }
                    Some(Form::Memory { return_to, .. }) => {
                        self.error = None;
                        return_to.map(|form| *form)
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
                Some(Form::RenameSession(slug, _)) => {
                    let name = self.workspace_name.read(cx).value().to_string();
                    if name.trim().is_empty() {
                        self.error = Some("请输入会话名称".into());
                        self.workspace_name.focus_handle(cx).focus(w, cx);
                    } else {
                        self.run(Command::RenameSession(slug, name), cx);
                    }
                }
                Some(Form::NewBranch(wid)) => {
                    let branch = self.workspace_name.read(cx).value().to_string();
                    if branch.trim().is_empty() {
                        self.error = Some("请输入新分支名称".into());
                        self.workspace_name.focus_handle(cx).focus(w, cx);
                    } else {
                        self.run(Command::CheckoutBranch(wid, branch, true), cx);
                    }
                }
                Some(Form::DiscardFiles(wid, files)) => {
                    if files.len() == 1 {
                        self.run(Command::Discard(wid, files.into_iter().next().unwrap()), cx);
                    } else {
                        self.run(Command::DiscardBatch(wid, files), cx);
                    }
                }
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
                Some(Form::BotEditor(id)) => self.save_bot(id, cx),
                Some(Form::DeleteBot(id)) => self.run(Command::DeleteGlobalBot(id), cx),
                Some(Form::Project) => {
                    let path = self.path.read(cx).value();
                    if path.trim().is_empty() {
                        self.error = Some("请选择项目目录".into());
                    } else {
                        self.run(Command::Add(PathBuf::from(path.trim())), cx);
                    }
                }
                None | Some(Form::AllArchives | Form::Bots | Form::Memory { .. }) => {}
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
                let unread = self.chats.unread_slugs();
                self.run(Command::CloseSessionAvoid(slug, unread), cx);
                return;
            }
            Click::CloseSessions(slugs, prefer_keep) => {
                cx.stop_propagation();
                if slugs.is_empty() {
                    return;
                }
                let mut unread = self.chats.unread_slugs();
                if let Some(keep) = prefer_keep.as_deref() {
                    unread.remove(keep);
                }
                self.run(Command::CloseSessionsAvoid(slugs, unread), cx);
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
                self.run(Command::ConfigureSession(slug, agent), cx);
            }
            Click::AssignSessionBot(slug, bot_id) => {
                if self.pending_command.is_some() || self.tx.is_none() {
                    return;
                }
                if let Some(id) = bot_id {
                    let Some(bot) = self.view.library.global_bot(id) else {
                        return;
                    };
                    if !self.settings.can_use_provider(bot.agent) {
                        return;
                    }
                }
                if !self
                    .view
                    .library
                    .session()
                    .is_some_and(|t| t.slug == slug && t.draft && t.bot_id != bot_id)
                {
                    return;
                }
                self.run(Command::AssignSessionBot(slug, bot_id), cx);
            }
            Click::OpenBot(id) => self.open_or_start_bot_chat(id, w, cx),
            Click::NewBotTopic(id) => self.start_bot_chat(id, cx),
            Click::StartBotInWorkspace(id, ws) => self.start_bot_chat_in_workspace(id, ws, cx),
            Click::ToggleBotTopics(id) => {
                if !self.expanded_bots.remove(&id) {
                    self.expanded_bots.insert(id);
                }
            }
            Click::Memory(action) => self.handle_memory_action(action, w, cx),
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
            Click::ToggleTheme => {
                let mut appearance = self.settings.appearance.clone();
                appearance.theme = if cx.theme().is_dark() {
                    ThemeChoice::Light
                } else {
                    ThemeChoice::Dark
                };
                self.settings.update(appearance, w, cx);
                return;
            }
            Click::ToggleDiffModal => {
                let next = self.view.file.is_some() && !self.diff_modal_open;
                self.set_diff_modal_open(next, cx);
            }
            Click::OpenImagePreview(preview) => {
                if !preview.items.is_empty() {
                    self.image_preview = Some(preview);
                    cx.notify();
                }
            }
            Click::StepImagePreview(delta) => {
                if let Some(preview) = &mut self.image_preview
                    && preview.items.len() > 1
                {
                    let len = preview.items.len() as isize;
                    preview.index = (preview.index as isize + delta).rem_euclid(len) as usize;
                    cx.notify();
                }
            }
            Click::CloseImagePreview => {
                if self.image_preview.take().is_some() {
                    cx.notify();
                }
            }
            Click::ClearSearch => {
                self.sidebar_search
                    .update(cx, |input, cx| input.set_value("", w, cx));
            }
            Click::ToggleWorkspaceStatus(workspace_id, group) => {
                if self.expanded_workspace_groups.get(&workspace_id) == Some(&group) {
                    self.expanded_workspace_groups.remove(&workspace_id);
                } else {
                    self.expanded_workspace_groups.insert(workspace_id, group);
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
                self.sync_expanded_projects_state();
                self.save_ui_state_now();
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
                        let _ = this.update(cx, |s, cx| {
                            if s.right_anim_seq == seq
                                && s.panels.open
                                && s.active_side_tab() == Some(SideTab::Review)
                            {
                                s.run_silent(Command::RefreshGit);
                                s.maybe_auto_fetch_git(false, cx);
                            }
                        });
                    })
                    .detach();
                } else {
                    self.run_silent(Command::RefreshGit);
                    self.maybe_auto_fetch_git(false, cx);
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

    pub(super) fn maybe_auto_fetch_git(&mut self, force: bool, cx: &mut Context<Self>) {
        const AUTO_FETCH_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);
        let Some(dir) = self.view.work_dir.clone().filter(|_| self.view.is_git) else {
            return;
        };
        if self.review_fetching.as_ref() == Some(&dir) {
            return;
        }
        let now = std::time::Instant::now();
        if !force
            && self
                .review_fetch_last
                .get(&dir)
                .is_some_and(|last| now.duration_since(*last) < AUTO_FETCH_COOLDOWN)
        {
            return;
        }
        self.review_fetch_last.insert(dir.clone(), now);
        self.review_fetching = Some(dir.clone());
        cx.notify();
        let bg_dir = dir.clone();
        let bg = cx.background_executor().spawn(async move {
            let _ = crate::git::fetch(&bg_dir);
            crate::git::sync_status(&bg_dir)
        });
        cx.spawn(async move |this, cx| {
            let sync = bg.await;
            let _ = this.update(cx, |s, cx| {
                if s.review_fetching.as_ref() == Some(&dir) {
                    s.review_fetching = None;
                }
                if s.view.work_dir.as_ref() == Some(&dir) && s.view.is_git {
                    s.view.sync = sync;
                }
                cx.notify();
            });
        })
        .detach();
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
        if self.form == Some(Form::AllArchives) {
            return self.archived_sessions(cx);
        }
        if self.form == Some(Form::Bots) {
            return self.bot_list(cx);
        }
        if let Some(Form::BotEditor(bot)) = &self.form {
            return self.bot_form(*bot, cx);
        }
        if let Some(Form::Memory { scope, .. }) = &self.form {
            return self.memory_panel(scope, cx);
        }
        let deletion = match &self.form {
            Some(Form::Delete(_, name)) => Some((
                format!("删除「{name}」？"),
                "删除会话记录并结束关联的进程。工作树、Git 分支和已写入的文件会保留。",
                "确认删除",
            )),
            Some(Form::DeleteWorkspace(id)) => self.view.library.workspace_index(id).map(|(p, w)| {
                let workspace = &self.view.library.projects[p].workspaces[w];
                let detail = if workspace.sessions.is_empty() {
                    "项目文件、Git 工作树、项目记忆与全局 Bot 均会保留。"
                } else {
                    "此工作区的会话和待发消息将一并删除，运行中的会话会结束。项目文件、Git 工作树、项目记忆与全局 Bot 均会保留。"
                };
                (format!("删除工作区「{}」？", workspace.name), detail, "确认删除")
            }),
            Some(Form::DeleteBot(id)) => self.view.library.global_bot(*id).map(|bot| {
                (
                    format!("删除 Bot「{}」？", bot.name),
                    "删除 Bot 配置并清理其专属对话记忆。全局记忆、项目记忆与已运行的会话均会保留。",
                    "确认删除",
                )
            }),
            Some(Form::DiscardFiles(_, files)) if files.len() == 1 => {
                let file = &files[0];
                Some((
                    format!("丢弃「{}」的未暂存改动？", file.path),
                    if file.area == Area::Untracked {
                        "该文件尚未跟踪，丢弃后将直接从磁盘删除且无法恢复。"
                    } else {
                        "将使用 Git 恢复该文件到上次暂存/提交的版本，本地未暂存修改将丢失。"
                    },
                    "确认丢弃",
                ))
            }
            _ => None,
        };
        if let Some((title, detail, confirm_label)) = deletion {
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
                            self.action("confirm-delete", confirm_label, Click::Save, cx)
                                .danger(),
                        ),
                );
        }
        if let Some(Form::DiscardFiles(_, files)) = &self.form
            && files.len() > 1
        {
            let untracked_count = files.iter().filter(|f| f.area == Area::Untracked).count();
            let detail = if untracked_count > 0 {
                format!(
                    "将丢弃选中的 {} 个文件（其中 {} 个未跟踪文件将从磁盘直接删除），此操作无法恢复。",
                    files.len(),
                    untracked_count
                )
            } else {
                format!(
                    "将使用 Git 恢复选中的 {} 个文件到上次暂存/提交的版本，本地未暂存修改将丢失。",
                    files.len()
                )
            };
            return col()
                .gap_3()
                .p_4()
                .rounded_lg()
                .bg(Surfaces::new(cx).card)
                .border_1()
                .border_color(cx.theme().border)
                .child(heading(format!("批量丢弃 {} 个文件的改动？", files.len())))
                .child(hint(detail, cx))
                .child(
                    scroll_edges::VerticalScroll::new(
                        col()
                            .id("discard-batch-files")
                            .gap_0p5()
                            .children(files.iter().map(|file| {
                                hint(format!("{} · {}", file.area.title(), file.path), cx)
                            })),
                    )
                    .scrollbar()
                    .max_h(px(160.)),
                )
                .child(
                    row()
                        .gap_2()
                        .child(self.button(
                            "cancel-discard-batch",
                            "取消",
                            Click::Cancel,
                            self.is_processing(),
                            cx,
                        ))
                        .child(
                            self.action("confirm-discard-batch", "确认批量丢弃", Click::Save, cx)
                                .danger(),
                        ),
                );
        }
        if let Some(Form::RenameSession(_, _)) = &self.form {
            return col()
                .gap_4()
                .p_5()
                .rounded_lg()
                .bg(Surfaces::new(cx).card)
                .border_1()
                .border_color(cx.theme().border)
                .child(heading("重命名会话"))
                .child(
                    col().gap_1p5().child(hint("会话名称", cx)).child(
                        Input::new(&self.workspace_name)
                            .h(px(ACTION_HEIGHT))
                            .aria_label("会话名称")
                            .disabled(self.is_processing()),
                    ),
                )
                .child(
                    row()
                        .justify_end()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .pt_3()
                        .gap_2()
                        .child(self.action("save-rename-session", "保存", Click::Save, cx))
                        .child(self.button(
                            "cancel-rename-session",
                            "取消",
                            Click::Cancel,
                            self.is_processing(),
                            cx,
                        )),
                );
        }
        if let Some(Form::NewBranch(_)) = &self.form {
            return col()
                .gap_4()
                .p_5()
                .rounded_lg()
                .bg(Surfaces::new(cx).card)
                .border_1()
                .border_color(cx.theme().border)
                .child(heading("新建 Git 分支"))
                .child(
                    col()
                        .gap_1p5()
                        .child(hint(
                            format!("基于当前分支 {} 创建并切换", self.view.branch),
                            cx,
                        ))
                        .child(
                            Input::new(&self.workspace_name)
                                .h(px(ACTION_HEIGHT))
                                .aria_label("新分支名称")
                                .disabled(self.is_processing()),
                        ),
                )
                .child(
                    row()
                        .justify_end()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .pt_3()
                        .gap_2()
                        .child(self.action("save-new-branch", "创建并切换", Click::Save, cx))
                        .child(self.button(
                            "cancel-new-branch",
                            "取消",
                            Click::Cancel,
                            self.is_processing(),
                            cx,
                        )),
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
                            "{} · {} · 暂存树 {} · 已暂存 {} 个文件",
                            r.branch.trim_start_matches("refs/heads/"),
                            if r.head.bytes().all(|b| b == b'0') {
                                "首次提交".to_owned()
                            } else {
                                format!("基于 {}", &r.head[..8])
                            },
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
                .child(
                    row()
                        .justify_between()
                        .gap_2()
                        .child(hint("提交说明", cx))
                        .child(self.ai_commit_button("commit-ai-generate", cx)),
                )
                .child(
                    Input::new(&self.message)
                        .aria_label("提交说明")
                        .disabled(self.is_processing() || self.review_ai_generating),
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
const OPENCODE_ICON_SVG: &[u8] = include_bytes!("../assets/icons/opencode.svg");
const CODEBUDDY_ICON_SVG: &[u8] = include_bytes!("../assets/icons/codebuddy.svg");
const VSCODE_ICON_SVG: &[u8] = include_bytes!("../assets/icons/vscode.svg");
const ZED_ICON_SVG: &[u8] = include_bytes!("../assets/icons/zed.svg");
const CURSOR_ICON_SVG: &[u8] = include_bytes!("../assets/icons/cursor.svg");
const WINDSURF_ICON_SVG: &[u8] = include_bytes!("../assets/icons/windsurf.svg");
const INTELLIJ_ICON_SVG: &[u8] = include_bytes!("../assets/icons/intellij.svg");
const PYCHARM_ICON_SVG: &[u8] = include_bytes!("../assets/icons/pycharm.svg");

fn agent_icon(agent: Agent, cx: &App) -> Icon {
    let svg = match agent {
        Agent::CodexChat => CODEX_ICON_SVG,
        Agent::AntigravityChat => ANTIGRAVITY_ICON_SVG,
        Agent::OpenCodeChat => OPENCODE_ICON_SVG,
        Agent::CodeBuddyChat => CODEBUDDY_ICON_SVG,
    };
    Icon::empty().data(svg).text_color(cx.theme().ring)
}

fn editor_icon(kind: crate::editors::EditorKind) -> Icon {
    let svg = match kind {
        crate::editors::EditorKind::VsCode => VSCODE_ICON_SVG,
        crate::editors::EditorKind::Zed => ZED_ICON_SVG,
        crate::editors::EditorKind::Cursor => CURSOR_ICON_SVG,
        crate::editors::EditorKind::Windsurf => WINDSURF_ICON_SVG,
        crate::editors::EditorKind::IntelliJ => INTELLIJ_ICON_SVG,
        crate::editors::EditorKind::PyCharm => PYCHARM_ICON_SVG,
    };
    Icon::empty().data(svg)
}
const BRAND_SLASH_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 100 100"><path d="M 69 24 L 36 77" fill="none" stroke="currentColor" stroke-width="13.5" stroke-linecap="round"/></svg>"#;
const BRAND_DOT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 100 100"><circle cx="33" cy="35" r="9.2" fill="currentColor"/></svg>"#;

fn brand_logo(cx: &App) -> Div {
    div()
        .relative()
        .flex_shrink_0()
        .size(px(30.))
        .rounded(px(9.))
        .bg(linear_gradient(
            145.,
            linear_color_stop(rgb(0x343852), 0.0),
            linear_color_stop(rgb(0x0e1020), 1.0),
        ))
        .border_1()
        .border_color(rgba(0xffffff2e))
        .child(
            div().absolute().inset_0().child(
                Icon::empty()
                    .data(BRAND_SLASH_SVG)
                    .with_size(px(30.))
                    .text_color(rgb(0xf3f4ff)),
            ),
        )
        .child(
            div().absolute().inset_0().child(
                Icon::empty()
                    .data(BRAND_DOT_SVG)
                    .with_size(px(30.))
                    .text_color(cx.theme().ring),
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
        cx.theme().ring.blend(gpui::white().opacity(0.45))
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

struct TitleBarMoveState {
    should_move: bool,
}

impl Render for TitleBarMoveState {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(IntoElement)]
struct AppTitleBar {
    children: Vec<AnyElement>,
    controls_divider: bool,
}

impl AppTitleBar {
    fn new() -> Self {
        Self {
            children: Vec::new(),
            controls_divider: false,
        }
    }

    fn controls_divider(mut self, show: bool) -> Self {
        self.controls_divider = show;
        self
    }

    fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

const WINDOW_MINIMIZE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12h14"/></svg>"#;
const WINDOW_MAXIMIZE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="5" y="5" width="14" height="14" rx="2.5"/></svg>"#;
const WINDOW_RESTORE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="4.5" y="7.5" width="11.5" height="11.5" rx="2"/><path d="M8.5 7.5V6a2 2 0 0 1 2-2h7a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H16"/></svg>"#;
const WINDOW_CLOSE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5.5 5.5 18.5 18.5"/><path d="M18.5 5.5 5.5 18.5"/></svg>"#;

#[derive(Clone, Copy)]
enum WindowControlKind {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl WindowControlKind {
    fn id(self) -> &'static str {
        match self {
            Self::Minimize => "window-minimize",
            Self::Maximize => "window-maximize",
            Self::Restore => "window-restore",
            Self::Close => "window-close",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Minimize => "最小化",
            Self::Maximize => "最大化",
            Self::Restore => "还原",
            Self::Close => "关闭",
        }
    }

    fn icon_svg(self) -> &'static [u8] {
        match self {
            Self::Minimize => WINDOW_MINIMIZE_SVG,
            Self::Maximize => WINDOW_MAXIMIZE_SVG,
            Self::Restore => WINDOW_RESTORE_SVG,
            Self::Close => WINDOW_CLOSE_SVG,
        }
    }

    fn area(self) -> WindowControlArea {
        match self {
            Self::Minimize => WindowControlArea::Min,
            Self::Maximize | Self::Restore => WindowControlArea::Max,
            Self::Close => WindowControlArea::Close,
        }
    }

    fn render_button(self, cx: &App) -> Stateful<Div> {
        let is_windows = cfg!(target_os = "windows");
        let is_linux = cfg!(target_os = "linux");
        let is_close = matches!(self, Self::Close);
        let theme = cx.theme();
        let hover_bg = if is_close {
            theme.danger
        } else {
            theme.secondary_hover
        };
        let active_bg = if is_close {
            theme.danger_active
        } else {
            theme.secondary_active
        };
        let hover_fg = if is_close {
            theme.danger_foreground
        } else {
            theme.foreground
        };
        div()
            .id(self.id())
            .role(Role::Button)
            .aria_label(self.label())
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(32.))
            .rounded(px(9.))
            .cursor_pointer()
            .text_color(theme.foreground)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .active(move |s| s.bg(active_bg).text_color(hover_fg))
            .when(is_windows, |this| this.window_control_area(self.area()))
            .when(is_linux, |this| {
                this.on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    match self {
                        Self::Minimize => window.minimize_window(),
                        Self::Maximize | Self::Restore => window.zoom_window(),
                        Self::Close => window.remove_window(),
                    }
                })
            })
            .child(Icon::empty().data(self.icon_svg()).with_size(px(16.)))
    }
}

impl RenderOnce for AppTitleBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let is_client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        let is_web = cfg!(target_family = "wasm");
        let is_linux = cfg!(target_os = "linux");
        let is_macos = cfg!(target_os = "macos");
        let show_controls = !is_macos && !is_web && (!is_linux || is_client_decorated);
        let state = window.use_state(cx, |_, _| TitleBarMoveState { should_move: false });
        let supported = window.window_controls();
        let line = cx.theme().border;

        div().flex_shrink_0().child(
            div()
                .id("title-bar")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(52.))
                .pl(if is_macos {
                    px(80.)
                } else {
                    px(PANEL_GAP + 4.)
                })
                .pr(px(PANEL_GAP + 2.))
                .bg(transparent_black())
                .when(is_linux, |this| {
                    this.on_double_click(|_, window, _| window.zoom_window())
                })
                .when(is_macos, |this| {
                    this.on_double_click(|_, window, _| window.titlebar_double_click())
                })
                .on_mouse_down_out(window.listener_for(&state, |state, _, _, _| {
                    state.should_move = false;
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    window.listener_for(&state, |state, _, _, _| {
                        state.should_move = true;
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    window.listener_for(&state, |state, _, _, _| {
                        state.should_move = false;
                    }),
                )
                .on_mouse_move(window.listener_for(&state, |state, _, window, _| {
                    if state.should_move {
                        state.should_move = false;
                        window.start_window_move();
                    }
                }))
                .child(
                    row()
                        .id("bar")
                        .h_full()
                        .justify_between()
                        .flex_shrink_0()
                        .flex_1()
                        .min_w_0()
                        .when(!is_web, |this| {
                            this.window_control_area(WindowControlArea::Drag)
                                .when(window.is_fullscreen(), |this| this.pl_3())
                                .when(is_linux && is_client_decorated, |this| {
                                    this.child(
                                        div()
                                            .top_0()
                                            .left_0()
                                            .absolute()
                                            .size_full()
                                            .h_full()
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                move |ev, window, _| {
                                                    window.show_window_menu(ev.position)
                                                },
                                            ),
                                    )
                                })
                        })
                        .children(self.children),
                )
                .when(show_controls, |this| {
                    this.child(
                        row()
                            .id("window-controls")
                            .occlude()
                            .flex_shrink_0()
                            .gap_1p5()
                            .when(self.controls_divider, |r| {
                                r.child(div().w(px(1.)).h(px(18.)).mx_0p5().bg(line))
                            })
                            .when(supported.minimize, |r| {
                                r.child(WindowControlKind::Minimize.render_button(cx))
                            })
                            .when(supported.maximize, |r| {
                                r.child(
                                    if window.is_maximized() {
                                        WindowControlKind::Restore
                                    } else {
                                        WindowControlKind::Maximize
                                    }
                                    .render_button(cx),
                                )
                            })
                            .child(WindowControlKind::Close.render_button(cx)),
                    )
                }),
        )
    }
}

fn window_title_bar(title_bar: AppTitleBar) -> Div {
    div()
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            GlobalState::suppress_text_selection(cx);
        })
        .child(title_bar)
}

impl Workspace {
    fn open_in_editor(&self, cx: &Context<Self>) -> impl IntoElement {
        let work_dir = self.view.work_dir.clone();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let primary = self
            .last_editor
            .and_then(|kind| {
                crate::editors::EDITORS
                    .iter()
                    .find(|editor| editor.kind == kind && editor.locate().is_some())
            })
            .or_else(|| {
                crate::editors::EDITORS
                    .iter()
                    .find(|editor| editor.locate().is_some())
            });
        let pill_label = match primary {
            Some(editor) => format!("在 {} 中打开", editor.name),
            None => "在编辑器中打开".into(),
        };
        let trigger_icon = match primary {
            Some(editor) => editor_icon(editor.kind).with_size(px(15.)),
            None => Icon::new(gpui::assets::IconName::CodeXml).with_size(px(15.)),
        };
        let weak = cx.weak_entity();
        Button::new("open-in-editor")
            .ghost()
            .h(px(32.))
            .px(px(9.))
            .rounded(px(10.))
            .bg(surfaces.top_pill)
            .border_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .gap(px(5.))
                    .text_sm()
                    .text_color(surfaces.soft)
                    .child(trigger_icon)
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .with_size(px(12.))
                            .text_color(surfaces.sub),
                    ),
            )
            .disabled(work_dir.is_none())
            .tooltip(pill_label.clone())
            .accessibility_label(pill_label)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let Some(work_dir) = &work_dir else {
                    return menu;
                };
                for editor in crate::editors::EDITORS {
                    let Some(exe) = editor.locate() else { continue };
                    let kind = editor.kind;
                    let editor_name = editor.name;
                    let label = format!("在 {editor_name} 中打开");
                    let dir = work_dir.clone();
                    let weak = weak.clone();
                    let aria_label = label.clone();
                    let tip_label = label.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            let tip_label = tip_label.clone();
                            row()
                                .id(SharedString::from(format!(
                                    "open-in-editor-item-{editor_name}"
                                )))
                                .role(Role::Label)
                                .aria_label(aria_label.clone())
                                .aria_value(aria_label.clone())
                                .items_center()
                                .gap_1p5()
                                .whitespace_nowrap()
                                .tooltip(move |w, cx| Tooltip::new(tip_label.clone()).build(w, cx))
                                .child("在")
                                .child(editor_icon(kind).with_size(px(15.)))
                                .child("中打开")
                        })
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |workspace, cx| {
                                workspace.last_editor = Some(kind);
                                workspace.ui_state.last_editor = Some(kind);
                                workspace.save_ui_state_now();
                                cx.notify();
                            });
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
                        }),
                    );
                }
                if menu.is_empty() {
                    menu.label("没有可用的编辑器")
                } else {
                    menu
                }
            })
    }

    fn theme_toggle_button(&self, cx: &Context<Self>) -> Button {
        let dark = cx.theme().is_dark();
        Button::new("toggle-theme")
            .ghost()
            .size(px(32.))
            .rounded(px(9.))
            .icon(if dark {
                gpui::assets::IconName::Sun
            } else {
                gpui::assets::IconName::Moon
            })
            .accessibility_label("切换深浅主题")
            .tooltip(if dark {
                "切换浅色主题"
            } else {
                "切换深色主题"
            })
            .on_click(cx.listener(|s, _, w, cx| s.click(Click::ToggleTheme, w, cx)))
    }

    fn sidebar_toggle(&self, side: SidebarSide, cx: &Context<Self>) -> Button {
        let (id, label, icon, action) = match (side, self.left_sidebar_open, self.panels.open) {
            (SidebarSide::Left, true, _) => (
                "toggle-left-sidebar",
                "收起左侧栏",
                gpui::assets::IconName::PanelLeft,
                Click::ToggleLeftSidebar,
            ),
            (SidebarSide::Left, false, _) => (
                "toggle-left-sidebar",
                "展开左侧栏",
                gpui::assets::IconName::PanelLeft,
                Click::ToggleLeftSidebar,
            ),
            (SidebarSide::Right, _, true) => (
                "toggle-right-sidebar",
                "收起右侧栏",
                gpui::assets::IconName::PanelRight,
                Click::ToggleSidebar,
            ),
            (SidebarSide::Right, _, false) => (
                "toggle-right-sidebar",
                "展开右侧栏",
                gpui::assets::IconName::PanelRight,
                Click::ToggleSidebar,
            ),
        };
        Button::new(id)
            .ghost()
            .size(px(32.))
            .rounded(px(9.))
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

    fn title_bar(&self, brand_width: f32, cx: &Context<Self>) -> AppTitleBar {
        let v = &self.view;
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let p = v.library.project();
        let workspace = v.library.workspace();
        let project_workspace = p.filter(|p| !p.scratch).and(workspace);
        let standalone = p.filter(|p| p.scratch).and(workspace);
        let title = standalone
            .and_then(|w| w.session())
            .map(|session| session.name.clone())
            .or_else(|| workspace.map(|w| w.name.clone()))
            .or_else(|| p.map(|p| p.name()))
            .unwrap_or_else(|| "对话".into());
        let location = v.work_dir.as_deref().map_or(String::new(), |dir| {
            dunce::simplified(dir).display().to_string()
        });
        let branch_label = if !v.branch.is_empty() {
            &v.branch
        } else {
            "本地"
        };
        let branch_tip = if workspace.is_some_and(|w| w.worktree.is_some()) {
            format!("Worktree · {branch_label}\n{location}")
        } else {
            format!("{branch_label}\n{location}")
        };
        let branch_aria = SharedString::from(format!("当前分支 · {branch_label}"));
        AppTitleBar::new()
            .controls_divider(true)
            .child(
                row()
                    .flex_shrink_0()
                    .min_w(px(brand_width))
                    .justify_between()
                    .pl(px(8.))
                    .pr(px(SIDEBAR_HANDLE + 8.))
                    .gap_2p5()
                    .child(
                        row().flex_shrink_0().gap_2p5().child(brand_logo(cx)).child(
                            div()
                                .whitespace_nowrap()
                                .text_size(rems(1.125))
                                .font_weight(FontWeight::BOLD)
                                .child("yi-code"),
                        ),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .occlude()
                            .gap_0p5()
                            .child(self.sidebar_toggle(SidebarSide::Left, cx)),
                    ),
            )
            .child(
                row()
                    .pl_2()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .when_some(p.filter(|p| workspace.is_some() && !p.scratch), |d, p| {
                        d.child(
                            Icon::new(gpui::assets::IconName::FolderOpen)
                                .with_size(px(16.))
                                .text_color(surfaces.soft),
                        )
                        .child({
                            let name = p.name();
                            let tip = name.clone();
                            div()
                                .id("titlebar-project-name")
                                .occlude()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(surfaces.soft)
                                .max_w(px(160.))
                                .truncate()
                                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                .child(name)
                        })
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .with_size(px(13.))
                                .text_color(surfaces.sub),
                        )
                    })
                    .child(
                        Icon::new(if p.is_some_and(|p| p.scratch) {
                            gpui::assets::IconName::MessageSquare
                        } else if workspace.is_some_and(|w| w.worktree.is_some()) {
                            gpui::assets::IconName::GitBranch
                        } else {
                            gpui::assets::IconName::Layers
                        })
                        .with_size(px(16.))
                        .text_color(surfaces.soft),
                    )
                    .child({
                        let tip = title.clone();
                        heading(title)
                            .id("titlebar-workspace-title")
                            .occlude()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .max_w(px(200.))
                            .truncate()
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    })
                    .when(v.is_git && project_workspace.is_some(), |d| {
                        d.child(
                            row()
                                .id("workspace-branch")
                                .occlude()
                                .role(Role::Label)
                                .aria_label(branch_aria.clone())
                                .aria_value(branch_aria)
                                .ml_1()
                                .h(px(30.))
                                .px_2p5()
                                .gap_1p5()
                                .rounded(px(9.))
                                .bg(surfaces.top_pill)
                                .border_1()
                                .border_color(surfaces.line)
                                .text_sm()
                                .font_family(MONO)
                                .text_color(surfaces.soft)
                                .max_w(px(160.))
                                .tooltip(move |w, cx| Tooltip::new(branch_tip.clone()).build(w, cx))
                                .child(
                                    Icon::new(gpui::assets::IconName::GitBranch).with_size(px(14.)),
                                )
                                .child(div().min_w_0().truncate().child(branch_label.to_owned())),
                        )
                    }),
            )
            .child(
                row()
                    .id("title-actions")
                    .occlude()
                    .pl_2()
                    .pr_1p5()
                    .gap_1p5()
                    .children(self.titlebar_update_button(&surfaces, cx))
                    .child(self.open_in_editor(cx))
                    .child(div().w(px(1.)).h(px(18.)).mx_0p5().bg(surfaces.line))
                    .child(self.theme_toggle_button(cx))
                    .child(self.titlebar_notices_button(&surfaces, cx))
                    .child({
                        let changes = v.files.chunk_by(|a, b| a.path == b.path).count();
                        div()
                            .relative()
                            .child(self.sidebar_toggle(SidebarSide::Right, cx))
                            .when(changes > 0 && !self.panels.open, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top(px(4.))
                                        .right(px(4.))
                                        .size(px(6.))
                                        .rounded_full()
                                        .bg(cx.theme().ring),
                                )
                            })
                    })
                    .child(
                        self.toolbar_button(
                            "refresh",
                            "刷新（F5）",
                            IconName::RefreshCw,
                            Click::Run(Command::Refresh),
                            cx,
                        )
                        .size(px(32.))
                        .rounded(px(9.)),
                    ),
            )
    }

    fn save_ui_state_now(&mut self) {
        self.ui_state_save_task = None;
        let _ = self.ui_state.save(&self.ui_state_dir);
    }

    fn schedule_ui_state_save(&mut self, cx: &mut Context<Self>) {
        self.ui_state_save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
            let _ = this.update(cx, |s, _| {
                s.ui_state_save_task = None;
                let _ = s.ui_state.save(&s.ui_state_dir);
            });
        }));
    }

    fn sync_expanded_projects_state(&mut self) {
        self.ui_state.expanded_projects = self
            .view
            .library
            .projects
            .iter()
            .enumerate()
            .filter(|(idx, project)| !project.scratch && self.expanded_projects.contains(idx))
            .map(|(_, project)| project.dir.clone())
            .collect();
    }

    fn persist_active_draft(&mut self, cx: &mut Context<Self>) {
        let Some(slug) = acp_chat::task(&self.view).map(|t| t.slug.clone()) else {
            return;
        };
        let text = self.chats.input.read(cx).value().to_string();
        if self.ui_state.set_draft(&slug, &text) {
            self.schedule_ui_state_save(cx);
        }
    }

    fn flush_ui_state_on_close(&mut self, window: &Window, cx: &App) {
        self.ui_state.window_bounds =
            SavedWindowBounds::from_gpui(window.window_bounds(), self.ui_state.window_bounds);
        if let Some(slug) = acp_chat::task(&self.view).map(|t| t.slug.clone()) {
            let text = self.chats.input.read(cx).value().to_string();
            self.ui_state.set_draft(&slug, &text);
        }
        self.sync_expanded_projects_state();
        self.save_ui_state_now();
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
            if window.focused(cx).is_none() {
                self.settings.focus.focus(window, cx);
            }
            return self.settings_page(cx).into_any_element();
        }
        if window.focused(cx).is_none() {
            self.focus.focus(window, cx);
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
        let brand_width = LEFT_SIDEBAR_MIN + (left_full_extent - LEFT_SIDEBAR_MIN) * left_progress;
        let left_reserved = if self.left_sidebar_open || left_progress > 0. {
            left_full_extent
        } else {
            0.
        };
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let default_drawer_w = (viewport_w * 0.32).clamp(352.0, 440.0);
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
        let center_width =
            (viewport_w - 2. * PANEL_GAP - left_extent - right_extent).max(CENTER_MIN);
        let project_workspace = v
            .library
            .project()
            .filter(|p| !p.scratch)
            .and_then(|p| p.workspace());
        let standalone_unread_strip =
            project_workspace.is_none() && self.chats.next_unread_target(&v.library).is_some();
        col()
            .size_full()
            .bg(self.settings.appearance.window_backdrop(cx))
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
                    SidebarSide::Left => (drag.start_width + delta).clamp(
                        LEFT_SIDEBAR_MIN,
                        Self::left_sidebar_max(viewport, s.panels.open),
                    ),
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
                    let action = s
                        .view
                        .library
                        .project()
                        .and_then(|p| p.selected)
                        .map_or(Click::Form(Form::WorkArea(p)), |workspace| {
                            Click::NewSession(p, workspace)
                        });
                    s.click(action, w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &Refresh, _, cx| s.run(Command::Refresh, cx)))
            .on_action(cx.listener(|s, _: &ToggleLeftSidebar, w, cx| {
                s.click(Click::ToggleLeftSidebar, w, cx);
            }))
            .on_action(cx.listener(|s, _: &OpenSettings, w, cx| {
                if s.tx.is_some() {
                    s.open_settings_dialog(w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &Changes, w, cx| {
                if !s.view.is_git {
                    return;
                }
                if s.panels.open
                    && !s.panels.choosing
                    && s.active_side_tab() == Some(SideTab::Review)
                {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::Review), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &OpenTerminalPanel, w, cx| {
                if s.panels.open
                    && !s.panels.choosing
                    && s.active_side_tab() == Some(SideTab::Terminal)
                {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::Terminal), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &OpenFilesPanel, w, cx| {
                if s.panels.open
                    && !s.panels.choosing
                    && s.active_side_tab() == Some(SideTab::Files)
                {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::Files), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &CancelForm, w, cx| {
                if s.image_preview.take().is_some() {
                    s.focus.focus(w, cx);
                    cx.notify();
                } else if s.diff_modal_open {
                    s.set_diff_modal_open(false, cx);
                    s.focus.focus(w, cx);
                } else if s.chats.has_open_popup() {
                    s.dismiss_composer_popup(cx);
                } else if s.form.is_some() {
                    s.click(Click::Cancel, w, cx);
                } else if s.chats.search_open {
                    s.close_chat_search(w, cx);
                } else if s.panels.open
                    && s.panels.choosing
                    && s.picker_focus.contains_focused(w, cx)
                {
                    s.click(Click::ChoosePanel, w, cx);
                } else if s.terminal.focus.is_focused(w) {
                    cx.propagate();
                } else if s.settings.general.escape_stops_agent {
                    s.stop_active_chat(w, cx);
                } else {
                    s.click(Click::Cancel, w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &FindInChat, w, cx| {
                if s.form.is_none() && acp_chat::task(&s.view).is_some() {
                    s.open_chat_search(w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &FocusTerminal, w, cx| {
                if s.form.is_none() {
                    if s.panels.open
                        && !s.panels.choosing
                        && s.active_side_tab() == Some(SideTab::Terminal)
                    {
                        s.terminal.focus.focus(w, cx);
                    } else {
                        s.click(Click::SideTab(SideTab::Terminal), w, cx);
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
            .on_action(cx.listener(|s, _: &FocusSearch, w, cx| {
                s.left_sidebar_open = true;
                s.sidebar_search.focus_handle(cx).focus(w, cx);
                cx.notify();
            }))
            .child(window_title_bar(self.title_bar(brand_width, cx)))
            .children(self.context_menu.as_ref().map(WorkspaceMenu::element))
            .child(
                row()
                    .relative()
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
                                        .child(self.sidebar(left_width, window, cx))
                                        .child(self.resize_handle(
                                            SidebarSide::Left,
                                            left_width,
                                            cx,
                                        )),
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
                                    .rounded(PANE_RADIUS)
                                    .border_1()
                                    .border_color(surfaces.edge)
                                    .shadow(Surfaces::pane_shadow(cx))
                                    .overflow_hidden()
                                    .bg(surfaces.content)
                                    .when_some(project_workspace, |d, workspace| {
                                        d.child(self.session_tabs(workspace, center_width, cx))
                                    })
                                    .when(standalone_unread_strip, |d| {
                                        d.child(self.standalone_session_strip(center_width, cx))
                                    })
                                    .child(
                                        col()
                                            .relative()
                                            .flex_1()
                                            .min_h_0()
                                            .when_some(
                                                self.error.as_ref().or(v.workspace_error.as_ref()),
                                                |d, e| {
                                                    let column =
                                                        if chat.is_some() && self.form.is_none() {
                                                            acp_chat::chat_column()
                                                        } else {
                                                            div().px_4()
                                                        };
                                                    d.child(column.py_1().child(error_message(
                                                        "command-error",
                                                        e,
                                                        cx,
                                                    )))
                                                },
                                            )
                                            .when(self.form.is_some(), |d| {
                                                d.child(
                                                    scroll_edges::VerticalScroll::new(
                                                        col()
                                                            .id("form-scroll")
                                                            .items_center()
                                                            .p_4()
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .max_w(px(620.))
                                                                    .child(self.form_panel(cx)),
                                                            ),
                                                    )
                                                    .flex_1(),
                                                )
                                            })
                                            .when(self.form.is_none(), |d| {
                                                let show_floating_details = project_workspace
                                                    .is_none()
                                                    && !standalone_unread_strip;
                                                let main = if let Some(chat) = chat {
                                                    self.render_chat(
                                                        chat,
                                                        show_floating_details,
                                                        window,
                                                        cx,
                                                    )
                                                } else {
                                                    self.empty_workspace(cx)
                                                };
                                                d.child(main)
                                            })
                                            .children(self.notification_toast(&surfaces, cx)),
                                    ),
                            )
                            .when(right_progress > 0., |d| {
                                d.child(
                                    div()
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
                                                .child(self.resize_handle(
                                                    SidebarSide::Right,
                                                    drawer_w,
                                                    cx,
                                                ))
                                                .child(
                                                    col()
                                                        .w(px(drawer_w))
                                                        .h_full()
                                                        .rounded(PANE_RADIUS)
                                                        .border_1()
                                                        .border_color(surfaces.edge)
                                                        .shadow(Surfaces::pane_shadow(cx))
                                                        .overflow_hidden()
                                                        .bg(surfaces.sidebar)
                                                        .child(self.right_sidebar(
                                                            f32::from(
                                                                window.viewport_size().height,
                                                            ),
                                                            cx,
                                                        )),
                                                ),
                                        ),
                                )
                            }),
                    )
                    .when(self.diff_modal_open && self.form.is_none(), |d| {
                        d.when_some(self.review_diff_modal(&surfaces, cx), |d, modal| {
                            d.child(modal)
                        })
                    })
                    .when_some(
                        self.image_preview_modal(&surfaces, window, cx),
                        |d, modal| d.child(modal),
                    ),
            )
            .into_any_element()
    }
}
