use crate::{
    agent::Agent,
    git::Area,
    store::{Checkout, HelperResult, SessionLaunch, Store},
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
        button::{Button as KitButton, *},
        input::{Input as KitInput, InputEvent, InputState, Textarea, TextareaState},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
        *,
    },
    prelude::*,
    *,
};
use std::{collections::HashSet, path::PathBuf, sync::Arc, time::Duration};
use uuid::Uuid;
use yi_session::short;
pub(crate) use yi_session::{
    i18n::{self, Language, is_zh, t},
    tf,
};

mod acp_chat;
mod ambient_floor;
mod appearance;
mod bots;
mod browser_pane;
mod cli_commands;
mod diagram;
mod drag_sort;
mod effects;
mod extension_picker;
mod file_preview;
mod file_tree;
mod group_editor;
mod machines;
mod markdown_image;
mod math;
mod memory_panel;
mod navigation;
mod notices;
mod review;
mod schedules;
mod scripts;
mod scroll_edges;
mod segments;
pub(crate) mod session_view;
mod settings;
mod side_chat;
mod side_panels;
mod state_store;
mod system_flow;
mod terminal_pane;
use acp_chat::{ChatAction, Chats};
use appearance::{
    Accent, Appearance, DEFAULT_FONT, DEFAULT_MONO_FONT, FOLLOW_UI_FONT_LABEL, Surfaces,
    ThemeChoice,
};
use bots::BotEditor;
use browser_pane::BrowserPane;
use memory_panel::{MemoryAction, MemoryPanelState};
use segments::*;
use settings::{SendKey, Settings};
use side_panels::{SIDE_PANEL_INSET, SidePanels, SideTab};
pub(crate) use state_store::initial_window_bounds;
use state_store::{NavSection, SavedWindowBounds, UiState};
use terminal_pane::Pane;

const PANEL_GAP: f32 = 10.;
const TITLE_BAR_INSET: f32 = PANEL_GAP + 4.;
const ACTIVITY_BAR_WIDTH: f32 = 44.;
const ACTIVITY_BAR_GAP: f32 = 6.;
const ACTIVITY_BAR_RESERVE: f32 = ACTIVITY_BAR_WIDTH + ACTIVITY_BAR_GAP;
const PANE_RADIUS: Pixels = px(18.);
const STRIP_HEIGHT: Pixels = px(48.);
const NAV_ROW_INSET: Pixels = px(10.);
const LEFT_SIDEBAR_WIDTH: f32 = 256.;
const LEFT_SIDEBAR_MIN: f32 = 216.;
const LEFT_SIDEBAR_MAX: f32 = 360.;
const RIGHT_SIDEBAR_MIN: f32 = 280.;
const SIDEBAR_HANDLE: f32 = 10.;
const CENTER_MIN: f32 = 420.;
const RIGHT_SIDEBAR_RATIO_MIN: f32 = 0.15;
const RIGHT_SIDEBAR_RATIO_MAX: f32 = 0.72;
const LEGACY_RIGHT_SIDEBAR_MAX_SHARE: f32 = 0.55;
const SIDEBAR_SPRING: Spring = Spring::new(Duration::from_millis(331)).with_epsilon(0.001);
const SIDEBAR_ICON_SPRING: Spring = Spring::new(Duration::from_millis(310))
    .with_damping(0.84)
    .with_epsilon(0.001);
const ACTION_HEIGHT: f32 = 36.;
const TRANSCRIPT_MAX_WIDTH: f32 = 1200.;

fn transcript_width_for_center(center_width: f32) -> f32 {
    center_width.floor().clamp(1., TRANSCRIPT_MAX_WIDTH)
}

fn mono_font(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum WorkspaceStatusGroup {
    Pending,
    Running,
    Unread,
}

gpui::actions!(
    yi_code,
    [
        AddProject,
        QuitWorkbench,
        ShowAbout,
        NewSession,
        Changes,
        FocusInput,
        FocusSearch,
        OpenNextPending,
        FindInChat,
        ToggleScratchpad,
        StashToScratchpad,
        PopScratchpadNote,
        SendChat,
        SteerQueued,
        FocusTerminal,
        OpenTerminalPanel,
        OpenFilesPanel,
        OpenSideChat,
        OpenBrowserPanel,
        OpenSystemFlowPanel,
        BrowserNewTab,
        BrowserCloseTab,
        BrowserFocusAddress,
        BrowserReload,
        BrowserDevTools,
        BrowserCaptureRegion,
        BrowserZoomIn,
        BrowserZoomOut,
        BrowserZoomReset,
        BrowserBack,
        BrowserForward,
        ToggleLeftSidebar,
        ToggleRightSidebarExpand,
        OpenSettings,
        CancelForm,
        CloseSettings,
        PopupUp,
        PopupDown,
        PopupConfirm,
        PopupConfirmEnter,
        PopupDismiss
    ]
);
pub fn init(cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        cx.bind_keys([
            KeyBinding::new("cmd-q", QuitWorkbench, None),
            KeyBinding::new("cmd-,", OpenSettings, Some("YiWorkspace")),
            KeyBinding::new("cmd-,", CloseSettings, Some("YiSettings")),
            KeyBinding::new("cmd-o", AddProject, Some("YiWorkspace")),
            KeyBinding::new("cmd-n", NewSession, Some("YiWorkspace")),
            KeyBinding::new("cmd-k", FocusSearch, Some("YiWorkspace")),
            KeyBinding::new("cmd-j", OpenNextPending, Some("YiWorkspace")),
            KeyBinding::new("cmd-b", ToggleLeftSidebar, Some("YiWorkspace")),
            KeyBinding::new("cmd-f", FindInChat, Some("YiWorkspace")),
            KeyBinding::new("cmd-f", FindInChat, Some("YiWorkspace > Input")),
            KeyBinding::new("cmd-shift-n", ToggleScratchpad, Some("YiWorkspace")),
            KeyBinding::new("cmd-shift-n", ToggleScratchpad, Some("YiWorkspace > Input")),
            KeyBinding::new("cmd-1", OpenFilesPanel, Some("YiWorkspace")),
            KeyBinding::new("cmd-2", Changes, Some("YiWorkspace")),
            KeyBinding::new("cmd-3", OpenTerminalPanel, Some("YiWorkspace")),
            KeyBinding::new("cmd-4", OpenSideChat, Some("YiWorkspace")),
            KeyBinding::new("cmd-5", OpenBrowserPanel, Some("YiWorkspace")),
            KeyBinding::new("cmd-6", OpenSystemFlowPanel, Some("YiWorkspace")),
            KeyBinding::new("cmd-enter", SendChat, Some("YiChatInput > Input")),
        ]);
        cx.set_menus([
            gpui::Menu::new("yi-code").items([
                gpui::MenuItem::action(
                    t("About yi-code & Updates", "关于 yi-code 与软件更新"),
                    ShowAbout,
                ),
                gpui::MenuItem::action(t("Settings…", "设置…"), OpenSettings),
                gpui::MenuItem::Separator,
                gpui::MenuItem::action(t("Quit yi-code", "退出 yi-code"), QuitWorkbench),
            ]),
            gpui::Menu::new(t("File", "文件")).items([
                gpui::MenuItem::action(t("Add Project…", "添加项目…"), AddProject),
                gpui::MenuItem::action(t("New Session", "新建会话"), NewSession),
            ]),
        ]);
    }
    cx.bind_keys([
        KeyBinding::new("ctrl-o", AddProject, Some("YiWorkspace")),
        KeyBinding::new("ctrl-n", NewSession, Some("YiWorkspace")),
        KeyBinding::new("ctrl-k", FocusSearch, Some("YiWorkspace")),
        KeyBinding::new("ctrl-j", OpenNextPending, Some("YiWorkspace")),
        KeyBinding::new("ctrl-b", ToggleLeftSidebar, Some("YiWorkspace")),
        KeyBinding::new(
            "ctrl-shift-m",
            ToggleRightSidebarExpand,
            Some("YiWorkspace"),
        ),
        KeyBinding::new("ctrl-,", OpenSettings, Some("YiWorkspace")),
        KeyBinding::new("ctrl-,", CloseSettings, Some("YiSettings")),
        KeyBinding::new("ctrl-1", OpenFilesPanel, Some("YiWorkspace")),
        KeyBinding::new("ctrl-2", Changes, Some("YiWorkspace")),
        KeyBinding::new("ctrl-3", OpenTerminalPanel, Some("YiWorkspace")),
        KeyBinding::new("ctrl-4", OpenSideChat, Some("YiWorkspace")),
        KeyBinding::new("ctrl-5", OpenBrowserPanel, Some("YiWorkspace")),
        KeyBinding::new("ctrl-6", OpenSystemFlowPanel, Some("YiWorkspace")),
        KeyBinding::new("f6", FocusTerminal, Some("YiWorkspace")),
        KeyBinding::new(
            "ctrl-l",
            FocusInput,
            Some("YiWorkspace && !YiTerminal && !YiBrowser"),
        ),
        KeyBinding::new("ctrl-t", BrowserNewTab, Some("YiBrowser")),
        KeyBinding::new("ctrl-w", BrowserCloseTab, Some("YiBrowser")),
        KeyBinding::new("ctrl-l", BrowserFocusAddress, Some("YiBrowser")),
        KeyBinding::new("ctrl-l", BrowserFocusAddress, Some("YiBrowser > Input")),
        KeyBinding::new("f5", BrowserReload, Some("YiBrowser")),
        KeyBinding::new("ctrl-r", BrowserReload, Some("YiBrowser")),
        KeyBinding::new("f12", BrowserDevTools, Some("YiBrowser")),
        KeyBinding::new("ctrl-shift-x", BrowserCaptureRegion, Some("YiBrowser")),
        KeyBinding::new(
            "ctrl-shift-x",
            BrowserCaptureRegion,
            Some("YiBrowser > Input"),
        ),
        KeyBinding::new("ctrl-=", BrowserZoomIn, Some("YiBrowser")),
        KeyBinding::new("ctrl--", BrowserZoomOut, Some("YiBrowser")),
        KeyBinding::new("ctrl-0", BrowserZoomReset, Some("YiBrowser")),
        KeyBinding::new("alt-left", BrowserBack, Some("YiBrowser")),
        KeyBinding::new("alt-right", BrowserForward, Some("YiBrowser")),
        KeyBinding::new("ctrl-f", FindInChat, Some("YiWorkspace")),
        KeyBinding::new("ctrl-f", FindInChat, Some("YiWorkspace > Input")),
        KeyBinding::new("ctrl-shift-n", ToggleScratchpad, Some("YiWorkspace")),
        KeyBinding::new(
            "ctrl-shift-n",
            ToggleScratchpad,
            Some("YiWorkspace > Input"),
        ),
        KeyBinding::new(
            "alt-s",
            StashToScratchpad,
            Some("YiWorkspace && !YiTerminal"),
        ),
        KeyBinding::new("alt-s", StashToScratchpad, Some("YiChatInput > Input")),
        KeyBinding::new(
            "alt-up",
            PopScratchpadNote,
            Some("YiWorkspace && !YiTerminal && !YiBrowser"),
        ),
        KeyBinding::new("alt-up", PopScratchpadNote, Some("YiChatInput > Input")),
        KeyBinding::new("ctrl-enter", SendChat, Some("YiChatInput > Input")),
        KeyBinding::new(
            "ctrl-enter",
            SteerQueued,
            Some("YiWorkspace && !YiTerminal && !Input"),
        ),
        KeyBinding::new("up", PopupUp, Some("YiChatPopup > Input")),
        KeyBinding::new("down", PopupDown, Some("YiChatPopup > Input")),
        KeyBinding::new("tab", PopupConfirm, Some("YiChatPopup > Input")),
        KeyBinding::new("enter", PopupConfirmEnter, Some("YiChatPopup > Input")),
        KeyBinding::new("escape", PopupDismiss, Some("YiChatPopup > Input")),
        KeyBinding::new("escape", CancelForm, Some("YiScratchInput > Input")),
        KeyBinding::new("escape", CancelForm, Some("YiWorkspace")),
        KeyBinding::new("escape", CloseSettings, Some("YiSettings && !YiTerminal")),
    ]);
}
#[derive(Clone, PartialEq, Eq)]
enum Form {
    Project,
    RenameProject(usize, String),
    DeleteProject(usize),
    WorkArea(usize),
    EditWorkspace(String),
    DeleteWorkspace(String),
    AllArchives,
    RenameSession(String, String),
    Delete(String, String),
    NewBranch(String),
    DiscardFiles(String, Vec<crate::git::Change>),
    BotEditor(Option<Uuid>),
    DeleteBot(Uuid),
    GroupEditor(Option<Uuid>),
    DeleteGroup(Uuid),
    ScriptEditor(usize, Option<Uuid>),
    DeleteScript(usize, Uuid),
    Schedules,
    ScheduleEditor(Option<Uuid>),
    DeleteSchedule(Uuid),
    Memory { scope: crate::memory::MemoryScope },
}
impl Form {
    fn is_modal(&self) -> bool {
        !matches!(self, Form::Schedules)
    }

    fn modal_max_width(&self) -> Pixels {
        match self {
            Form::Delete(..)
            | Form::DeleteProject(_)
            | Form::DeleteWorkspace(_)
            | Form::DeleteBot(_)
            | Form::DeleteGroup(_)
            | Form::DeleteScript(..)
            | Form::DeleteSchedule(_)
            | Form::RenameProject(..)
            | Form::RenameSession(..)
            | Form::NewBranch(_) => px(440.),
            Form::DiscardFiles(_, files) if files.len() == 1 => px(440.),
            Form::DiscardFiles(..) | Form::Project => px(480.),
            Form::WorkArea(_) | Form::EditWorkspace(_) | Form::ScriptEditor(..) => px(540.),
            Form::BotEditor(_) => px(560.),
            Form::GroupEditor(_) => px(640.),
            Form::ScheduleEditor(_) => px(580.),
            Form::AllArchives => px(660.),
            Form::Memory { .. } => px(860.),
            Form::Schedules => px(980.),
        }
    }

    fn modal_key(&self) -> u64 {
        match self {
            Form::Project => 1,
            Form::WorkArea(_) => 2,
            Form::EditWorkspace(_) => 3,
            Form::DeleteWorkspace(_) => 4,
            Form::RenameSession(..) => 5,
            Form::Delete(..) => 6,
            Form::NewBranch(_) => 7,
            Form::DiscardFiles(..) => 8,
            Form::BotEditor(_) => 9,
            Form::DeleteBot(_) => 10,
            Form::GroupEditor(_) => 11,
            Form::DeleteGroup(_) => 12,
            Form::RenameProject(..) => 14,
            Form::DeleteProject(_) => 18,
            Form::Memory { .. } => 15,
            Form::ScriptEditor(..) => 16,
            Form::DeleteScript(..) => 17,
            Form::ScheduleEditor(_) => 19,
            Form::DeleteSchedule(_) => 20,
            Form::AllArchives => 21,
            Form::Schedules => 0,
        }
    }
}
#[derive(Clone)]
enum Click {
    Run(Command),
    Form(Form),
    Browse,
    Save,
    Cancel,
    NewSession(usize, usize),
    ConfigureSession(String, Agent),
    AssignSessionBot(String, Option<Uuid>),
    OpenBot(Uuid),
    NewBotTopic(Uuid),
    StartBotInWorkspace(Uuid, String),
    InviteBotToActive(Uuid),
    NewGroupInWorkspace(String),
    ToggleBotTopics(Uuid),
    Memory(MemoryAction),
    SelectFile(crate::git::Change),
    ToggleLeftSidebar,
    ToggleSidebar,
    ToggleRightSidebarExpand,
    ToggleTheme,
    ToggleDiffModal,
    OpenImagePreview(acp_chat::ImagePreview),
    StepImagePreview(isize),
    CloseImagePreview,
    ClearSearch,
    SideTab(SideTab),
    ClosePanel(SideTab),
    ToggleProject(usize),
    ToggleWorkspaceStatus(String, WorkspaceStatusGroup),
    ToggleWorkspaceThreadsCollapse(String),
    ToggleWorkspaceThreadsMore(String),
    TogglePinSession(String),
    TogglePinGroup(Uuid),
    Chat(ChatAction),
}

enum PendingCommand {
    Selection,
    Operation,
    ConfigureSession(String, Agent),
    GitRefresh,
    GitPull,
    GitPush,
    GitCommit,
    GitUndoCommit,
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
    preview_ratio: Option<f32>,
}

pub struct Workspace {
    view: View,
    connection: Option<session_view::Connection>,
    active_machine: Option<Entity<Workspace>>,
    inactive_machines: std::collections::HashMap<String, Entity<Workspace>>,
    tx: Option<std::sync::mpsc::Sender<Command>>,
    pending_command: Option<PendingCommand>,
    pending_cli: Option<cli_commands::Pending>,
    cli_dir: Option<PathBuf>,
    session_watches: yi_session::watch::Subscriptions,
    watch_update_pending: bool,
    tray_enabled: bool,
    hidden_to_tray: bool,
    exiting: bool,
    terminal: Pane,
    terminals: std::collections::HashMap<PathBuf, terminal_pane::TerminalGroup>,
    browser: BrowserPane,
    error: Option<String>,
    notices: notices::NoticeCenter,
    last_notice_seq: u64,
    focus: FocusHandle,
    chats: Chats,
    bot_editor: BotEditor,
    extension_picker: extension_picker::ExtensionPicker,
    group_editor: group_editor::GroupEditor,
    script_editor: scripts::ScriptEditorState,
    schedules: crate::schedule::Runtime,
    schedule_ui: schedules::ScheduleUi,
    schedule_view: schedules::ScheduleViewState,
    schedule_editor: schedules::ScheduleEditor,
    groups: acp_chat::groups::Groups,
    memory_panel: MemoryPanelState,
    last_editor: Option<crate::editors::EditorKind>,
    detected_editors: Vec<crate::editors::DetectedEditor>,
    ui_state_dir: PathBuf,
    ui_state: UiState,
    ui_state_save_task: Option<Task<()>>,
    projects_hydrated: bool,
    context_menu: Option<WorkspaceMenu>,
    settings: Settings,
    path: Entity<InputState>,
    project_name: Entity<InputState>,
    workspace_name: Entity<InputState>,
    checkout: Checkout,
    worktree_choices: Option<Result<Vec<crate::git::Worktree>, String>>,
    worktree_lookup: Option<Task<()>>,
    review_message: Entity<TextareaState>,
    sidebar_search: Entity<InputState>,
    archive_modal: navigation::ArchiveModalState,
    right_anim_seq: u64,
    diff_modal_open: bool,
    image_preview: Option<acp_chat::ImagePreview>,
    review_fetch_last: std::collections::HashMap<PathBuf, std::time::Instant>,
    review_fetching: Option<PathBuf>,
    workspace_merged: std::collections::HashMap<String, crate::git::MergedBranchInfo>,
    merged_scan_task: Option<Task<()>>,
    merged_scan_last: Option<std::time::Instant>,
    merged_clean_attempted: HashSet<(String, String)>,
    panels: SidePanels,
    inactive_panels: std::collections::HashMap<Option<PathBuf>, SidePanels>,
    collapsed_workspaces: HashSet<String>,
    expanded_workspace_threads: HashSet<String>,
    left_sidebar_open: bool,
    left_sidebar_scroll: ScrollHandle,
    pub(super) bot_roster_scroll: ScrollHandle,
    conversation_scroll: ScrollHandle,
    reveal_conversation: Option<usize>,
    left_resize_focus: FocusHandle,
    sidebar_resize: Option<SidebarResize>,
    form: Option<Form>,
    form_backdrop: Option<Form>,
    agent: Agent,
    expanded_projects: HashSet<usize>,
    expanded_bots: HashSet<Uuid>,
    collapsed_schedules: HashSet<Uuid>,
    expanded_workspace_groups: std::collections::HashMap<String, WorkspaceStatusGroup>,
    pending_group_upgrade: Option<(String, String, String)>,
    pressed_sidebar_row: Option<SidebarRow>,
    diff_preview: Option<Entity<gpui::component::diff::DiffState>>,
    diff_cache: std::collections::HashMap<crate::git::Change, Arc<str>>,
    review_selected: HashSet<crate::git::Change>,
    review_last_checked: Option<crate::git::Change>,
    review_area: Area,
    review_ai_task: Option<Task<()>>,
    review_ai_generating: bool,
    diff_loading: bool,
    git_refresh_seq: u64,
    git_refresh_task: Option<Task<()>>,
    diff_load_seq: u64,
    diff_load_task: Option<Task<()>>,
}
impl Workspace {
    pub fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(dir, None, window, cx)
    }

    fn build(
        dir: PathBuf,
        connection: Option<session_view::Connection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = cx.new(|cx| InputState::new(window, cx).placeholder(r"D:\code\project"));
        let project_name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("Leave blank to use folder name", "留空则默认使用目录名"))
        });
        let workspace_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("Enter workspace name", "输入工作区名称"))
        });
        let review_message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 4)
                .placeholder(t("Commit message…", "填写提交说明…"))
        });
        let sidebar_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("Search", "搜索")));
        cx.subscribe_in(&sidebar_search, window, |_, _, _: &InputEvent, _, cx| {
            cx.notify();
        })
        .detach();
        for field in [&path, &project_name, &workspace_name] {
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
        let mut settings = Settings::new(&dir, window, cx);
        let ui_state = if connection.is_none() {
            UiState::load(&dir)
        } else {
            UiState::default()
        };
        settings.hydrate_cached_quotas(&ui_state.provider_quotas);
        let last_editor = ui_state.last_editor;
        // An attached view never acquires a Store or opens the local engine's queues.
        let store = connection.is_none().then(|| Store::open(dir.clone()));
        let local = store.as_ref().and_then(|result| result.as_ref().ok());
        let queues = match &store {
            Some(Ok(store)) => store.open_message_queues().map_err(|e| format!("{e:#}")),
            Some(Err(error)) => Err(format!("{error:#}")),
            None => Err(t("Queue managed by the host", "队列由主机管理").into()),
        };
        let reply_timing_dir = local.map(Store::reply_timing_dir);
        let session_cache_dir = local.map(Store::session_cache_dir);
        let mut chats = Chats::new(
            settings.general.send_key,
            queues,
            reply_timing_dir,
            session_cache_dir,
            dir.join("attachments"),
            window,
            cx,
        );
        if connection.is_some() {
            chats.connected_states = Some(Default::default());
        } else {
            chats.load_persisted_drafts(&ui_state.drafts);
        }
        if connection.as_ref().is_none_or(|c| c.owner.is_none()) {
            cx.observe_window_appearance(window, |s, w, cx| {
                if s.settings.appearance.theme == ThemeChoice::System {
                    s.settings.appearance.apply(w, cx);
                } else {
                    s.settings.appearance.sync_window_backdrop(w, cx);
                }
            })
            .detach();
            cx.observe_window_activation(window, |s, w, cx| {
                if w.is_window_active() {
                    s.refresh_machines(w, cx);
                    let marked = s.mark_visible_session_notices_read(w);
                    s.refresh_merged_workspaces(false, cx);
                    if s.panels.open
                        && s.active_side_tab() == Some(SideTab::Files)
                        && let Some(files) = &s.panels.files
                    {
                        files.update(cx, |tree, cx| tree.check_active_preview(cx));
                    }
                    if marked {
                        cx.notify();
                    }
                }
            })
            .detach();
        }
        if connection.is_none() {
            cx.observe_window_bounds(window, |s, w, cx| {
                if s.hidden_to_tray {
                    return;
                }
                #[cfg(windows)]
                s.browser.notify_parent_window_position_changed();
                let next =
                    SavedWindowBounds::from_gpui(w.window_bounds(), s.ui_state.window_bounds);
                if next != s.ui_state.window_bounds {
                    s.ui_state.window_bounds = next;
                    s.schedule_ui_state_save(cx);
                }
            })
            .detach();
            let weak_close = cx.weak_entity();
            window.on_window_should_close(cx, move |w, cx| {
                weak_close
                    .update(cx, |s, cx| s.handle_window_close_request(w, cx))
                    .unwrap_or(true)
            });
            cx.observe_global::<Theme>(|s, cx| {
                s.sync_terminal_theme(cx);
                s.browser.sync_theme(cx);
            })
            .detach();
        }
        let browser = BrowserPane::new(dir.join("browser-profile"), &ui_state.browser, window, cx);
        let schedules = crate::schedule::Runtime::load(&dir);
        let mut this = Self {
            view: View::default(),
            connection,
            active_machine: None,
            inactive_machines: Default::default(),
            tx: None,
            pending_command: None,
            pending_cli: None,
            cli_dir: None,
            session_watches: Default::default(),
            watch_update_pending: false,
            tray_enabled: false,
            hidden_to_tray: false,
            exiting: false,
            terminal,
            terminals: Default::default(),
            browser,
            error: None,
            notices: notices::NoticeCenter::default(),
            last_notice_seq: 0,
            focus,
            chats,
            bot_editor: BotEditor::new(window, cx),
            extension_picker: Default::default(),
            group_editor: group_editor::GroupEditor::new(window, cx),
            script_editor: scripts::ScriptEditorState::new(window, cx),
            schedules,
            schedule_ui: Default::default(),
            schedule_view: schedules::ScheduleViewState::default(),
            schedule_editor: schedules::ScheduleEditor::new(window, cx),
            groups: acp_chat::groups::Groups::new(
                crate::group_history::directory(&dir),
                local.map(|s| &s.library),
                &ui_state.background_sessions,
                settings.general.send_key,
                window,
                cx,
            ),
            memory_panel: MemoryPanelState::new(window, cx),
            last_editor,
            detected_editors: Vec::new(),
            ui_state_dir: dir.clone(),
            ui_state,
            ui_state_save_task: None,
            projects_hydrated: false,
            context_menu: None,
            settings,
            path,
            project_name,
            workspace_name,
            checkout: Checkout::Project,
            worktree_choices: None,
            worktree_lookup: None,
            review_message,
            sidebar_search,
            archive_modal: navigation::ArchiveModalState::new(window, cx),
            right_anim_seq: 0,
            diff_modal_open: false,
            image_preview: None,
            review_fetch_last: Default::default(),
            review_fetching: None,
            workspace_merged: Default::default(),
            merged_scan_task: None,
            merged_scan_last: None,
            merged_clean_attempted: HashSet::new(),
            panels: SidePanels::default(),
            inactive_panels: Default::default(),
            collapsed_workspaces: HashSet::new(),
            expanded_workspace_threads: HashSet::new(),
            left_sidebar_open: true,
            left_sidebar_scroll: ScrollHandle::new(),
            bot_roster_scroll: ScrollHandle::new(),
            conversation_scroll: ScrollHandle::new(),
            reveal_conversation: None,
            left_resize_focus: cx.focus_handle().tab_stop(true),
            sidebar_resize: None,
            form: None,
            form_backdrop: None,
            agent: Agent::AntigravityChat,
            expanded_projects: HashSet::new(),
            expanded_bots: HashSet::new(),
            collapsed_schedules: HashSet::new(),
            expanded_workspace_groups: std::collections::HashMap::new(),
            pending_group_upgrade: None,
            pressed_sidebar_row: None,
            diff_preview: None,
            diff_cache: std::collections::HashMap::new(),
            review_selected: HashSet::new(),
            review_last_checked: None,
            review_area: Area::Working,
            review_ai_task: None,
            review_ai_generating: false,
            diff_loading: false,
            git_refresh_seq: 0,
            git_refresh_task: None,
            diff_load_seq: 0,
            diff_load_task: None,
        };
        this.load_machines();
        this.load_scratch_notes();
        let Some(store) = store else {
            return this;
        };
        cx.set_global(notices::ActiveNoticeWorkspace(Some(cx.weak_entity())));
        if let Err(err) = this.schedules.store.ensure_loaded() {
            this.push_notice(notices::NoticeLevel::Error, err.to_string(), cx);
        }
        this.init_browser_watcher(window, cx);
        #[cfg(windows)]
        this.init_desktop_notification_watcher(window, cx);
        #[cfg(windows)]
        this.init_tray_watcher(window, cx);
        let detect = cx
            .background_executor()
            .spawn(async { crate::editors::detect_all() });
        cx.spawn(async move |this, cx| {
            let editors = detect.await;
            let _ = this.update(cx, |s, cx| {
                if s.detected_editors != editors {
                    s.detected_editors = editors;
                    cx.notify();
                }
            });
        })
        .detach();
        let store = match store {
            Ok(s) => s,
            Err(e) => {
                this.push_notice(notices::NoticeLevel::Error, format!("{e:#}"), cx);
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
            while let Ok((cmd, mut view, error)) = events.recv().await {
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
                            s.sync_saved_session_config(slug);
                            if s.is_session_actively_viewed(slug, w) {
                                s.chats.mark_error_read(slug);
                            }
                            s.drive_member(slug,w,cx);
                            s.drive_notifications(w, cx);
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
                            s.sync_saved_session_config(slug);
                            if s.is_session_actively_viewed(slug, w) {
                                s.chats.mark_error_read(slug);
                            }
                            s.drive_member(slug,w,cx);
                            s.drive_notifications(w, cx);
                            cx.notify();
                            return;
                        }
                        if matches!(cmd, Command::SaveSessionConfig(..)) {
                            if error.is_none() {
                                s.view.library = view.library;
                            }
                            return;
                        }
                        if matches!(cmd, Command::CommitDraft(..)) {
                            if error.is_none() {
                                s.view.library = view.library;
                            } else if let Some(err) = error {
                                s.push_notice(notices::NoticeLevel::Error, err, cx);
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
                                || s.view.can_undo_commit != view.can_undo_commit
                                || s.view.branches != view.branches
                                || s.view.remote_branches != view.remote_branches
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
                                s.view.can_undo_commit = view.can_undo_commit;
                                s.view.branches = view.branches;
                                s.view.remote_branches = view.remote_branches;
                                s.view.commits = view.commits;
                                s.view.head = view.head;
                                s.view.files = view.files;
                                s.view.file_stats = view.file_stats;
                                s.set_patch(view.file, view.patch, cx);
                                s.view.git_error = view.git_error;
                            }
                            if changed || cleared_pending {
                                s.finish_failed_cli_creation(cx);
                                s.drive_notifications(w, cx);
                                s.archive_finished_helpers(cx);
                                s.refresh_merged_workspaces(cleared_pending, cx);
                                cx.notify();
                            }
                            return;
                        }
                        s.pending_command = None;
                        if error.is_some() && let Command::ArchiveWithResults { results, .. } = &cmd {
                            s.defer_helper_archive(results, cx);
                        }
                        s.error = if s.form.as_ref().is_some_and(Form::is_modal) {
                            error.clone()
                        } else {
                            None
                        };
                        let scheduled = match &cmd {
                            Command::RunGlobalBot(_, _, slug, _)
                            | Command::CreateSession(_, slug, ..)
                            | Command::ForkSession(_, slug, ..)
                            | Command::CommitCliDraft(slug) => {
                                let scheduled = s.schedule_backend_finished(slug, error.as_deref(), cx);
                                if !scheduled {
                                    if error.is_none() {
                                        s.chats.arm_queue(slug);
                                    } else {
                                        s.discard_first_prompt(slug, cx);
                                    }
                                }
                                scheduled
                            }
                            _ => false,
                        };
                        if !scheduled && let Some(err) = &error {
                            s.push_notice(notices::NoticeLevel::Error, err.clone(), cx);
                        }
                        if error.is_none() {
                            match &cmd {
                                Command::Commit(..) | Command::QuickCommit(..) => {
                                    s.review_message.update(cx, |i, cx| i.set_value("", w, cx));
                                }
                                Command::UndoCommit(_) => {
                                    if let Some(message) = view.undone_commit_message.as_deref()
                                        && !message.is_empty()
                                    {
                                        s.review_message
                                            .update(cx, |i, cx| i.set_value(message, w, cx));
                                    }
                                    if view.files.iter().any(|f| f.area == Area::Staged) {
                                        s.review_area = Area::Staged;
                                    }
                                }
                                Command::Archive(_, false) if s.pending_cli.is_none() => {
                                    s.clear_forms(w, cx);
                                }
                                Command::Archive(_, true)
                                | Command::ArchiveWithResults { automatic: false, .. }
                                    if s.pending_cli.is_none() =>
                                {
                                    s.close_form(w, cx);
                                }
                                Command::Delete(_)
                                    if s.pending_cli.is_none()
                                        && !matches!(s.form, Some(Form::AllArchives)) =>
                                {
                                    s.close_form(w, cx);
                                }
                                Command::EditWorkspace(..)
                                | Command::DeleteWorkspace(..)
                                | Command::DeleteProject(..) => {
                                    s.close_form(w, cx);
                                    s.worktree_lookup = None;
                                }
                                Command::NewWorkspace(..)
                                | Command::NewSession(..)
                                | Command::ForkSession(..)
                                | Command::Add(..) => {
                                    s.clear_forms(w, cx);
                                    s.worktree_lookup = None;
                                }
                                Command::RunGlobalBot(_, _, _, launch)
                                | Command::CreateSession(_, _, _, _, launch, _)
                                    if launch.activates() =>
                                {
                                    s.clear_forms(w, cx);
                                    s.worktree_lookup = None;
                                }
                                Command::RenameProject(project, _) if matches!(&s.form, Some(Form::RenameProject(idx, _)) if idx == project) => {
                                    s.close_form(w, cx);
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
                                Command::SelectWorkspace(..) | Command::SelectSession(..) | Command::SelectGroup(..) => {
                                    s.form = None;
                                    s.form_backdrop = None;
                                    if let Some(ws) = view.library.workspace() {
                                        s.collapsed_workspaces.remove(&ws.id);
                                    }
                                }
                                Command::SaveGlobalBot(_) if s.pending_cli.is_none() => {
                                    s.close_form(w, cx);
                                }
                                Command::DeleteGlobalBot(id) => {
                                    crate::memory::MemoryStore::new(&s.ui_state_dir)
                                        .delete_scope_files(&crate::memory::MemoryScope::Bot(*id));
                                    if s.pending_cli.is_none() {
                                        s.close_form(w, cx);
                                    }
                                }
                                _ => {}
                            }
                        } else if matches!(cmd, Command::Commit(..) | Command::QuickCommit(..))
                            && !s.settings.open
                        {
                            s.review_message.focus_handle(cx).focus(w, cx);
                        }
                        let directory_changed = s.view.work_dir != view.work_dir;
                        let backend_refreshed_git = cmd.refreshes_git_in_backend();
                        if directory_changed || matches!(cmd, Command::Refresh) || backend_refreshed_git {
                            s.git_refresh_seq = s.git_refresh_seq.wrapping_add(1);
                            s.git_refresh_task = None;
                            s.diff_load_seq = s.diff_load_seq.wrapping_add(1);
                            s.diff_load_task = None;
                        } else {
                            view.copy_git_state_from(&s.view);
                            if view.workspace_error.is_none() && s.view.workspace_error.is_some() {
                                view.workspace_error = s.view.workspace_error.clone();
                            }
                        }
                        let refresh_git = view.is_git
                            && view.work_dir.is_some()
                            && !backend_refreshed_git
                            && (matches!(cmd, Command::Refresh)
                                || directory_changed
                                || s.view.library.directory() != view.library.directory()
                                || (view.branch.is_empty() && view.git_error.is_empty()));
                        if directory_changed {
                            s.cancel_browser_annotation(w, cx);
                            s.browser.hide_all_native();
                            s.save_side_chat_draft(cx);
                            if let Some(files) = &s.panels.files {
                                files.update(cx, |tree, cx| tree.set_panel_visible(false, cx));
                            }
                            s.panels.review_draft = s.review_message.read(cx).value().to_string();
                            s.inactive_panels
                                .insert(s.view.work_dir.clone(), std::mem::take(&mut s.panels));
                            s.panels = s
                                .inactive_panels
                                .remove(&view.work_dir)
                                .unwrap_or_default();
                            let draft = std::mem::take(&mut s.panels.review_draft);
                            s.review_message.update(cx, |input, cx| input.set_value(draft, w, cx));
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
                        if (opened_chat
                            || matches!(
                                cmd,
                                Command::SelectSession(_) | Command::ReorderSession(..)
                            ))
                            && let Some(project) = view.library.project()
                            && let Some(workspace) = project.workspace()
                            && let Some(active) = view.library.session().filter(|session| !session.is_group_member())
                            && project.scratch
                        {
                            s.reveal_conversation = workspace
                                .sessions
                                .iter()
                                .rev()
                                .filter(|session| !session.archived && session.is_regular())
                                .position(|session| session.slug == active.slug);
                        }
                        if error.is_none() {
                            match &cmd {
                                Command::Archive(slug, true) | Command::Delete(slug) => {
                                    s.publish_sessions();
                                    s.chats.archive(slug);
                                }
                                Command::ConfigureSession(slug, ..)
                                | Command::AssignSessionBot(slug, ..) => {
                                    s.chats.reset_preserving_drafts(slug);
                                }
                                Command::ArchiveSessions(slugs, true)
                                | Command::ArchiveWithResults { slugs, .. }
                                | Command::DeleteSessions(slugs) => {
                                    s.publish_sessions();
                                    for slug in slugs {
                                        s.chats.archive(slug);
                                    }
                                }
                                Command::PromoteSideChat(slug) => {
                                    s.chats.clear_helper_finished(slug);
                                }
                                _ => {}
                            }
                            let deleted_sessions: Vec<&str> = match &cmd {
                                Command::Delete(slug) => vec![slug.as_str()],
                                Command::DeleteSessions(slugs) => {
                                    slugs.iter().map(String::as_str).collect()
                                }
                                Command::DeleteWorkspace(id)
                                | Command::CleanMergedWorkspace { id, .. } => s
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
                                Command::DeleteProject(project_index) => s
                                    .view
                                    .library
                                    .projects
                                    .get(*project_index)
                                    .filter(|p| !p.scratch)
                                    .map(|project| {
                                        project
                                            .workspaces
                                            .iter()
                                            .flat_map(|ws| {
                                                ws.sessions
                                                    .iter()
                                                    .map(|session| session.slug.as_str())
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                _ => Vec::new(),
                            };
                            let mut cleanup_errors = Vec::new();
                            if !deleted_sessions.is_empty()
                                && let Err(error) = s.chats.delete_session_data(&deleted_sessions)
                            {
                                cleanup_errors.push(tf!(
                                    "Failed to clean up some session data: {error:#}",
                                    "部分会话数据清理失败：{error:#}"
                                ));
                            }
                            let restored = match &cmd {
                                Command::Archive(slug, false) => vec![slug.as_str()],
                                Command::ArchiveSessions(slugs, false) => slugs.iter().map(String::as_str).collect(),
                                _ => Vec::new(),
                            };
                            for slug in deleted_sessions.into_iter().chain(restored) {
                                if s.view.library.session_workspace(slug).is_some_and(|(_, _, t)| t.helper_for.is_some())
                                    && let Err(error) = HelperResult::remove(&s.ui_state_dir, slug)
                                {
                                    let warning = tf!(
                                        "Failed to clean up collaboration result: {error:#}",
                                        "清理协助结果失败：{error:#}"
                                    );
                                    if matches!(&cmd, Command::Archive(_, false))
                                        && let Some(pending) = &mut s.pending_cli
                                    {
                                        pending.warn(tf!(
                                            "Session restored, {warning}",
                                            "会话已恢复，{warning}"
                                        ));
                                    }
                                    cleanup_errors.push(warning);
                                }
                            }
                            if let Command::DeleteProject(project_index) = &cmd
                                && let Some(removed) = s
                                    .view
                                    .library
                                    .projects
                                    .get(*project_index)
                                    .filter(|p| !p.scratch)
                            {
                                let dirs: Vec<PathBuf> = removed
                                    .workspaces
                                    .iter()
                                    .map(|ws| ws.directory(removed).to_path_buf())
                                    .chain(std::iter::once(removed.dir.clone()))
                                    .collect();
                                s.browser.remove_workspaces(&dirs);
                                s.sync_browser_ui_state(cx);
                                for dir in dirs {
                                    s.inactive_panels.remove(&Some(dir));
                                }
                            }
                            if let Command::CleanMergedWorkspace { id, .. } = &cmd
                                && let Some((p, w)) = s.view.library.workspace_index(id)
                                && view.library.workspace_index(id).is_none()
                            {
                                let project = &s.view.library.projects[p];
                                let dir = project.workspaces[w].directory(project).to_path_buf();
                                s.browser.remove_workspaces(std::slice::from_ref(&dir));
                                s.sync_browser_ui_state(cx);
                                s.inactive_panels.remove(&Some(dir));
                            }
                            for err in cleanup_errors {
                                s.push_notice(notices::NoticeLevel::Error, err, cx);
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
                        } else if matches!(cmd, Command::ReorderProject(..) | Command::DeleteProject(..)) {
                            if error.is_none()
                                && let Command::DeleteProject(project_index) = &cmd
                                && let Some(removed) = s
                                    .view
                                    .library
                                    .projects
                                    .get(*project_index)
                                    .filter(|p| !p.scratch)
                                && s.ui_state.expanded_projects.remove(&removed.dir)
                            {
                                expanded_changed = true;
                            }
                            s.expanded_projects.clear();
                            for (idx, project) in view.library.projects.iter().enumerate() {
                                if !project.scratch
                                    && s.ui_state.expanded_projects.contains(&project.dir)
                                {
                                    s.expanded_projects.insert(idx);
                                }
                            }
                        } else if let Some(project) = view.library.selected
                            && view.library.project().is_some_and(|p| !p.scratch)
                            && (s.view.library.selected != Some(project)
                                || matches!(
                                    cmd,
                                    Command::Add(..)
                                        | Command::NewWorkspace(..)
                                        | Command::RunGlobalBot(_, _, _, SessionLaunch::Active | SessionLaunch::CliActive | SessionLaunch::Regular { activate: true })
                                        | Command::CreateSession(_, _, _, _, SessionLaunch::CliActive | SessionLaunch::Regular { activate: true }, _)
                                        | Command::ForkSession(..)
                                        | Command::SelectWorkspace(..)
                                        | Command::Archive(_, false)
                                ))
                            && s.expanded_projects.insert(project)
                        {
                            expanded_changed = true;
                        }
                        let work_dir_changed = s.view.work_dir != view.work_dir;
                        let workspace_error_to_push = view
                            .workspace_error
                            .as_ref()
                            .filter(|_| {
                                matches!(cmd, Command::Refresh)
                                    || view.workspace_error != s.view.workspace_error
                            })
                            .cloned();
                        let notice_to_push = (view.notice_seq != s.last_notice_seq)
                            .then(|| {
                                s.last_notice_seq = view.notice_seq;
                                view.notice.clone()
                            })
                            .filter(|msg| !msg.trim().is_empty());
                        let cleaned_workspace_notice = if error.is_none()
                            && let Command::CleanMergedWorkspace {
                                id,
                                branch,
                                base_branch,
                            } = &cmd
                            && let Some((p, w)) = s.view.library.workspace_index(id)
                            && view.library.workspace_index(id).is_none()
                        {
                            let project = &s.view.library.projects[p];
                            let workspace = &project.workspaces[w];
                            let project_name = project.name();
                            let workspace_name = &workspace.name;
                            Some((
                                id.clone(),
                                tf!(
                                    "Workspace \"{project_name} / {workspace_name}\" (branch {branch} merged into {base_branch}) was automatically cleaned up.",
                                    "工作区「{project_name} / {workspace_name}」（分支 {branch} 已合并到 {base_branch}）已自动清理。"
                                ),
                            ))
                        } else {
                            None
                        };
                        let previous = std::mem::replace(&mut s.view, view);
                        if matches!(cmd,
                            Command::SetSessionExtensions(..) | Command::SaveGlobalBot(_)
                            | Command::DeleteGlobalBot(_) | Command::AssignSessionBot(..)
                        ) {
                            s.sync_session_extensions(&previous.library);
                        }
                        s.sync_active_side_chat(w, cx);
                        if error.is_none() {
                            let side_chat_to_open = match &cmd {
                                Command::SelectSession(slug)
                                | Command::Archive(slug, false)
                                | Command::CreateSession(_, slug, _, _, SessionLaunch::CliActive, _)
                                | Command::RunGlobalBot(_, _, slug, SessionLaunch::CliActive)
                                | Command::RunGlobalBot(
                                    _,
                                    _,
                                    slug,
                                    SessionLaunch::Helper {
                                        side_chat: true, ..
                                    },
                                ) => Some(slug.clone()),
                                _ => None,
                            };
                            if let Some(slug) = side_chat_to_open
                                && s.view
                                    .library
                                    .workspace()
                                    .and_then(|ws| ws.sessions.iter().find(|t| t.slug == slug))
                                    .is_some_and(|t| !t.archived && t.side_chat)
                            {
                                let focus = s.panels.pending_focus_side_chat.as_deref()
                                    == Some(slug.as_str());
                                if focus {
                                    s.panels.pending_focus_side_chat = None;
                                }
                                s.open_side_chat_session(&slug, focus, w, cx);
                            }
                        }
                        s.mark_visible_session_notices_read(w);
                        s.mark_inactive_session_notices_read();
                        if previous.library.projects.is_empty() && !s.view.library.projects.is_empty() {
                            for slug in s.ui_state.background_sessions.keys().cloned().collect::<Vec<_>>() {
                                s.open_chat(&slug, w, cx);
                            }
                            s.resume_pending_dispatches(w, cx);
                            s.reconcile_script_terminal_links(cx);
                        }
                        if error.is_none() {
                            s.reconcile_groups(&cmd, &previous.library, w, cx);
                        }
                        if let Some((cleaned_id, msg)) = cleaned_workspace_notice {
                            s.workspace_merged.remove(&cleaned_id);
                            s.worktree_lookup = None;
                            s.push_notice_with(
                                notices::NoticeLevel::Success,
                                Some(
                                    t("Auto-cleaned Merged Workspace", "已自动清理已合并工作区")
                                        .into(),
                                ),
                                msg,
                                None,
                                cx,
                            );
                        }
                        if let Some(workspace_error) = workspace_error_to_push {
                            s.push_notice(notices::NoticeLevel::Error, workspace_error, cx);
                        }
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
                        if matches!(cmd, Command::Refresh) || directory_changed {
                            s.chats.invalidate_file_index();
                        }
                        let defer_open = error.is_none()
                            && s.pending_cli
                                .as_ref()
                                .is_some_and(cli_commands::Pending::defers_open);
                        if error.is_none()
                            && !scheduled
                            && !defer_open
                            && let Command::RunGlobalBot(_, _, slug, _)
                            | Command::CreateSession(_, slug, ..)
                            | Command::ForkSession(_, slug, ..) = &cmd
                        {
                            s.open_chat(slug, w, cx);
                        }
                        if error.is_none() && !scheduled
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
                            s.chat_action(ChatAction::Open(slug.clone()), w, cx);
                            if matches!(
                                cmd,
                                Command::NewSession(..)
                                    | Command::ConfigureSession(..)
                                    | Command::AssignSessionBot(..)
                                    | Command::RunGlobalBot(_, _, _, SessionLaunch::Active | SessionLaunch::CliActive | SessionLaunch::Regular { activate: true })
                            ) && s.active_machine.is_none()
                                && !s.settings.open
                                && s.form.is_none()
                                && s.chats.model_popover_open.as_deref() != Some(slug.as_str())
                            {
                                s.chats.input.focus_handle(cx).focus(w, cx);
                            }
                        }
                        if refresh_git {
                            s.refresh_git_async(cx);
                            if s.panels.open && s.active_side_tab() == Some(SideTab::Review) {
                                s.maybe_auto_fetch_git(false, cx);
                            }
                        }
                        if matches!(
                            cmd,
                            Command::Refresh
                                | Command::NewWorkspace(..)
                                | Command::EditWorkspace(..)
                                | Command::DeleteWorkspace(..)
                                | Command::CleanMergedWorkspace { .. }
                                | Command::CheckoutBranch(..)
                                | Command::CheckoutRemoteBranch(..)
                                | Command::GitFetch(_)
                                | Command::GitPull(_)
                                | Command::GitPush(_)
                                | Command::Commit(..)
                                | Command::QuickCommit(..)
                                | Command::UndoCommit(_)
                        ) {
                            s.refresh_merged_workspaces(true, cx);
                        } else {
                            s.maybe_auto_clean_merged_workspace(cx);
                        }
                        if directory_changed
                            && let Some(files) = &s.panels.files
                        {
                            let visible =
                                s.panels.open && s.active_side_tab() == Some(SideTab::Files);
                            files.update(cx, |tree, cx| tree.set_panel_visible(visible, cx));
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
                        s.drive_notifications(w, cx);
                        s.archive_finished_helpers(cx);
                        s.tick_schedules(w, cx);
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
        this.restore_background_terminals(cx);
        this.run(Command::Refresh, cx);
        this.start_auto_update_check(cx);
        this.start_quota_prewarm(cx);
        this.start_workspace_monitor(window, cx);
        this
    }
    pub(super) fn refresh_git_async(&mut self, cx: &mut Context<Self>) {
        if self.pending_command.is_some() {
            return;
        }
        let Some(dir) = self.view.work_dir.clone().filter(|_| self.view.is_git) else {
            return;
        };
        let project_meta = self.view.library.project().and_then(|p| {
            let ws = p.workspace()?;
            Some((p.dir.clone(), ws.worktree.clone()))
        });
        let preferred_file = self.view.file.clone();
        self.git_refresh_seq = self.git_refresh_seq.wrapping_add(1);
        let seq = self.git_refresh_seq;
        let expected_dir = self.view.work_dir.clone();
        let bg = cx.background_executor().spawn(async move {
            let (project_dir, worktree) = match &project_meta {
                Some((p, w)) => (Some(p.as_path()), w.as_deref()),
                None => (None, None),
            };
            crate::workspace::load_git_snapshot(
                project_dir,
                worktree,
                &dir,
                preferred_file.as_ref(),
            )
        });
        self.git_refresh_task = Some(cx.spawn(async move |this, cx| {
            let snapshot = bg.await;
            let _ = this.update(cx, |s, cx| {
                if s.git_refresh_seq != seq || s.view.work_dir != expected_dir {
                    return;
                }
                s.apply_git_snapshot(snapshot, false, None, cx);
            });
        }));
    }

    fn refresh_git_explicit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.pending_command.is_some() {
            return;
        }
        let Some(dir) = self.view.work_dir.clone().filter(|_| self.view.is_git) else {
            return;
        };
        let project_meta = self.view.library.project().and_then(|p| {
            let ws = p.workspace()?;
            Some((p.dir.clone(), ws.worktree.clone()))
        });
        let preferred_file = self.view.file.clone();
        self.git_refresh_seq = self.git_refresh_seq.wrapping_add(1);
        let seq = self.git_refresh_seq;
        let expected_dir = self.view.work_dir.clone();
        self.pending_command = Some(PendingCommand::GitRefresh);
        cx.notify();
        let bg = cx.background_executor().spawn(async move {
            let (project_dir, worktree) = match &project_meta {
                Some((p, w)) => (Some(p.as_path()), w.as_deref()),
                None => (None, None),
            };
            crate::workspace::load_git_snapshot(
                project_dir,
                worktree,
                &dir,
                preferred_file.as_ref(),
            )
        });
        self.git_refresh_task = Some(cx.spawn_in(w, async move |this, cx| {
            let snapshot = bg.await;
            let _ = this.update_in(cx, |s, w, cx| {
                let cleared_pending = matches!(s.pending_command, Some(PendingCommand::GitRefresh));
                if cleared_pending {
                    s.pending_command = None;
                }
                if s.git_refresh_seq != seq || s.view.work_dir != expected_dir {
                    if cleared_pending {
                        cx.notify();
                    }
                    return;
                }
                s.apply_git_snapshot(snapshot, cleared_pending, Some(w), cx);
            });
        }));
    }

    fn apply_git_snapshot(
        &mut self,
        snapshot: crate::workspace::GitSnapshot,
        cleared_pending: bool,
        w: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Some(workspace_error) = snapshot.workspace_error {
            let error_changed =
                self.view.workspace_error.as_deref() != Some(workspace_error.as_str());
            self.view.workspace_error = Some(workspace_error.clone());
            self.view.clear_git_state();
            self.diff_cache.clear();
            self.diff_loading = false;
            self.set_patch(None, Arc::default(), cx);
            if error_changed {
                self.push_notice(notices::NoticeLevel::Error, workspace_error, cx);
            }
            if let Some(w) = w {
                self.drive_notifications(w, cx);
            }
            cx.notify();
            return;
        }
        self.diff_cache.clear();
        if let Some(file) = &snapshot.file {
            self.diff_cache.insert(file.clone(), snapshot.patch.clone());
        }
        self.diff_loading = false;
        let cleared_workspace_error = self.view.workspace_error.take().is_some();
        let changed = cleared_workspace_error
            || self.view.branch != snapshot.branch
            || self.view.sync != snapshot.sync
            || self.view.can_undo_commit != snapshot.can_undo_commit
            || self.view.branches != snapshot.branches
            || self.view.remote_branches != snapshot.remote_branches
            || self.view.commits != snapshot.commits
            || self.view.head != snapshot.head
            || self.view.files != snapshot.files
            || self.view.file_stats != snapshot.file_stats
            || self.view.file != snapshot.file
            || self.view.patch != snapshot.patch
            || self.view.git_error != snapshot.git_error;
        if changed {
            self.view.branch = snapshot.branch;
            self.view.sync = snapshot.sync;
            self.view.can_undo_commit = snapshot.can_undo_commit;
            self.view.branches = snapshot.branches;
            self.view.remote_branches = snapshot.remote_branches;
            self.view.commits = snapshot.commits;
            self.view.head = snapshot.head;
            self.view.files = snapshot.files;
            self.view.file_stats = snapshot.file_stats;
            self.set_patch(snapshot.file, snapshot.patch, cx);
            self.view.git_error = snapshot.git_error;
            self.review_selected
                .retain(|item| self.view.files.contains(item));
            if !self
                .review_last_checked
                .as_ref()
                .is_some_and(|item| self.view.files.contains(item))
            {
                self.review_last_checked = None;
            }
        }
        if changed || cleared_pending {
            self.finish_failed_cli_creation(cx);
            if let Some(w) = w {
                self.drive_notifications(w, cx);
            }
            self.archive_finished_helpers(cx);
            self.refresh_merged_workspaces(cleared_pending, cx);
            cx.notify();
        }
    }

    fn load_file_diff_async(&mut self, file: crate::git::Change, cx: &mut Context<Self>) {
        let Some(dir) = self.view.work_dir.clone().filter(|_| self.view.is_git) else {
            self.diff_loading = false;
            return;
        };
        let Some((project_dir, worktree)) = self.view.library.project().and_then(|p| {
            let ws = p.workspace()?;
            Some((p.dir.clone(), ws.worktree.clone()))
        }) else {
            self.diff_loading = false;
            return;
        };
        self.diff_load_seq = self.diff_load_seq.wrapping_add(1);
        let seq = self.diff_load_seq;
        let expected_dir = self.view.work_dir.clone();
        let file_for_bg = file.clone();
        let bg = cx.background_executor().spawn(async move {
            crate::workspace::load_file_diff(&project_dir, worktree.as_deref(), &dir, &file_for_bg)
                .map_err(|e| format!("{e:#}"))
        });
        self.diff_load_task = Some(cx.spawn(async move |this, cx| {
            let result = bg.await;
            let _ = this.update(cx, |s, cx| {
                if s.diff_load_seq != seq || s.view.work_dir != expected_dir {
                    return;
                }
                match result {
                    Ok(patch) => {
                        s.diff_cache.insert(file.clone(), patch.clone());
                        if s.view.file.as_ref() == Some(&file) {
                            s.diff_loading = false;
                            s.set_patch(Some(file), patch, cx);
                            s.view.git_error.clear();
                            cx.notify();
                        }
                    }
                    Err(err) => {
                        if s.view.file.as_ref() == Some(&file) {
                            s.diff_loading = false;
                            s.view.git_error = err;
                            cx.notify();
                        }
                    }
                }
            });
        }));
    }

    fn apply_session_extensions(
        &mut self,
        slug: &str,
        selection: Option<yi_engine::extensions::ExtensionSelection>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.tx.is_some() && self.pending_command.is_none(),
            t("Workspace busy", "工作区正忙")
        );
        self.run(
            Command::SetSessionExtensions(slug.to_owned(), selection),
            cx,
        );
        Ok(())
    }

    fn run(&mut self, cmd: Command, cx: &mut Context<Self>) {
        if matches!(cmd, Command::RefreshGit) {
            self.refresh_git_async(cx);
            return;
        }
        if self.pending_command.is_some() {
            return;
        }
        if let Some(tx) = self.tx.clone() {
            let cmd = self.with_archive_results(cmd);
            let refreshing = matches!(cmd, Command::Refresh);
            let pending = if matches!(cmd, Command::RefreshGit) {
                PendingCommand::GitRefresh
            } else if matches!(cmd, Command::GitPull(_)) {
                PendingCommand::GitPull
            } else if matches!(cmd, Command::GitPush(_)) {
                PendingCommand::GitPush
            } else if matches!(cmd, Command::Commit(..) | Command::QuickCommit(..)) {
                PendingCommand::GitCommit
            } else if matches!(cmd, Command::UndoCommit(_)) {
                PendingCommand::GitUndoCommit
            } else if let Command::ConfigureSession(slug, agent) = &cmd {
                PendingCommand::ConfigureSession(slug.clone(), *agent)
            } else if matches!(
                cmd,
                Command::SelectWorkspace(..)
                    | Command::SelectGroup(..)
                    | Command::SelectSession(..)
                    | Command::CloseSession(..)
                    | Command::CloseSessionAvoid(..)
                    | Command::CloseSessionsAvoid(..)
                    | Command::ReorderProject(..)
                    | Command::ReorderWorkspace(..)
                    | Command::ReorderSession(..)
                    | Command::ReorderGlobalBot(..)
                    | Command::ReorderGroup(..)
            ) {
                PendingCommand::Selection
            } else {
                PendingCommand::Operation
            };
            let optimistic_reorder = match &cmd {
                Command::ReorderProject(from, to) => {
                    let ok = self
                        .view
                        .library
                        .reorder_project(*from, *to)
                        .unwrap_or(false);
                    if ok {
                        self.expanded_projects = self
                            .expanded_projects
                            .iter()
                            .filter_map(|&idx| {
                                crate::store::remap_reordered_index(Some(idx), *from, *to)
                            })
                            .collect();
                        self.sync_expanded_projects_state();
                    }
                    ok
                }
                Command::ReorderWorkspace(project, from, to) => self
                    .view
                    .library
                    .reorder_workspace(*project, *from, *to)
                    .unwrap_or(false),
                Command::ReorderSession(ws_id, from_slug, to_slug) => self
                    .view
                    .library
                    .reorder_session(ws_id, from_slug, to_slug)
                    .unwrap_or(false),
                Command::ReorderGlobalBot(from_id, to_id) => self
                    .view
                    .library
                    .reorder_global_bot(*from_id, *to_id)
                    .unwrap_or(false),
                Command::ReorderGroup(from_id, to_id) => self
                    .view
                    .library
                    .reorder_group(*from_id, *to_id)
                    .unwrap_or(false),
                _ => false,
            };
            if optimistic_reorder {
                self.pressed_sidebar_row = None;
            }
            if tx.send(cmd).is_ok() {
                if refreshing && let Some(files) = &self.panels.files {
                    files.update(cx, |tree, cx| tree.refresh(cx));
                }
                self.pending_command = Some(pending);
                if matches!(self.pending_command, Some(PendingCommand::Selection))
                    && !optimistic_reorder
                {
                    return;
                }
            } else {
                let msg = t(
                    "Background worker closed. Please reopen the app.",
                    "后台工作线程已关闭，请重新打开应用",
                )
                .to_string();
                if self.form.as_ref().is_some_and(Form::is_modal) {
                    self.error = Some(msg.clone());
                }
                self.push_notice(notices::NoticeLevel::Error, msg, cx);
            }
        }
        cx.notify();
    }
    fn is_processing(&self) -> bool {
        matches!(
            self.pending_command,
            Some(
                PendingCommand::Operation
                    | PendingCommand::ConfigureSession(..)
                    | PendingCommand::GitRefresh
                    | PendingCommand::GitPull
                    | PendingCommand::GitPush
                    | PendingCommand::GitCommit
                    | PendingCommand::GitUndoCommit
            )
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
        self.form = self.form_backdrop.take();
        self.error = None;
        if !self.settings.open {
            self.focus.focus(w, cx);
        }
        self.mark_visible_session_notices_read(w);
    }

    fn clear_forms(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        self.form_backdrop = None;
        self.error = None;
        if !self.settings.open {
            self.focus.focus(w, cx);
        }
        self.mark_visible_session_notices_read(w);
    }

    fn click(&mut self, cmd: Click, w: &mut Window, cx: &mut Context<Self>) {
        if self.connection.is_some() && self.connected_click(&cmd, w, cx) {
            return;
        }
        match cmd {
            Click::Chat(action) => self.chat_action(action, w, cx),
            Click::Form(f) => {
                if self.pending_command.is_some() || (!self.can_write() && f != Form::AllArchives) {
                    return;
                }
                if f.is_modal() {
                    if let Some(current) = self.form.take()
                        && !current.is_modal()
                    {
                        self.form_backdrop = Some(current);
                    }
                } else {
                    self.form_backdrop = None;
                    self.panels.expanded = false;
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
                            self.form = self.form_backdrop.take();
                            self.push_notice(
                                notices::NoticeLevel::Error,
                                t("Workspace was removed", "工作区已移除"),
                                cx,
                            );
                        }
                        return;
                    }
                    Some(Form::GroupEditor(id)) => {
                        self.begin_group_editor(*id, w, cx);
                        return;
                    }
                    Some(Form::BotEditor(bot)) => {
                        self.begin_bot_editor(*bot, w, cx);
                        return;
                    }
                    Some(Form::ScriptEditor(project, script)) => {
                        self.begin_script_editor(*project, *script, w, cx);
                        return;
                    }
                    Some(Form::ScheduleEditor(id)) => {
                        self.begin_schedule_editor(*id, w, cx);
                        return;
                    }
                    Some(Form::Memory { .. }) => {
                        self.memory_panel.reset(w, cx);
                        self.memory_panel.add_input.focus_handle(cx).focus(w, cx);
                        cx.notify();
                        return;
                    }
                    Some(Form::AllArchives) => {
                        self.archive_modal.reset(w, cx);
                        cx.notify();
                        return;
                    }
                    Some(Form::RenameProject(_, current)) => {
                        let current = current.clone();
                        self.project_name
                            .update(cx, |i, cx| i.set_value(current, w, cx));
                        self.project_name.focus_handle(cx).focus(w, cx);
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
                            | Form::DeleteProject(_)
                            | Form::DeleteWorkspace(_)
                            | Form::DiscardFiles(..)
                            | Form::Schedules
                            | Form::DeleteBot(_)
                            | Form::DeleteGroup(_)
                            | Form::DeleteScript(..)
                            | Form::DeleteSchedule(_)
                    )
                ) {
                    self.focus.focus(w, cx);
                    cx.notify();
                    return;
                }
                self.path.update(cx, |i, cx| i.set_value("", w, cx));
                self.project_name.update(cx, |i, cx| i.set_value("", w, cx));
                self.path.focus_handle(cx).focus(w, cx);
            }
            Click::Cancel => {
                if self.pending_command.is_some() {
                    return;
                }
                self.form = match self.form.take() {
                    Some(form) if form.is_modal() => {
                        self.error = None;
                        self.form_backdrop.take()
                    }
                    _ => {
                        self.error = None;
                        self.form_backdrop = None;
                        None
                    }
                };
                self.worktree_lookup = None;
                self.focus.focus(w, cx);
                self.mark_visible_session_notices_read(w);
            }
            Click::Browse => {
                let paths = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(t("Select Project Directory", "选择项目目录").into()),
                });
                cx.spawn_in(w, async move |this, cx| {
                    let result = paths.await;
                    let _ = this.update_in(cx, |s, w, cx| match result {
                        Ok(Ok(Some(paths))) if !paths.is_empty() => {
                            let selected = &paths[0];
                            s.path.update(cx, |i, cx| {
                                i.set_value(selected.display().to_string(), w, cx)
                            });
                            if s.project_name.read(cx).value().trim().is_empty()
                                && let Some(dir_name) = selected.file_name()
                            {
                                let default_name = dir_name.to_string_lossy().into_owned();
                                s.project_name
                                    .update(cx, |i, cx| i.set_value(default_name, w, cx));
                            }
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
                Some(Form::Delete(session, _)) => {
                    self.submit_command(Command::Delete(session), w, cx)
                }
                Some(Form::RenameProject(project, _)) => {
                    let name = self.project_name.read(cx).value().to_string();
                    if name.trim().is_empty() {
                        self.error =
                            Some(t("Please enter a project name", "请输入项目名称").into());
                        self.project_name.focus_handle(cx).focus(w, cx);
                    } else {
                        self.run(Command::RenameProject(project, name), cx);
                    }
                }
                Some(Form::RenameSession(slug, _)) => {
                    let name = self.workspace_name.read(cx).value().to_string();
                    if name.trim().is_empty() {
                        self.error =
                            Some(t("Please enter a session name", "请输入会话名称").into());
                        self.workspace_name.focus_handle(cx).focus(w, cx);
                    } else {
                        self.run(Command::RenameSession(slug, name), cx);
                    }
                }
                Some(Form::NewBranch(wid)) => {
                    let branch = self.workspace_name.read(cx).value().to_string();
                    if branch.trim().is_empty() {
                        self.error =
                            Some(t("Please enter a branch name", "请输入新分支名称").into());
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
                Some(Form::WorkArea(project)) => self.submit_command(
                    Command::NewWorkspace(
                        project,
                        self.workspace_name.read(cx).value().to_string(),
                        self.checkout.clone(),
                    ),
                    w,
                    cx,
                ),
                Some(Form::EditWorkspace(id)) => self.submit_command(
                    Command::EditWorkspace(
                        id,
                        self.workspace_name.read(cx).value().to_string(),
                        self.checkout.clone(),
                    ),
                    w,
                    cx,
                ),
                Some(Form::DeleteProject(project)) => self.run(Command::DeleteProject(project), cx),
                Some(Form::DeleteWorkspace(id)) => {
                    self.submit_command(Command::DeleteWorkspace(id), w, cx)
                }
                Some(Form::BotEditor(id)) => self.save_bot(id, cx),
                Some(Form::GroupEditor(_)) => self.save_group_editor(cx),
                Some(Form::DeleteGroup(id)) => {
                    if let Err(e) = self.validate_group_change(id, None) {
                        self.error = Some(e.to_string());
                    } else if let Some((ws, _)) = self.view.library.group(id) {
                        self.run(Command::DeleteGroup(ws.id.clone(), id), cx);
                    }
                }
                Some(Form::DeleteBot(id)) => self.run(Command::DeleteGlobalBot(id), cx),
                Some(Form::ScriptEditor(project, script)) => {
                    self.save_script_editor(project, script, cx)
                }
                Some(Form::DeleteScript(project, id)) => {
                    self.run(Command::DeleteProjectScript(project, id), cx)
                }
                Some(Form::ScheduleEditor(id)) => self.save_schedule_editor(id, w, cx),
                Some(Form::DeleteSchedule(id)) => self.delete_schedule_confirmed(id, w, cx),
                Some(Form::Project) => {
                    let path = self.path.read(cx).value();
                    if path.trim().is_empty() {
                        self.error =
                            Some(t("Please select a project directory", "请选择项目目录").into());
                        self.path.focus_handle(cx).focus(w, cx);
                    } else {
                        let name = self.project_name.read(cx).value().trim().to_owned();
                        self.submit_command(
                            Command::Add(
                                PathBuf::from(path.trim()),
                                (!name.is_empty()).then_some(name),
                            ),
                            w,
                            cx,
                        );
                    }
                }
                None | Some(Form::AllArchives | Form::Schedules | Form::Memory { .. }) => {}
            },
            Click::NewSession(project, workspace) => {
                if self.pending_command.is_some() || self.tx.is_none() {
                    return;
                }
                self.panels.expanded = false;
                let Some(agent) = std::iter::once(self.agent)
                    .chain(Agent::ALL)
                    .find(|agent| self.settings.can_use_provider(*agent))
                else {
                    self.push_notice(
                        notices::NoticeLevel::Error,
                        t(
                            "Please enable an available provider in Settings.",
                            "请在设置中启用可用的供应商。",
                        ),
                        cx,
                    );
                    return;
                };
                if let Some(ws_id) = self
                    .view
                    .library
                    .projects
                    .get(project)
                    .and_then(|p| p.workspaces.get(workspace))
                    .map(|ws| ws.id.clone())
                {
                    self.collapsed_workspaces.remove(&ws_id);
                }
                self.form = None;
                self.error = None;
                self.run(Command::NewSession(project, workspace, agent), cx);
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
                    .is_some_and(|t| t.slug == slug && t.agent != agent && t.can_configure())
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
                    .is_some_and(|t| t.slug == slug && t.can_configure() && t.bot_id != bot_id)
                {
                    return;
                }
                self.run(Command::AssignSessionBot(slug, bot_id), cx);
            }
            Click::OpenBot(id) => self.open_or_start_bot_chat(id, w, cx),
            Click::NewBotTopic(id) => self.start_bot_chat(id, cx),
            Click::StartBotInWorkspace(id, ws) => {
                self.collapsed_workspaces.remove(&ws);
                self.start_bot_chat_in_workspace(id, ws, cx);
            }
            Click::InviteBotToActive(id) => self.invite_bot_to_active_thread(id, w, cx),
            Click::NewGroupInWorkspace(ws_id) => {
                if self.pending_command.is_some() || !self.can_write() {
                    return;
                }
                self.collapsed_workspaces.remove(&ws_id);
                self.form_backdrop = None;
                self.panels.expanded = false;
                self.form = Some(Form::GroupEditor(None));
                self.error = None;
                self.begin_group_editor_in(ws_id, None, w, cx);
                return;
            }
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
                self.load_file_diff_async(file, cx);
            }
            Click::ToggleLeftSidebar => {
                if self.is_right_sidebar_expanded() {
                    self.panels.expanded = false;
                    self.left_sidebar_open = true;
                } else {
                    self.left_sidebar_open = !self.left_sidebar_open;
                }
                if !self.left_sidebar_open {
                    self.finish_sidebar_resize();
                    if self.left_resize_focus.is_focused(w) {
                        self.focus.focus(w, cx);
                    }
                }
            }
            Click::ToggleSidebar => {
                let opening = !self.panels.open;
                if opening && let Some(tab) = self.active_side_tab() {
                    self.panels.select(tab);
                }
                self.set_right_open(opening, w, cx);
                if opening {
                    self.activate_side_tab(w, cx, true);
                }
            }
            Click::ToggleRightSidebarExpand => {
                if self.is_right_sidebar_expanded() {
                    self.panels.expanded = false;
                } else {
                    let Some(tab) = self.active_side_tab() else {
                        return;
                    };
                    self.finish_sidebar_resize();
                    if !self.panels.open {
                        self.panels.select(tab);
                        self.set_right_open(true, w, cx);
                        self.activate_side_tab(w, cx, true);
                    }
                    self.panels.expanded = true;
                    if self.sidebar_search.focus_handle(cx).is_focused(w)
                        || self.chats.input.focus_handle(cx).is_focused(w)
                        || self.chats.search_input.focus_handle(cx).is_focused(w)
                        || self.groups.input.focus_handle(cx).is_focused(w)
                    {
                        self.focus.focus(w, cx);
                    }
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
            Click::OpenImagePreview(mut preview) => {
                if !preview.items.is_empty() {
                    gpui::base::TextSelection::end(w, cx);
                    if let Some(mut old) = self.image_preview.take() {
                        old.drop_ephemeral_images(w);
                    }
                    let focus = cx.focus_handle();
                    focus.focus(w, cx);
                    preview.focus = Some(focus);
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
                    preview.reset_view();
                    cx.notify();
                }
            }
            Click::CloseImagePreview => {
                if let Some(mut preview) = self.image_preview.take() {
                    preview.drop_ephemeral_images(w);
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
            Click::ToggleWorkspaceThreadsCollapse(workspace_id) => {
                if !self.collapsed_workspaces.remove(&workspace_id) {
                    self.collapsed_workspaces.insert(workspace_id);
                }
            }
            Click::ToggleWorkspaceThreadsMore(workspace_id) => {
                if !self.expanded_workspace_threads.remove(&workspace_id) {
                    self.expanded_workspace_threads.insert(workspace_id);
                }
            }
            Click::TogglePinSession(slug) => {
                if !self.ui_state.pinned_sessions.remove(&slug) {
                    self.ui_state.pinned_sessions.insert(slug);
                }
                self.schedule_ui_state_save(cx);
            }
            Click::TogglePinGroup(group_id) => {
                if !self.ui_state.pinned_groups.remove(&group_id) {
                    self.ui_state.pinned_groups.insert(group_id);
                }
                self.schedule_ui_state_save(cx);
            }
            Click::SideTab(tab) => {
                if !tab.can_open(&self.view) {
                    return;
                }
                let opening = !self.panels.open;
                self.panels.select(tab);
                self.set_right_open(true, w, cx);
                self.activate_side_tab(w, cx, opening);
            }
            Click::ClosePanel(tab) => {
                cx.stop_propagation();
                let was_active = self.panels.open && self.active_side_tab() == Some(tab);
                self.panels.close(tab);
                if tab == SideTab::Terminal {
                    self.terminal.clear();
                } else if tab == SideTab::Browser {
                    self.browser.hide_all_native();
                }
                if was_active && !self.panels.open {
                    self.set_right_open(false, w, cx);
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
                if matches!(c, Command::RefreshGit) {
                    self.refresh_git_explicit(w, cx);
                } else {
                    self.submit_command(c, w, cx);
                }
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
        if !open && let Some(files) = &self.panels.files {
            files.update(cx, |tree, cx| tree.set_panel_visible(false, cx));
        }
        if !open {
            self.panels.expanded = false;
            self.cancel_browser_annotation(w, cx);
            self.browser.hide_all_native();
        }
        self.panels.open = open;
        if open
            && self.active_side_tab() == Some(SideTab::Files)
            && let Some(files) = &self.panels.files
        {
            files.update(cx, |tree, cx| tree.set_panel_visible(true, cx));
        }
        self.right_anim_seq = self.right_anim_seq.wrapping_add(1);
        if !open
            && (self.terminal.focus.is_focused(w)
                || self.browser.focus.is_focused(w)
                || self.browser.address_input.focus_handle(cx).is_focused(w)
                || self.chats.side_input.focus_handle(cx).is_focused(w))
        {
            self.focus.focus(w, cx);
        }
        if !open {
            self.chats.close_popup_for(acp_chat::ChatSurface::Side);
        }
    }
    fn activate_side_tab(&mut self, w: &mut Window, cx: &mut Context<Self>, defer_review: bool) {
        let tab = self.active_side_tab();
        if self.pending_command.is_some() && tab != Some(SideTab::Files) {
            return;
        }
        if tab != Some(SideTab::Files)
            && let Some(files) = &self.panels.files
        {
            files.update(cx, |tree, cx| tree.set_panel_visible(false, cx));
        }
        if tab != Some(SideTab::Browser) {
            self.cancel_browser_annotation(w, cx);
            self.browser.hide_all_native();
        }
        match tab {
            None => self.focus.focus(w, cx),
            Some(SideTab::SideChat) => {
                self.sync_active_side_chat(w, cx);
                self.focus.focus(w, cx);
            }
            Some(SideTab::Browser) => {
                self.ensure_browser_active_tab(w, cx);
                let address_empty = self
                    .browser
                    .address_input
                    .read(cx)
                    .value()
                    .trim()
                    .is_empty();
                if address_empty {
                    self.browser.address_input.focus_handle(cx).focus(w, cx);
                } else {
                    self.browser.focus.focus(w, cx);
                }
            }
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
                                s.refresh_git_async(cx);
                                s.maybe_auto_fetch_git(false, cx);
                            }
                        });
                    })
                    .detach();
                } else {
                    self.refresh_git_async(cx);
                    self.maybe_auto_fetch_git(false, cx);
                }
            }
            Some(SideTab::Terminal) => {
                self.terminal.focus.focus(w, cx);
                self.ensure_side_terminal(false, cx);
            }
            Some(SideTab::Files) => {
                self.focus.focus(w, cx);
                if let Some(files) = self.ensure_files_tree(w, cx) {
                    files.update(cx, |tree, cx| {
                        tree.set_panel_visible(true, cx);
                        tree.request_tab_reveal();
                    });
                }
            }
            Some(SideTab::SystemFlow) => {
                self.focus.focus(w, cx);
                self.ensure_flow_panel(w, cx);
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
            let sync = crate::git::sync_status(&bg_dir);
            let can_undo_commit = crate::git::can_undo_commit_with_sync(&bg_dir, &sync);
            let remote_branches = crate::git::remote_branches(&bg_dir).unwrap_or_default();
            (sync, can_undo_commit, remote_branches)
        });
        cx.spawn(async move |this, cx| {
            let (sync, can_undo_commit, remote_branches) = bg.await;
            let _ = this.update(cx, |s, cx| {
                if s.review_fetching.as_ref() == Some(&dir) {
                    s.review_fetching = None;
                }
                if s.view.work_dir.as_ref() == Some(&dir) && s.view.is_git {
                    s.view.sync = sync;
                    s.view.can_undo_commit = can_undo_commit;
                    s.view.remote_branches = remote_branches;
                }
                s.refresh_merged_workspaces(true, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn start_workspace_monitor(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                let alive = this.update(cx, |s, cx| {
                    s.release_idle_chats(std::time::Instant::now(), cx);
                    s.refresh_merged_workspaces(false, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn refresh_merged_workspaces(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.connection.is_some() {
            return;
        }
        const SCAN_COOLDOWN: Duration = Duration::from_secs(5);
        let now = std::time::Instant::now();
        if !force
            && self
                .merged_scan_last
                .is_some_and(|last| now.duration_since(last) < SCAN_COOLDOWN)
        {
            return;
        }
        let targets: Vec<(String, PathBuf)> = self
            .view
            .library
            .projects
            .iter()
            .filter(|p| !p.scratch && p.is_git())
            .flat_map(|p| {
                p.workspaces
                    .iter()
                    .filter(|ws| ws.worktree.is_some())
                    .map(move |ws| (ws.id.clone(), ws.directory(p).to_path_buf()))
            })
            .collect();
        if targets.is_empty() {
            if !self.workspace_merged.is_empty() {
                self.workspace_merged.clear();
                cx.notify();
            }
            return;
        }
        self.merged_scan_last = Some(now);
        let bg = cx.background_executor().spawn(async move {
            let mut result = std::collections::HashMap::new();
            for (id, dir) in targets {
                if !dir.is_dir() {
                    continue;
                }
                if let Some(info) = crate::git::merged_branch_info(&dir) {
                    result.insert(id, info);
                }
            }
            result
        });
        self.merged_scan_task = Some(cx.spawn(async move |this, cx| {
            let scanned = bg.await;
            let _ = this.update(cx, |s, cx| {
                let valid_ids: HashSet<&str> = s
                    .view
                    .library
                    .workspaces()
                    .map(|(_, ws)| ws.id.as_str())
                    .collect();
                let filtered: std::collections::HashMap<String, crate::git::MergedBranchInfo> =
                    scanned
                        .into_iter()
                        .filter(|(id, _)| valid_ids.contains(id.as_str()))
                        .collect();
                s.merged_clean_attempted.retain(|(id, branch)| {
                    filtered.get(id).is_some_and(|info| info.branch == *branch)
                });
                let changed = s.workspace_merged != filtered;
                s.workspace_merged = filtered;
                s.maybe_auto_clean_merged_workspace(cx);
                if changed {
                    cx.notify();
                }
            });
        }));
    }

    fn maybe_auto_clean_merged_workspace(&mut self, cx: &mut Context<Self>) {
        if !self.settings.general.auto_clean_merged_workspaces
            || self.pending_command.is_some()
            || self.tx.is_none()
        {
            return;
        }
        let Some((id, branch, base_branch)) = next_auto_clean_candidate(
            &self.view.library,
            &self.workspace_merged,
            &self.merged_clean_attempted,
            |session| self.chats.session_status(session),
        ) else {
            return;
        };
        if let Some((p, w)) = self.view.library.workspace_index(&id)
            && let Some(dir) = self.view.library.projects[p].workspaces[w].worktree.clone()
        {
            self.close_workspace_terminals(&dir);
        }
        self.merged_clean_attempted
            .insert((id.clone(), branch.clone()));
        self.run(
            Command::CleanMergedWorkspace {
                id,
                branch,
                base_branch,
            },
            cx,
        );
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
            .focus_ring(false)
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
            self.is_processing() || !self.can_write(),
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
            .focus_ring(false)
            .disabled(self.is_processing() || !self.can_write())
            .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
    }
    fn form_modal(
        &self,
        form: &Form,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = cx.theme().is_dark();
        let popover = cx.theme().popover;
        let backdrop = Hsla::from(rgba(if dark { 0x050712c8 } else { 0x10182b72 }));
        let busy = self.is_processing();
        let key = form.modal_key();
        let viewport_height = f32::from(window.viewport_size().height);
        let error_reserve = if self.error.is_some() { 52. } else { 0. };
        let max_body_h = if matches!(form, Form::BotEditor(_) | Form::ScheduleEditor(_)) {
            (viewport_height - 80. - error_reserve).max(240.)
        } else {
            (viewport_height * 0.82 - error_reserve).clamp(240.0, 760.0)
        };
        let body = if let Form::Memory { scope } = form {
            let modal_h = (f32::from(window.viewport_size().height) - 110. - error_reserve)
                .clamp(420.0, 640.0);
            self.memory_center_modal(scope, modal_h, window, cx)
                .into_any_element()
        } else if matches!(form, Form::AllArchives) {
            let modal_h = (f32::from(window.viewport_size().height) - 120. - error_reserve)
                .clamp(380.0, 620.0);
            self.archived_sessions_modal(modal_h, cx).into_any_element()
        } else {
            scroll_edges::VerticalScroll::new(
                div()
                    .id("form-modal-scroll")
                    .w_full()
                    .child(self.form_panel(form, window, cx)),
            )
            .max_h(px(max_body_h))
            .scrollbar()
            .into_any_element()
        };

        div()
            .id("form-modal-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_5()
            .bg(backdrop)
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, w, cx| {
                    if !s.is_processing() {
                        s.click(Click::Cancel, w, cx);
                    }
                }),
            )
            .child(
                col()
                    .id("form-modal-card")
                    .role(Role::Dialog)
                    .relative()
                    .w_full()
                    .max_w(form.modal_max_width())
                    .rounded(px(16.))
                    .bg(popover)
                    .border_1()
                    .border_color(surfaces.edge)
                    .shadow(Surfaces::pane_shadow(cx))
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(body)
                    .when_some(self.error.as_ref(), |d, e| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .px_5()
                                .py_3()
                                .border_t_1()
                                .border_color(surfaces.negative.opacity(0.24))
                                .bg(surfaces.negative.opacity(0.08))
                                .child(error_message("command-error", e, cx)),
                        )
                    })
                    .child(
                        div().absolute().top_3().right_3().child(
                            Button::new("form-modal-close")
                                .ghost()
                                .icon(gpui::assets::IconName::X)
                                .size(px(28.))
                                .rounded(px(8.))
                                .accessibility_label(t("Close dialog", "关闭弹窗"))
                                .tooltip(t("Close (Esc)", "关闭（Esc）"))
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.click(Click::Cancel, w, cx);
                                })),
                        ),
                    )
                    .with_animation(
                        ("form-modal-card-enter", key),
                        Animation::new(Duration::from_millis(190)),
                        |el, t| {
                            let ease = 1. - (1. - t).powi(3);
                            el.mt(px(10. * (1. - ease))).opacity(ease)
                        },
                    ),
            )
            .with_animation(
                ("form-modal-backdrop-enter", key),
                Animation::new(Duration::from_millis(150)),
                move |el, t| {
                    let ease = 1. - (1. - t).powi(3);
                    el.bg(backdrop.opacity(backdrop.a * ease))
                },
            )
            .into_any_element()
    }

    fn form_panel(&self, form: &Form, window: &mut Window, cx: &mut Context<Self>) -> Div {
        if matches!(form, Form::GroupEditor(_)) {
            return self.group_editor_panel(window, cx);
        }
        if let Form::WorkArea(project) = form {
            return self.workspace_form(*project, None, cx);
        }
        if let Form::EditWorkspace(id) = form
            && let Some((project, workspace)) = self.view.library.workspace_index(id)
        {
            return self.workspace_form(project, Some(workspace), cx);
        }
        if matches!(form, Form::Schedules) {
            return self.schedules_view(window, cx);
        }
        if let Form::ScheduleEditor(id) = form {
            return self.schedule_editor_form(*id, cx);
        }
        if let Form::BotEditor(bot) = form {
            return self.bot_form(*bot, cx);
        }
        if let Form::ScriptEditor(project, script) = form {
            return self.script_editor_form(*project, *script, cx);
        }
        self.command_form(form, cx)
    }

    fn command_form(&self, form: &Form, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let deletion: Option<(String, SharedString, &'static str)> = match form {
            Form::Delete(_, name) => Some((
                tf!("Delete \"{name}\"?", "删除「{name}」？"),
                t(
                    "Deletes the session record and ends its associated process. Worktrees, Git branches, and written files are preserved.",
                    "删除会话记录并结束关联的进程。工作树、Git 分支和已写入的文件会保留。",
                )
                .into(),
                t("Delete", "确认删除"),
            )),
            Form::DeleteProject(project_index) => self
                .view
                .library
                .projects
                .get(*project_index)
                .filter(|p| !p.scratch)
                .map(|project| {
                    let ws_count = project.workspaces.len();
                    let session_count: usize = project
                        .workspaces
                        .iter()
                        .map(|ws| ws.sessions.len())
                        .sum();
                    let detail: SharedString = if ws_count == 0 && session_count == 0 {
                        t(
                            "Removes this project and its script configurations from the project list. Local project directories, Git worktrees, project memory, and global bots are preserved.",
                            "将从项目列表中移除该项目及其脚本配置。本地项目目录、Git 工作树、项目记忆与全局 Bot 均会保留。",
                        )
                        .into()
                    } else {
                        tf!(
                            "Removes this project from the list and deletes its {ws_count} workspace(s), {session_count} session(s), scripts, and group chat records. Running sessions will stop. Local project directories, Git worktrees, project memory, and global bots are preserved.",
                            "将从项目列表中移除该项目，同时删除其下 {ws_count} 个工作区、{session_count} 个会话及脚本与群聊记录，运行中的会话会结束。本地项目目录、Git 工作树、项目记忆与全局 Bot 均会保留。"
                        )
                        .into()
                    };
                    let project_name = project.name();
                    (
                        tf!(
                            "Delete project \"{project_name}\"?",
                            "删除项目「{project_name}」？"
                        ),
                        detail,
                        t("Delete", "确认删除"),
                    )
                }),
            Form::DeleteWorkspace(id) => self.view.library.workspace_index(id).map(|(p, w)| {
                let workspace = &self.view.library.projects[p].workspaces[w];
                let detail = if workspace.sessions.is_empty() {
                    t(
                        "Project files, Git worktrees, project memory, and global bots are preserved.",
                        "项目文件、Git 工作树、项目记忆与全局 Bot 均会保留。",
                    )
                } else {
                    t(
                        "Sessions and queued messages in this workspace will be deleted, and running sessions will stop. Project files, Git worktrees, project memory, and global bots are preserved.",
                        "此工作区的会话和待发消息将一并删除，运行中的会话会结束。项目文件、Git 工作树、项目记忆与全局 Bot 均会保留。",
                    )
                };
                let ws_name = &workspace.name;
                (
                    tf!(
                        "Delete workspace \"{ws_name}\"?",
                        "删除工作区「{ws_name}」？"
                    ),
                    detail.into(),
                    t("Delete", "确认删除"),
                )
            }),
            Form::DeleteGroup(id) => self.view.library.group(*id).map(|(_, group)| {
                let group_name = &group.name;
                (
                    tf!(
                        "Delete group chat \"{group_name}\"?",
                        "删除群聊「{group_name}」？"
                    ),
                    t(
                        "Deletes the group chat history and member sessions. Global bots and project files are preserved.",
                        "将删除群聊记录和成员的专属会话，保留全局 Bot 和项目文件。",
                    )
                    .into(),
                    t("Delete", "确认删除"),
                )
            }),
            Form::DeleteBot(id) => self.view.library.global_bot(*id).map(|bot| {
                let bot_name = &bot.name;
                (
                    tf!("Delete bot \"{bot_name}\"?", "删除 Bot「{bot_name}」？"),
                    t(
                        "Deletes the bot configuration and its private conversation memory. Global memory, project memory, and running sessions are preserved.",
                        "删除 Bot 配置并清理其专属对话记忆。全局记忆、项目记忆与已运行的会话均会保留。",
                    )
                    .into(),
                    t("Delete", "确认删除"),
                )
            }),
            Form::DeleteScript(project, id) => self
                .view
                .library
                .projects
                .get(*project)
                .and_then(|p| p.script(*id))
                .map(|script| {
                    let script_name = &script.name;
                    (
                        tf!(
                            "Delete script \"{script_name}\"?",
                            "删除脚本「{script_name}」？"
                        ),
                        t(
                            "Removes this script from the current project configuration only. Running terminals and project files are unaffected.",
                            "仅从当前项目配置中移除该脚本，不会影响已运行的终端或项目文件。",
                        )
                        .into(),
                        t("Delete", "确认删除"),
                    )
                }),
            Form::DeleteSchedule(id) => self.schedules.store.get(*id).map(|task| {
                let task_name = &task.name;
                (
                    tf!(
                        "Delete scheduled task \"{task_name}\"?",
                        "删除定时任务「{task_name}」？"
                    ),
                    t(
                        "Removes this scheduled task and its run history. Previously triggered sessions, group chats, and messages are preserved.",
                        "将移除该定时任务及其执行记录。之前已触发创建的会话、群聊和消息均会保留。",
                    )
                    .into(),
                    t("Delete", "确认删除"),
                )
            }),
            Form::DiscardFiles(_, files) if files.len() == 1 => {
                let file = &files[0];
                let file_path = &file.path;
                Some((
                    tf!(
                        "Discard unstaged changes in \"{file_path}\"?",
                        "丢弃「{file_path}」的未暂存改动？"
                    ),
                    if file.area == Area::Untracked {
                        t(
                            "This file is untracked. Discarding it will permanently delete it from disk.",
                            "该文件尚未跟踪，丢弃后将直接从磁盘删除且无法恢复。",
                        )
                    } else {
                        t(
                            "Restores this file via Git to the last staged/committed version. Local unstaged changes will be lost.",
                            "将使用 Git 恢复该文件到上次暂存/提交的版本，本地未暂存修改将丢失。",
                        )
                    }
                    .into(),
                    t("Discard", "确认丢弃"),
                ))
            }
            _ => None,
        };
        if let Some((title, detail, confirm_label)) = deletion {
            return col()
                .gap_4()
                .p_5()
                .child(div().pr_8().child(heading(title)))
                .child(hint(detail, cx))
                .child(
                    row()
                        .justify_end()
                        .border_t_1()
                        .border_color(surfaces.line)
                        .pt_3()
                        .gap_2()
                        .child(self.button(
                            "cancel-delete",
                            t("Cancel", "取消"),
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
        if let Form::DiscardFiles(_, files) = form
            && files.len() > 1
        {
            let file_count = files.len();
            let untracked_count = files.iter().filter(|f| f.area == Area::Untracked).count();
            let detail = if untracked_count > 0 {
                tf!(
                    "Discards changes in {file_count} selected files ({untracked_count} untracked will be permanently deleted from disk). This cannot be undone.",
                    "将丢弃选中的 {file_count} 个文件（其中 {untracked_count} 个未跟踪文件将从磁盘直接删除），此操作无法恢复。"
                )
            } else {
                tf!(
                    "Restores {file_count} selected files via Git to the last staged/committed version. Local unstaged changes will be lost.",
                    "将使用 Git 恢复选中的 {file_count} 个文件到上次暂存/提交的版本，本地未暂存修改将丢失。"
                )
            };
            return col()
                .gap_4()
                .p_5()
                .child(div().pr_8().child(heading(tf!(
                    "Discard changes in {file_count} files?",
                    "批量丢弃 {file_count} 个文件的改动？"
                ))))
                .child(hint(detail, cx))
                .child(
                    scroll_edges::VerticalScroll::new(
                        col()
                            .id("discard-batch-files")
                            .p_2p5()
                            .gap_1()
                            .children(files.iter().map(|file| {
                                hint(format!("{} · {}", file.area.title(), file.path), cx)
                            })),
                    )
                    .scrollbar()
                    .max_h(px(160.))
                    .rounded(px(10.))
                    .bg(surfaces.inset)
                    .border_1()
                    .border_color(surfaces.line),
                )
                .child(
                    row()
                        .justify_end()
                        .border_t_1()
                        .border_color(surfaces.line)
                        .pt_3()
                        .gap_2()
                        .child(self.button(
                            "cancel-discard-batch",
                            t("Cancel", "取消"),
                            Click::Cancel,
                            self.is_processing(),
                            cx,
                        ))
                        .child(
                            self.action(
                                "confirm-discard-batch",
                                t("Discard All", "确认批量丢弃"),
                                Click::Save,
                                cx,
                            )
                            .danger(),
                        ),
                );
        }
        if let Form::RenameProject(project_index, _) = form {
            let dir_hint = self
                .view
                .library
                .projects
                .get(*project_index)
                .map(|p| dunce::simplified(&p.dir).display().to_string());
            return col()
                .gap_4()
                .p_5()
                .child(
                    div()
                        .pr_8()
                        .child(heading(t("Rename Project", "重命名项目"))),
                )
                .when_some(dir_hint, |d, dir| {
                    d.child(readonly_form_field(
                        "rename-project-dir",
                        t("Project Directory", "项目目录"),
                        dir,
                        gpui::assets::IconName::Folder,
                        &surfaces,
                        cx,
                    ))
                })
                .child(
                    col()
                        .gap_1p5()
                        .child(hint(t("Project Name", "项目名称"), cx))
                        .child(
                            Input::new(&self.project_name)
                                .h(px(ACTION_HEIGHT))
                                .aria_label(t("Project Name", "项目名称"))
                                .disabled(self.is_processing()),
                        ),
                )
                .child(
                    row()
                        .justify_end()
                        .border_t_1()
                        .border_color(surfaces.line)
                        .pt_3()
                        .gap_2()
                        .child(self.button(
                            "cancel-rename-project",
                            t("Cancel", "取消"),
                            Click::Cancel,
                            self.is_processing(),
                            cx,
                        ))
                        .child(self.action(
                            "save-rename-project",
                            t("Save", "保存"),
                            Click::Save,
                            cx,
                        )),
                );
        }
        if matches!(form, Form::RenameSession(_, _)) {
            return col()
                .gap_4()
                .p_5()
                .child(
                    div()
                        .pr_8()
                        .child(heading(t("Rename Session", "重命名会话"))),
                )
                .child(
                    col()
                        .gap_1p5()
                        .child(hint(t("Session Name", "会话名称"), cx))
                        .child(
                            Input::new(&self.workspace_name)
                                .h(px(ACTION_HEIGHT))
                                .aria_label(t("Session Name", "会话名称"))
                                .disabled(self.is_processing()),
                        ),
                )
                .child(
                    row()
                        .justify_end()
                        .border_t_1()
                        .border_color(surfaces.line)
                        .pt_3()
                        .gap_2()
                        .child(self.button(
                            "cancel-rename-session",
                            t("Cancel", "取消"),
                            Click::Cancel,
                            self.is_processing(),
                            cx,
                        ))
                        .child(self.action(
                            "save-rename-session",
                            t("Save", "保存"),
                            Click::Save,
                            cx,
                        )),
                );
        }
        if matches!(form, Form::NewBranch(_)) {
            let branch = &self.view.branch;
            return col()
                .gap_4()
                .p_5()
                .child(
                    div()
                        .pr_8()
                        .child(heading(t("New Git Branch", "新建 Git 分支"))),
                )
                .child(
                    col()
                        .gap_1p5()
                        .child(hint(
                            tf!(
                                "Create and switch from branch {branch}",
                                "基于当前分支 {branch} 创建并切换"
                            ),
                            cx,
                        ))
                        .child(
                            Input::new(&self.workspace_name)
                                .h(px(ACTION_HEIGHT))
                                .aria_label(t("New Branch Name", "新分支名称"))
                                .disabled(self.is_processing()),
                        ),
                )
                .child(
                    row()
                        .justify_end()
                        .border_t_1()
                        .border_color(surfaces.line)
                        .pt_3()
                        .gap_2()
                        .child(self.button(
                            "cancel-new-branch",
                            t("Cancel", "取消"),
                            Click::Cancel,
                            self.is_processing(),
                            cx,
                        ))
                        .child(self.action(
                            "save-new-branch",
                            t("Create & Switch", "创建并切换"),
                            Click::Save,
                            cx,
                        )),
                );
        }
        col()
            .gap_4()
            .p_5()
            .child(
                div()
                    .pr_8()
                    .child(heading(t("Add Local Project", "添加本地项目"))),
            )
            .child(
                col()
                    .gap_1p5()
                    .child(hint(t("Project Directory", "项目目录"), cx))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.path)
                                        .h(px(ACTION_HEIGHT))
                                        .aria_label(t("Project Directory", "项目目录")),
                                ),
                            )
                            .child(
                                self.button(
                                    "browse",
                                    t("Browse…", "浏览…"),
                                    Click::Browse,
                                    self.is_processing(),
                                    cx,
                                )
                                .icon(IconName::FolderOpen),
                            ),
                    ),
            )
            .child(
                col()
                    .gap_1p5()
                    .child(hint(t("Project Name", "项目名称"), cx))
                    .child(
                        Input::new(&self.project_name)
                            .h(px(ACTION_HEIGHT))
                            .aria_label(t("Project Name", "项目名称"))
                            .disabled(self.is_processing()),
                    ),
            )
            .child(
                row()
                    .justify_end()
                    .border_t_1()
                    .border_color(surfaces.line)
                    .pt_3()
                    .gap_2()
                    .child(self.button(
                        "cancel-form",
                        t("Cancel", "取消"),
                        Click::Cancel,
                        self.is_processing(),
                        cx,
                    ))
                    .child(
                        self.action("commit-form", t("Add Project", "添加项目"), Click::Save, cx)
                            .icon(IconName::Plus),
                    ),
            )
    }
    fn empty_workspace(&self, cx: &Context<Self>) -> Div {
        if let Some(message) = self
            .connection
            .as_ref()
            .and_then(|c| c.empty_message(&self.view))
        {
            return col()
                .flex_1()
                .justify_center()
                .items_center()
                .p_4()
                .child(hint(message, cx));
        }
        let v = &self.view;
        let (title, detail, label, action, icon) = match (v.library.selected, v.library.project()) {
            (Some(p), Some(project))
                if project.scratch
                    && let Some(workspace) = project.selected =>
            {
                (
                    t("Start a New Conversation", "开始新对话"),
                    t(
                        "Choose an agent to start chatting.",
                        "选择智能体，开始一段对话。",
                    ),
                    t("New Conversation", "新建对话"),
                    Click::NewSession(p, workspace),
                    gpui::assets::IconName::MessageSquare,
                )
            }
            (Some(p), Some(project)) if project.workspace().is_none() => (
                t("Create a Workspace", "创建工作区"),
                t(
                    "Create a workspace for this project before starting a session.",
                    "先为项目创建工作区，再在其中新建会话。",
                ),
                t("New Workspace", "新建工作区"),
                Click::Form(Form::WorkArea(p)),
                gpui::assets::IconName::FolderPlus,
            ),
            (Some(p), Some(project)) if let Some(workspace) = project.selected => (
                t("Start a New Session", "开始新会话"),
                t(
                    "Start chatting with an agent in this workspace.",
                    "在当前工作区开始与智能体对话。",
                ),
                t("New Session", "新建会话"),
                Click::NewSession(p, workspace),
                gpui::assets::IconName::MessageSquare,
            ),
            _ => (
                t("Open a Local Project", "打开本地项目"),
                t(
                    "Select a project directory to create a workspace.",
                    "选择项目目录后创建工作区。",
                ),
                t("Add Project", "添加项目"),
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
/// Attaches a 1px rounded tree branch connector (`├─` / `╰─`) to a `relative()`
/// container. Renders the curved elbow inside a `2x`-sized `rounded_bl(radius)`
/// box clipped to `(width, branch_y + 1px)` so GPUI's `min(w, h) / 2` quad
/// radius clamp never flattens larger corner radii. Non-last rows continue the
/// vertical trunk from the 50%-departure tangent point so translucent lines
/// avoid double-alpha darkening above the bend while remaining continuous below.
fn with_rounded_tree_connector(
    container: Div,
    left: Pixels,
    branch_y: Pixels,
    width: Pixels,
    radius: Pixels,
    color: Hsla,
    is_last: bool,
) -> Div {
    let elbow_h = branch_y + px(1.);
    let r = f32::from(radius)
        .min(f32::from(width))
        .min(f32::from(elbow_h));
    let inner_w = f32::from(width).max(r * 2. + 2.);
    let inner_h = f32::from(elbow_h).max(r * 2. + 2.);
    let handoff_dy = (r - 0.25).max(0.).sqrt();
    let trunk_top = elbow_h - px(r) + px(handoff_dy);
    container
        .child(
            div()
                .absolute()
                .left(left)
                .top_0()
                .w(width)
                .h(elbow_h)
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .bottom_0()
                        .w(px(inner_w))
                        .h(px(inner_h))
                        .border_l_1()
                        .border_b_1()
                        .border_color(color)
                        .rounded_bl(px(r)),
                ),
        )
        .when(!is_last, |d| {
            d.child(
                div()
                    .absolute()
                    .left(left)
                    .top(trunk_top)
                    .bottom_0()
                    .w(px(1.))
                    .bg(color),
            )
        })
}
const ANTIGRAVITY_ICON_SVG: &[u8] = include_bytes!("../assets/icons/antigravity.svg");
const CODEX_ICON_SVG: &[u8] = include_bytes!("../assets/icons/codex.svg");
const OPENCODE_ICON_SVG: &[u8] = include_bytes!("../assets/icons/opencode.svg");
const CODEBUDDY_ICON_SVG: &[u8] = include_bytes!("../assets/icons/codebuddy.svg");
const PI_ICON_SVG: &[u8] = include_bytes!("../assets/icons/pi.svg");
const VSCODE_ICON_SVG: &[u8] = include_bytes!("../assets/icons/vscode.svg");
const ZED_ICON_SVG: &[u8] = include_bytes!("../assets/icons/zed.svg");
const CURSOR_ICON_SVG: &[u8] = include_bytes!("../assets/icons/cursor.svg");
const WINDSURF_ICON_SVG: &[u8] = include_bytes!("../assets/icons/windsurf.svg");
const INTELLIJ_ICON_SVG: &[u8] = include_bytes!("../assets/icons/intellij.svg");
const PYCHARM_ICON_SVG: &[u8] = include_bytes!("../assets/icons/pycharm.svg");
const SUN_ICON_SVG: &[u8] = include_bytes!("../assets/icons/sun.svg");
const MOON_ICON_SVG: &[u8] = include_bytes!("../assets/icons/moon.svg");
const GROUP_CHAT_ICON_SVG: &[u8] = include_bytes!("../assets/icons/group-chat.svg");

fn sun_icon() -> Icon {
    Icon::empty().data(SUN_ICON_SVG)
}

fn moon_icon() -> Icon {
    Icon::empty().data(MOON_ICON_SVG)
}

pub(super) fn group_chat_icon() -> Icon {
    Icon::empty().data(GROUP_CHAT_ICON_SVG)
}

fn agent_icon(agent: Agent, cx: &App) -> Icon {
    let svg = match agent {
        Agent::CodexChat => CODEX_ICON_SVG,
        Agent::AntigravityChat => ANTIGRAVITY_ICON_SVG,
        Agent::OpenCodeChat => OPENCODE_ICON_SVG,
        Agent::CodeBuddyChat => CODEBUDDY_ICON_SVG,
        Agent::PiChat => PI_ICON_SVG,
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
fn readonly_form_field(
    id: impl Into<ElementId>,
    label: &'static str,
    value: String,
    icon: gpui::assets::IconName,
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    let tip = value.clone();
    col().gap_1p5().child(hint(label, cx)).child(
        row()
            .id(id)
            .role(Role::Label)
            .aria_label(tf!("{label}: {value}", "{label}：{value}"))
            .h(px(ACTION_HEIGHT))
            .px_3()
            .gap_2()
            .rounded(cx.theme().radius)
            .bg(surfaces.inset)
            .border_1()
            .border_color(surfaces.line)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .cursor_default()
            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
            .child(
                Icon::new(icon)
                    .with_size(px(14.))
                    .text_color(cx.theme().muted_foreground)
                    .flex_shrink_0(),
            )
            .child(div().flex_1().min_w_0().truncate().child(value)),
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
const TOOLTIP_MIN_WIDTH: f32 = 220.;
const TOOLTIP_MAX_WIDTH: f32 = 380.;
const TOOLTIP_MAX_CHARS: usize = 420;

fn tooltip_max_width(window: &Window) -> Pixels {
    px((f32::from(window.viewport_size().width) - 48.).clamp(TOOLTIP_MIN_WIDTH, TOOLTIP_MAX_WIDTH))
}

struct TrackedTooltip {
    #[cfg(windows)]
    id: u64,
    #[cfg(windows)]
    owner: Option<isize>,
    content: TooltipContent,
}

impl TrackedTooltip {
    fn build_view(content: TooltipContent, _window: &Window, cx: &mut App) -> AnyView {
        cx.new(|_| Self {
            #[cfg(windows)]
            id: {
                static NEXT_TOOLTIP_ID: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(1);
                NEXT_TOOLTIP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            #[cfg(windows)]
            owner: browser_pane::owner_hwnd_raw(_window),
            content,
        })
        .into()
    }
}

impl Render for TrackedTooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(windows)]
        let (id, owner) = (self.id, self.owner);
        let max_w = tooltip_max_width(window);
        let radius = cx.theme().radius;
        let body = match &self.content {
            TooltipContent::Text(text) => div()
                .max_w(max_w)
                .min_w_0()
                .whitespace_normal()
                .overflow_hidden()
                .child(text.clone())
                .into_any_element(),
            TooltipContent::Element(builder) => div()
                .max_w(max_w)
                .min_w_0()
                .whitespace_normal()
                .overflow_hidden()
                .child(builder(window, cx))
                .into_any_element(),
        };
        let tooltip = div().debug_selector(|| "tooltip-popup".into());
        #[cfg(windows)]
        let tooltip = tooltip.on_children_prepainted(move |bounds, window, _| {
            if let (Some(owner), Some(pill_bounds)) = (owner, bounds.first().copied()) {
                browser_pane::update_tooltip_cutout(
                    owner,
                    id,
                    pill_bounds,
                    radius,
                    window.scale_factor(),
                );
            }
        });
        tooltip.child(
            gpui::base::Tooltip::new("tooltip-popup")
                .h_flex()
                .font_family(cx.theme().font_family.clone())
                .m_3()
                .bg(cx.theme().tokens.popover)
                .text_color(cx.theme().popover_foreground)
                .border_1()
                .border_color(cx.theme().border)
                .shadow_md()
                .rounded(radius)
                .justify_between()
                .py_0p5()
                .px_2()
                .text_sm()
                .gap_3()
                .child(body),
        )
    }
}

#[cfg(windows)]
impl Drop for TrackedTooltip {
    fn drop(&mut self) {
        if let Some(owner) = self.owner {
            browser_pane::clear_tooltip_cutout(owner, self.id);
        }
    }
}

fn wrapped_tooltip(text: impl Into<SharedString>, window: &mut Window, cx: &mut App) -> AnyView {
    let raw = text.into();
    let text: SharedString = if raw.chars().count() > TOOLTIP_MAX_CHARS {
        format!(
            "{}…",
            raw.chars().take(TOOLTIP_MAX_CHARS).collect::<String>()
        )
        .into()
    } else {
        raw
    };
    TrackedTooltip::build_view(TooltipContent::Text(text), window, cx)
}

type TooltipBuilder = dyn Fn(&mut Window, &mut App) -> AnyElement;

enum TooltipContent {
    Text(SharedString),
    Element(Box<TooltipBuilder>),
}

/// App-wide Tooltip wrapper so every `Tooltip::new(...)` / `Tooltip::element(...)`
/// automatically enforces the unified max width and line wrapping.
struct Tooltip {
    content: TooltipContent,
}

impl Tooltip {
    fn new(text: impl Into<SharedString>) -> Self {
        Self {
            content: TooltipContent::Text(text.into()),
        }
    }

    #[allow(dead_code)]
    fn element<E, F>(builder: F) -> Self
    where
        E: IntoElement,
        F: Fn(&mut Window, &mut App) -> E + 'static,
    {
        Self {
            content: TooltipContent::Element(Box::new(move |window, cx| {
                builder(window, cx).into_any_element()
            })),
        }
    }

    fn build(self, window: &mut Window, cx: &mut App) -> AnyView {
        match self.content {
            TooltipContent::Text(text) => wrapped_tooltip(text, window, cx),
            TooltipContent::Element(builder) => {
                TrackedTooltip::build_view(TooltipContent::Element(builder), window, cx)
            }
        }
    }
}

/// App-wide `Input` wrapper over `gpui-component`'s `Input`:
/// 1. Clears default `py(8px)` padding so single-line inputs do not bloat past
///    their target height at larger font sizes.
/// 2. Routes `.h(...)` through `Styled` (`style.size.height`) instead of
///    `KitInput::h`, which only applies to multi-line editors and silently
///    ignored explicit heights on single-line inputs.
#[derive(IntoElement)]
struct Input {
    inner: KitInput,
}

impl Input {
    fn new(state: &Entity<InputState>) -> Self {
        Self {
            inner: KitInput::new(state).py_0(),
        }
    }

    fn h(mut self, height: impl Into<Length>) -> Self {
        self.inner.style().size.height = Some(height.into());
        self
    }

    fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.inner = self.inner.aria_label(label);
        self
    }

    fn disabled(mut self, disabled: bool) -> Self {
        self.inner = self.inner.disabled(disabled);
        self
    }

    fn appearance(mut self, appearance: bool) -> Self {
        self.inner = self.inner.appearance(appearance);
        self
    }

    fn cleanable(mut self, cleanable: bool) -> Self {
        self.inner = self.inner.cleanable(cleanable);
        self
    }

    fn mask_toggle(mut self) -> Self {
        self.inner = self.inner.mask_toggle();
        self
    }

    fn prefix(mut self, prefix: impl IntoElement) -> Self {
        self.inner = self.inner.prefix(prefix);
        self
    }
}

impl Styled for Input {
    fn style(&mut self) -> &mut StyleRefinement {
        self.inner.style()
    }
}

impl Sizable for Input {
    fn with_size(mut self, size: impl Into<gpui::component::Size>) -> Self {
        self.inner = self.inner.with_size(size);
        self
    }
}

impl RenderOnce for Input {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.inner
    }
}

/// App-wide Button wrapper so every `Button::tooltip(...)` uses `wrapped_tooltip`
/// instead of gpui-component's unbounded single-line tooltip.
#[derive(IntoElement)]
struct Button {
    inner: KitButton,
    tooltip: Option<SharedString>,
}

impl Button {
    fn new(id: impl Into<ElementId>) -> Self {
        Self {
            inner: KitButton::new(id),
            tooltip: None,
        }
    }

    fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.inner = self.inner.label(label);
        self
    }

    fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.inner = self.inner.icon(icon.into());
        self
    }

    fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.inner = self.inner.accessibility_label(label);
        self
    }

    #[allow(dead_code)]
    fn accessibility_id(mut self, id: impl Into<SharedString>) -> Self {
        self.inner = self.inner.accessibility_id(id);
        self
    }

    fn compact(mut self) -> Self {
        self.inner = self.inner.compact();
        self
    }

    fn outline(mut self) -> Self {
        self.inner = self.inner.outline();
        self
    }

    fn loading(mut self, loading: bool) -> Self {
        self.inner = self.inner.loading(loading);
        self
    }

    #[allow(dead_code)]
    fn tab_index(mut self, tab_index: isize) -> Self {
        self.inner = self.inner.tab_index(tab_index);
        self
    }

    #[allow(dead_code)]
    fn track_focus(mut self, focus_handle: &FocusHandle) -> Self {
        self.inner = self.inner.track_focus(focus_handle);
        self
    }

    #[allow(dead_code)]
    fn dropdown_caret(mut self, dropdown_caret: bool) -> Self {
        self.inner = self.inner.dropdown_caret(dropdown_caret);
        self
    }

    #[allow(dead_code)]
    fn toggled(mut self, toggled: bool) -> Self {
        self.inner = self.inner.toggled(toggled);
        self
    }

    fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.inner = self.inner.on_click(handler);
        self
    }

    #[allow(dead_code)]
    fn on_hover(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.inner = self.inner.on_hover(handler);
        self
    }
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        self.inner.style()
    }
}

impl ParentElement for Button {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.inner.extend(elements);
    }
}

impl InteractiveElement for Button {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.inner.interactivity()
    }
}

impl Disableable for Button {
    fn disabled(mut self, disabled: bool) -> Self {
        self.inner = self.inner.disabled(disabled);
        self
    }
}

impl FocusableExt for Button {
    fn focus_ring(mut self, enabled: bool) -> Self {
        self.inner = self.inner.focus_ring(enabled);
        self
    }

    fn is_focus_ring_enabled(&self) -> bool {
        self.inner.is_focus_ring_enabled()
    }
}

impl Selectable for Button {
    fn selected(mut self, selected: bool) -> Self {
        self.inner = self.inner.selected(selected);
        self
    }

    fn is_selected(&self) -> bool {
        self.inner.is_selected()
    }

    fn open(mut self, open: bool) -> Self {
        self.inner = self.inner.open(open);
        self
    }

    fn is_open(&self) -> bool {
        self.inner.is_open()
    }
}

impl Sizable for Button {
    fn with_size(mut self, size: impl Into<gpui::component::Size>) -> Self {
        self.inner = self.inner.with_size(size);
        self
    }

    fn prepare_for_toolbar(self) -> Self {
        self.ghost().compact()
    }
}

impl ButtonVariants for Button {
    fn with_variant(mut self, variant: ButtonVariant) -> Self {
        self.inner = self.inner.with_variant(variant);
        self
    }
}

impl DropdownMenu for Button {}

impl RenderOnce for Button {
    fn render(mut self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        if let Some(tip) = self.tooltip {
            self.inner
                .interactivity()
                .tooltip(move |window, cx| wrapped_tooltip(tip.clone(), window, cx));
        }
        self.inner
    }
}

fn truncated_label(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    font_size: Pixels,
    font_weight: FontWeight,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    struct LabelMeasureCache {
        text: SharedString,
        font_family: SharedString,
        font_size: Pixels,
        font_weight: FontWeight,
        natural_width: Pixels,
        truncated: bool,
    }

    let id = id.into();
    let text = text.into();
    let single_line: SharedString = if text.contains('\n') {
        text.replace('\n', " ").into()
    } else {
        text.clone()
    };
    let font_family = cx.theme().font_family.clone();
    let fg = cx.theme().foreground;
    let measure = |window: &mut Window,
                   line: SharedString,
                   family: SharedString,
                   size: Pixels,
                   weight: FontWeight| {
        let run = TextRun {
            len: line.len(),
            font: Font {
                family,
                weight,
                ..Default::default()
            },
            color: fg,
            ..Default::default()
        };
        window
            .text_system()
            .shape_line(line, size, &[run], None)
            .width
    };
    let cache = window.use_keyed_state((id.clone(), "truncated"), cx, |window, _| {
        let natural_width = measure(
            window,
            single_line.clone(),
            font_family.clone(),
            font_size,
            font_weight,
        );
        LabelMeasureCache {
            text: single_line.clone(),
            font_family: font_family.clone(),
            font_size,
            font_weight,
            natural_width,
            truncated: false,
        }
    });
    let needs_remeasure = {
        let current = cache.read(cx);
        current.text != single_line
            || current.font_family != font_family
            || current.font_size != font_size
            || current.font_weight != font_weight
    };
    if needs_remeasure {
        let natural_width = measure(
            window,
            single_line.clone(),
            font_family.clone(),
            font_size,
            font_weight,
        );
        cache.update(cx, |state, _| {
            state.text = single_line;
            state.font_family = font_family;
            state.font_size = font_size;
            state.font_weight = font_weight;
            state.natural_width = natural_width;
        });
    }
    let (natural_width, is_truncated) = {
        let state = cache.read(cx);
        (state.natural_width, state.truncated)
    };
    div()
        .on_children_prepainted(move |bounds, window, cx| {
            let box_w = bounds.first().map_or(px(0.), |b| b.size.width);
            let next = box_w > px(0.) && natural_width > box_w + px(1.);
            if cache.read(cx).truncated != next {
                let cache = cache.clone();
                window.on_next_frame(move |_, cx| {
                    cache.update(cx, |state, cx| {
                        state.truncated = next;
                        cx.notify();
                    });
                });
            }
        })
        .id(id)
        .min_w_0()
        .when(is_truncated, |d| {
            let tip = text.clone();
            d.tooltip(move |window, cx| wrapped_tooltip(tip.clone(), window, cx))
        })
        .child(
            div()
                .w_full()
                .line_height(relative(1.45))
                .truncate()
                .child(text),
        )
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
fn loading_bars(ink: Hsla, scale: f32) -> impl IntoElement {
    row().h(px(28. * scale)).gap(px(4. * scale)).with_animation(
        "loading-bars",
        Animation::new(Duration::from_millis(1500)).repeat(),
        move |bars, t| {
            bars.children((0..4).map(|i| {
                let wave = 0.5 + 0.5 * ((t - i as f32 * 0.13) * std::f32::consts::TAU).cos();
                div()
                    .w(px(4. * scale))
                    .h(px((8. + 16. * wave) * scale))
                    .rounded_full()
                    .bg(ink)
                    .opacity(0.4 + 0.6 * wave)
            }))
        },
    )
}
fn connection_indicator(status: &str, dark: bool, cx: &App) -> Div {
    let ink = if dark && !cx.theme().is_dark() {
        cx.theme().ring.blend(gpui::white().opacity(0.45))
    } else {
        cx.theme().ring
    };
    col()
        .gap_2p5()
        .items_center()
        .child(loading_bars(ink, 1.))
        .child(hint(status.to_owned(), cx).when(dark, |d| d.text_color(rgb(0xc3c8cf))))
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
            Self::Minimize => t("Minimize", "最小化"),
            Self::Maximize => t("Maximize", "最大化"),
            Self::Restore => t("Restore", "还原"),
            Self::Close => t("Close", "关闭"),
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
                .pl(px(TITLE_BAR_INSET))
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
                                .when(!is_macos && window.is_fullscreen(), |this| this.pl_3())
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

const SIDEBAR_ICON_BOX: f32 = 16.;
const SIDEBAR_ICON_FRAME_W: f32 = 15.;
const SIDEBAR_ICON_FRAME_H: f32 = 12.5;
const SIDEBAR_ICON_STROKE: f32 = 1.35;
const SIDEBAR_ICON_RADIUS: f32 = 2.8;
const SIDEBAR_ICON_DIVIDER_W: f32 = 1.25;
const SIDEBAR_ICON_CLOSED_OFFSET: f32 = 3.5;
const SIDEBAR_ICON_OPEN_OFFSET: f32 = 5.6;

#[derive(Clone, Copy, Debug)]
struct SidebarIconRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Clone, Copy, Debug)]
struct SidebarIconBar {
    rect: SidebarIconRect,
    radius: f32,
    opacity: f32,
}

#[derive(Clone, Copy, Debug)]
struct SidebarToggleIconGeometry {
    frame: SidebarIconRect,
    divider: SidebarIconRect,
    divider_opacity: f32,
    pane_fill: Option<(SidebarIconRect, Corners<Pixels>, f32)>,
    bars: [Option<SidebarIconBar>; 2],
}

impl SidebarToggleIconGeometry {
    fn compute(side: SidebarSide, progress: f32) -> Self {
        let motion = progress.clamp(-0.12, 1.12);
        let alpha = progress.clamp(0., 1.);
        let frame_x = (SIDEBAR_ICON_BOX - SIDEBAR_ICON_FRAME_W) * 0.5;
        let frame_y = (SIDEBAR_ICON_BOX - SIDEBAR_ICON_FRAME_H) * 0.5;
        let frame = SidebarIconRect {
            x: frame_x,
            y: frame_y,
            w: SIDEBAR_ICON_FRAME_W,
            h: SIDEBAR_ICON_FRAME_H,
        };

        let divider_offset = SIDEBAR_ICON_CLOSED_OFFSET
            + (SIDEBAR_ICON_OPEN_OFFSET - SIDEBAR_ICON_CLOSED_OFFSET) * motion;
        let divider_x = match side {
            SidebarSide::Left => frame_x + divider_offset,
            SidebarSide::Right => {
                frame_x + SIDEBAR_ICON_FRAME_W - divider_offset - SIDEBAR_ICON_DIVIDER_W
            }
        };
        let divider = SidebarIconRect {
            x: divider_x,
            y: frame_y + 0.85,
            w: SIDEBAR_ICON_DIVIDER_W,
            h: SIDEBAR_ICON_FRAME_H - 1.7,
        };
        let divider_opacity = 0.80 + 0.20 * alpha;

        let pane_inset = 0.9;
        let pane_fill = (alpha > 0.005).then(|| {
            let (x, w, corners) = match side {
                SidebarSide::Left => {
                    let left = frame_x + pane_inset;
                    let right = divider_x + 0.35;
                    (
                        left,
                        (right - left).max(0.),
                        Corners {
                            top_left: px(2.0),
                            bottom_left: px(2.0),
                            top_right: px(0.),
                            bottom_right: px(0.),
                        },
                    )
                }
                SidebarSide::Right => {
                    let left = divider_x + SIDEBAR_ICON_DIVIDER_W - 0.35;
                    let right = frame_x + SIDEBAR_ICON_FRAME_W - pane_inset;
                    (
                        left,
                        (right - left).max(0.),
                        Corners {
                            top_left: px(0.),
                            bottom_left: px(0.),
                            top_right: px(2.0),
                            bottom_right: px(2.0),
                        },
                    )
                }
            };
            (
                SidebarIconRect {
                    x,
                    y: frame_y + pane_inset,
                    w,
                    h: SIDEBAR_ICON_FRAME_H - pane_inset * 2.,
                },
                corners,
                0.24 * alpha,
            )
        });

        let (slot_left, slot_right) = match side {
            SidebarSide::Left => (frame_x + SIDEBAR_ICON_STROKE, divider_x),
            SidebarSide::Right => (
                divider_x + SIDEBAR_ICON_DIVIDER_W,
                frame_x + SIDEBAR_ICON_FRAME_W - SIDEBAR_ICON_STROKE,
            ),
        };
        let slot_w = (slot_right - slot_left).max(0.);
        let bar_h = 1.1;
        let bar_specs = [
            (frame_y + 4.35, 2.2_f32, 0.12_f32),
            (frame_y + 7.05, 1.65_f32, 0.24_f32),
        ];
        let bars = bar_specs.map(|(y, target_w, delay)| {
            let t = ((alpha - delay) / (1. - delay)).clamp(0., 1.);
            if t <= 0.005 {
                return None;
            }
            let max_w = (slot_w - 1.2).max(0.);
            let w = (target_w * (0.35 + 0.65 * t)).min(max_w);
            if w <= 0.2 {
                return None;
            }
            let slide = (1. - t) * 0.6;
            let x = match side {
                SidebarSide::Left => slot_left + 1.0 - slide,
                SidebarSide::Right => slot_right - 1.0 - w + slide,
            };
            Some(SidebarIconBar {
                rect: SidebarIconRect { x, y, w, h: bar_h },
                radius: bar_h * 0.5,
                opacity: 0.76 * t,
            })
        });

        Self {
            frame,
            divider,
            divider_opacity,
            pane_fill,
            bars,
        }
    }
}

#[derive(IntoElement)]
struct SidebarToggleIcon {
    id: ElementId,
    side: SidebarSide,
    open: bool,
}

impl SidebarToggleIcon {
    fn new(id: impl Into<ElementId>, side: SidebarSide, open: bool) -> Self {
        Self {
            id: id.into(),
            side,
            open,
        }
    }
}

impl RenderOnce for SidebarToggleIcon {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let progress = spring(
            self.id,
            if self.open { 1.0_f32 } else { 0.0_f32 },
            SIDEBAR_ICON_SPRING,
            window,
            cx,
        );
        let geom = SidebarToggleIconGeometry::compute(self.side, progress);
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let fg = window.text_style().color;
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                let to_bounds = |r: SidebarIconRect| {
                    Bounds::new(point(px(ox + r.x), px(oy + r.y)), size(px(r.w), px(r.h)))
                };

                if let Some((rect, corners, opacity)) = geom.pane_fill {
                    let mut quad = gpui::fill(to_bounds(rect), fg.opacity(opacity));
                    quad.corner_radii = corners;
                    window.paint_quad(quad);
                }

                for bar in geom.bars.into_iter().flatten() {
                    let mut quad = gpui::fill(to_bounds(bar.rect), fg.opacity(bar.opacity));
                    quad.corner_radii = Corners::all(px(bar.radius));
                    window.paint_quad(quad);
                }

                window.paint_quad(gpui::fill(
                    to_bounds(geom.divider),
                    fg.opacity(geom.divider_opacity),
                ));

                window.paint_quad(gpui::quad(
                    to_bounds(geom.frame),
                    Corners::all(px(SIDEBAR_ICON_RADIUS)),
                    transparent_black(),
                    gpui::Edges::all(px(SIDEBAR_ICON_STROKE)),
                    fg,
                    BorderStyle::Solid,
                ));
            },
        )
        .flex_shrink_0()
        .size(px(SIDEBAR_ICON_BOX))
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
                self.detected_editors
                    .iter()
                    .find(|editor| editor.kind == kind)
            })
            .or_else(|| self.detected_editors.first());
        let pill_label = match primary {
            Some(editor) => {
                let name = editor.name;
                tf!("Open in {name}", "在 {name} 中打开")
            }
            None => t("Open in Editor", "在编辑器中打开").into(),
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
            .on_click(cx.listener(move |s, event: &ClickEvent, window, cx| {
                let Some(dir) = work_dir.clone() else {
                    return;
                };
                let editors = s.detected_editors.clone();
                let weak = weak.clone();
                s.show_menu_at(event.position(), window, cx, move |mut menu| {
                    for editor in editors {
                        let exe = editor.exe;
                        let kind = editor.kind;
                        let editor_name = editor.name;
                        let label = tf!("Open in {editor_name}", "在 {editor_name} 中打开");
                        let dir = dir.clone();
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
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(tip_label.clone()).build(w, cx)
                                    })
                                    .when(is_zh(), |r| {
                                        r.child("在")
                                            .child(editor_icon(kind).with_size(px(15.)))
                                            .child("中打开")
                                    })
                                    .when(!is_zh(), |r| {
                                        r.child("Open in")
                                            .child(editor_icon(kind).with_size(px(15.)))
                                    })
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
                                            let _ = cx.update(|_, cx| {
                                                notices::push_global_notice(
                                                    notices::NoticeLevel::Error,
                                                    tf!(
                                                        "{label} failed ({err:#})",
                                                        "{label}失败（{err:#}）"
                                                    ),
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
                        menu.label(t("No editors available", "没有可用的编辑器"))
                    } else {
                        menu
                    }
                });
            }))
    }

    fn sidebar_toggle(&self, side: SidebarSide, cx: &Context<Self>) -> Button {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let open = match side {
            SidebarSide::Left => self.left_sidebar_open && !self.is_right_sidebar_expanded(),
            SidebarSide::Right => self.panels.open,
        };
        let (id, icon_id, label, action) = match (side, open) {
            (SidebarSide::Left, true) => (
                "toggle-left-sidebar",
                "left-sidebar-toggle-icon",
                t("Collapse Left Sidebar", "收起左侧栏"),
                Click::ToggleLeftSidebar,
            ),
            (SidebarSide::Left, false) => (
                "toggle-left-sidebar",
                "left-sidebar-toggle-icon",
                t("Expand Left Sidebar", "展开左侧栏"),
                Click::ToggleLeftSidebar,
            ),
            (SidebarSide::Right, true) => (
                "toggle-right-sidebar",
                "right-sidebar-toggle-icon",
                t("Collapse Right Sidebar", "收起右侧栏"),
                Click::ToggleSidebar,
            ),
            (SidebarSide::Right, false) => (
                "toggle-right-sidebar",
                "right-sidebar-toggle-icon",
                t("Expand Right Sidebar", "展开右侧栏"),
                Click::ToggleSidebar,
            ),
        };
        let disabled = side == SidebarSide::Right && (self.is_processing() || self.tx.is_none());
        Button::new(id)
            .ghost()
            .size(px(32.))
            .px_0()
            .rounded(px(9.))
            .when(!disabled, |b| b.text_color(surfaces.soft))
            .toggled(open)
            .child(SidebarToggleIcon::new(icon_id, side, open))
            .accessibility_label(label)
            .tooltip(if side == SidebarSide::Left {
                tf!("{label} (Ctrl+B)", "{label}（Ctrl+B）")
            } else {
                label.to_owned()
            })
            .disabled(disabled)
            .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
    }

    pub(super) fn in_schedule_view(&self) -> bool {
        matches!(
            self.form
                .as_ref()
                .filter(|f| !f.is_modal())
                .or(self.form_backdrop.as_ref()),
            Some(Form::Schedules)
        )
    }

    fn title_bar(&self, brand_width: f32, window: &Window, cx: &Context<Self>) -> AppTitleBar {
        // Keep the traffic lights inside the brand column so the sidebar toggle stays aligned.
        let logo_inset = if cfg!(target_os = "macos") && !window.is_fullscreen() {
            80. - TITLE_BAR_INSET + 3.
        } else {
            3.
        };
        let v = &self.view;
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let p = v.library.project();
        let workspace = v.library.workspace();
        let in_schedule_view = self.in_schedule_view();
        let in_group = v.library.selected_group().is_some();
        let scheduled_session = (!in_schedule_view)
            .then(|| v.library.session().filter(|s| s.is_scheduled()))
            .flatten();
        let project_workspace = p.filter(|p| !p.scratch && !in_schedule_view).and(workspace);
        let standalone_bot = (!in_schedule_view && !in_group && scheduled_session.is_none())
            .then(|| {
                p.filter(|p| p.scratch)
                    .and(workspace)
                    .and_then(|w| w.session())
                    .and_then(|session| session.bot_id)
                    .and_then(|id| v.library.global_bot(id))
            })
            .flatten();
        let title = if in_schedule_view {
            self.schedule_view
                .selected
                .and_then(|id| self.schedules.store.get(id))
                .or_else(|| self.schedules.store.tasks().first())
                .map(|task| task.name.clone())
                .unwrap_or_else(|| t("All Tasks", "全部任务").into())
        } else if let Some(session) = scheduled_session {
            self.schedule_task_for_session(session)
                .map(|t| t.name.clone())
                .unwrap_or_else(|| t("Schedules", "定时任务").into())
        } else if project_workspace.is_some() {
            workspace
                .map(|w| w.name.clone())
                .or_else(|| p.map(|p| p.name()))
                .unwrap_or_else(|| t("Chat", "对话").into())
        } else {
            v.library
                .selected_group()
                .and_then(|id| v.library.group(id))
                .map(|(_, group)| group.name.clone())
                .or_else(|| standalone_bot.map(|bot| bot.name.clone()))
                .or_else(|| workspace.map(|w| w.name.clone()))
                .or_else(|| p.map(|p| p.name()))
                .unwrap_or_else(|| t("Chat", "对话").into())
        };
        let parent_crumb: Option<(gpui::assets::IconName, String)> = if in_schedule_view {
            Some((
                gpui::assets::IconName::Clock,
                t("Schedules", "定时任务").into(),
            ))
        } else if let Some(session) = scheduled_session {
            self.schedule_task_for_session(session).map(|_| {
                (
                    gpui::assets::IconName::Clock,
                    t("Schedules", "定时任务").into(),
                )
            })
        } else {
            p.filter(|p| workspace.is_some() && !p.scratch)
                .map(|p| (gpui::assets::IconName::FolderOpen, p.name()))
        };
        let location = v.work_dir.as_deref().map_or(String::new(), |dir| {
            dunce::simplified(dir).display().to_string()
        });
        let branch_label = if !v.branch.is_empty() {
            &v.branch
        } else {
            t("Local", "本地")
        };
        let branch_tip = if workspace.is_some_and(|w| w.worktree.is_some()) {
            format!("Worktree · {branch_label}\n{location}")
        } else {
            format!("{branch_label}\n{location}")
        };
        let branch_aria = SharedString::from(tf!(
            "Current branch · {branch_label}",
            "当前分支 · {branch_label}"
        ));
        let update_button = self.titlebar_update_button(&surfaces, cx);
        let compact_pending = navigation::pending_queue_button_compact(
            f32::from(window.viewport_size().width),
            brand_width,
            update_button.is_some(),
        );
        AppTitleBar::new()
            .controls_divider(true)
            .child(
                row()
                    .flex_shrink_0()
                    .min_w(px(brand_width))
                    .justify_between()
                    .pl(px(logo_inset))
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
                    .when_some(parent_crumb, |d, (crumb_icon, name)| {
                        d.child(
                            Icon::new(crumb_icon)
                                .with_size(px(16.))
                                .text_color(surfaces.soft),
                        )
                        .child({
                            let tip = name.clone();
                            div()
                                .id("titlebar-project-name")
                                .occlude()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(surfaces.soft)
                                .max_w(px(180.))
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
                        Icon::new(if in_schedule_view || scheduled_session.is_some() {
                            gpui::assets::IconName::Clock
                        } else if standalone_bot.is_some() {
                            gpui::assets::IconName::Bot
                        } else if p.is_some_and(|p| p.scratch) {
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
                        d.child(div().w(px(1.)).h(px(12.)).mx_1().bg(surfaces.line))
                            .child(
                                row()
                                    .id("workspace-branch")
                                    .occlude()
                                    .role(Role::Label)
                                    .aria_label(branch_aria.clone())
                                    .aria_value(branch_aria)
                                    .gap_1()
                                    .text_xs()
                                    .font_family(mono_font(cx))
                                    .text_color(surfaces.sub)
                                    .max_w(px(160.))
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(branch_tip.clone()).build(w, cx)
                                    })
                                    .child(
                                        Icon::new(gpui::assets::IconName::GitBranch)
                                            .with_size(px(13.)),
                                    )
                                    .child(
                                        div().min_w_0().truncate().child(branch_label.to_owned()),
                                    ),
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
                    .children(self.machine_switcher(cx))
                    .children(self.pending_queue_button(&surfaces, compact_pending, cx))
                    .children(update_button)
                    .child(self.open_in_editor(cx))
                    .child(div().w(px(1.)).h(px(18.)).mx_0p5().bg(surfaces.line))
                    .child(self.sidebar_toggle(SidebarSide::Right, cx)),
            )
    }

    fn save_ui_state_now(&mut self) {
        if self.connection.is_some() {
            return;
        }
        self.ui_state_save_task = None;
        let _ = self.ui_state.save(&self.ui_state_dir);
    }

    fn schedule_ui_state_save(&mut self, cx: &mut Context<Self>) {
        if self.connection.is_some() {
            return;
        }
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
        if self.connection.is_some() {
            return;
        }
        let Some(slug) = acp_chat::task(&self.view).map(|t| t.slug.clone()) else {
            return;
        };
        let text = self.chats.input.read(cx).value().to_string();
        if self.ui_state.set_draft(&slug, &text) {
            self.schedule_ui_state_save(cx);
        }
    }

    fn init_tray_watcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::unbounded::<crate::tray::TrayEvent>();
        if !crate::tray::start(&self.ui_state_dir, tx) {
            return;
        }
        self.tray_enabled = true;
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let updated = this.update_in(cx, |s, w, cx| match event {
                    crate::tray::TrayEvent::Open => s.restore_from_tray(w, cx),
                    crate::tray::TrayEvent::Quit => s.quit_workbench(w, cx),
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn save_ui_state_snapshot(
        &mut self,
        window: &Window,
        cx: &Context<Self>,
        capture_bounds: bool,
    ) {
        if capture_bounds {
            self.ui_state.window_bounds =
                SavedWindowBounds::from_gpui(window.window_bounds(), self.ui_state.window_bounds);
        }
        if let Some(slug) = acp_chat::task(&self.view).map(|t| t.slug.clone()) {
            let text = self.chats.input.read(cx).value().to_string();
            self.ui_state.set_draft(&slug, &text);
        }
        self.sync_expanded_projects_state();
        self.ui_state.browser = self.browser.export_state();
        self.ui_state_save_task = None;
    }

    fn handle_window_close_request(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.tray_enabled && !self.exiting {
            self.hide_to_tray(window, cx);
            return false;
        }
        let closed = self.flush_ui_state_on_close(window, cx);
        if closed {
            crate::tray::shutdown();
        }
        closed
    }

    fn hide_to_tray(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.save_ui_state_snapshot(window, cx, !self.hidden_to_tray);
        let _ = self.ui_state.save(&self.ui_state_dir);
        self.browser.hide_all_native();
        self.hidden_to_tray = true;
        #[cfg(windows)]
        if let Some(hwnd) = browser_pane::owner_hwnd_raw(window) {
            crate::tray::hide_window(hwnd);
        }
    }

    pub(super) fn restore_from_tray(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hidden_to_tray = false;
        crate::notify::bring_main_window_to_front();
        window.activate_window();
        cx.activate(true);
        cx.notify();
    }

    fn quit_workbench(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(connection) = &self.connection {
            if let Some(owner) = &connection.owner {
                let _ = owner.update(cx, |s, cx| s.quit_workbench(window, cx));
            } else {
                cx.quit();
            }
            return;
        }
        if self.exiting {
            return;
        }
        self.exiting = true;
        let was_hidden = self.hidden_to_tray;
        self.hidden_to_tray = false;
        self.terminate_all_on_exit(window, cx, !was_hidden);
        crate::tray::shutdown();
        cx.quit();
    }

    fn terminate_all_on_exit(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        capture_bounds: bool,
    ) {
        self.save_ui_state_snapshot(window, cx, capture_bounds);
        self.shutdown_chats_for_exit();
        self.ui_state.background_terminals.clear();
        let _ = self.ui_state.save(&self.ui_state_dir);
        self.finish_terminal_shutdown(false);
        self.browser.shutdown();
    }

    fn flush_ui_state_on_close(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        self.save_ui_state_snapshot(window, cx, !self.hidden_to_tray);
        let (keep_terminals, previous_terminals) = self.prepare_terminal_shutdown();
        if let Err(error) = self.detach_chats() {
            self.ui_state.background_terminals = previous_terminals;
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!(
                    "Failed to save background sessions: {error:#}",
                    "保存后台会话失败：{error:#}"
                ),
                cx,
            );
            return false;
        }
        self.finish_terminal_shutdown(keep_terminals);
        self.browser.shutdown();
        true
    }

    fn left_sidebar_max(viewport: f32, right_mounted: bool) -> f32 {
        let right = if right_mounted {
            RIGHT_SIDEBAR_MIN + SIDEBAR_HANDLE
        } else {
            0.
        };
        (viewport
            - 2. * PANEL_GAP
            - 2. * ACTIVITY_BAR_RESERVE
            - SIDEBAR_HANDLE
            - CENTER_MIN
            - right)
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

    /// Inner horizontal span available across the workspace panes, independent of
    /// left-sidebar open/closed state so toggling the left sidebar does not jitter
    /// or reflow the right sidebar.
    fn right_sidebar_span(viewport: f32) -> f32 {
        (viewport - 2. * PANEL_GAP - 2. * ACTIVITY_BAR_RESERVE - SIDEBAR_HANDLE).max(1.)
    }

    fn right_sidebar_ratio_for(width: f32, viewport: f32) -> f32 {
        (width / Self::right_sidebar_span(viewport))
            .clamp(RIGHT_SIDEBAR_RATIO_MIN, RIGHT_SIDEBAR_RATIO_MAX)
    }

    fn right_sidebar_split_space(viewport: f32, left_reserved: f32) -> f32 {
        (viewport - 2. * PANEL_GAP - left_reserved - ACTIVITY_BAR_RESERVE - SIDEBAR_HANDLE).max(0.)
    }

    fn right_sidebar_max(viewport: f32, left_reserved: f32) -> f32 {
        (Self::right_sidebar_split_space(viewport, left_reserved) - CENTER_MIN)
            .max(RIGHT_SIDEBAR_MIN)
    }

    fn resolve_right_sidebar_width(
        preview_width: Option<f32>,
        saved_ratio: Option<f32>,
        legacy_px: Option<f32>,
        viewport: f32,
        left_reserved: f32,
    ) -> f32 {
        let max = Self::right_sidebar_max(viewport, left_reserved);
        let default_w = (viewport * 0.32).clamp(352.0, 440.0);
        let desired = preview_width
            .or_else(|| {
                if let Some(ratio) = saved_ratio.filter(|r| r.is_finite() && *r > 0.) {
                    let ratio = ratio.clamp(RIGHT_SIDEBAR_RATIO_MIN, RIGHT_SIDEBAR_RATIO_MAX);
                    return Some((Self::right_sidebar_span(viewport) * ratio).round());
                }
                legacy_px.filter(|w| w.is_finite() && *w > 0.).map(|w| {
                    let split = Self::right_sidebar_split_space(viewport, left_reserved);
                    w.min((split * LEGACY_RIGHT_SIDEBAR_MAX_SHARE).max(RIGHT_SIDEBAR_MIN))
                })
            })
            .unwrap_or(default_w);
        desired.clamp(RIGHT_SIDEBAR_MIN, max)
    }

    fn right_sidebar_width(
        &self,
        work_dir: Option<&PathBuf>,
        viewport: f32,
        left_reserved: f32,
    ) -> f32 {
        let widths = &self.settings.sidebar_widths;
        let saved_ratio = match work_dir {
            Some(dir) => widths.right_ratios.get(dir).copied(),
            None => widths.right_global_ratio,
        };
        let legacy_px = match work_dir {
            Some(dir) => widths.right.get(dir).copied(),
            None => widths.right_global,
        };
        Self::resolve_right_sidebar_width(
            self.sidebar_preview_width(SidebarSide::Right),
            saved_ratio,
            legacy_px,
            viewport,
            left_reserved,
        )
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
            SidebarSide::Right => match &self.view.work_dir {
                Some(dir) => {
                    if let Some(width) = width {
                        widths.right.insert(dir.clone(), width) != Some(width)
                    } else {
                        widths.right.remove(dir).is_some()
                    }
                }
                None => std::mem::replace(&mut widths.right_global, width) != width,
            },
        };
        if changed && self.tx.is_some() {
            self.settings.save_sidebar_widths();
        }
    }

    fn set_right_sidebar_ratio(&mut self, ratio: Option<f32>) {
        let ratio = ratio
            .filter(|r| r.is_finite() && *r > 0.)
            .map(|r| r.clamp(RIGHT_SIDEBAR_RATIO_MIN, RIGHT_SIDEBAR_RATIO_MAX));
        let widths = &mut self.settings.sidebar_widths;
        let changed = match &self.view.work_dir {
            Some(dir) => {
                let legacy_removed = widths.right.remove(dir).is_some();
                let ratio_changed = if let Some(ratio) = ratio {
                    widths.right_ratios.insert(dir.clone(), ratio) != Some(ratio)
                } else {
                    widths.right_ratios.remove(dir).is_some()
                };
                legacy_removed || ratio_changed
            }
            None => {
                let legacy_removed = widths.right_global.take().is_some();
                let ratio_changed =
                    std::mem::replace(&mut widths.right_global_ratio, ratio) != ratio;
                legacy_removed || ratio_changed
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
        match drag.side {
            SidebarSide::Left => {
                if let Some(width) = drag.preview_width {
                    self.set_sidebar_width(SidebarSide::Left, Some(width));
                }
            }
            SidebarSide::Right => {
                if let Some(ratio) = drag.preview_ratio {
                    self.set_right_sidebar_ratio(Some(ratio));
                }
            }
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
                        match side {
                            SidebarSide::Left => s.set_sidebar_width(SidebarSide::Left, None),
                            SidebarSide::Right => s.set_right_sidebar_ratio(None),
                        }
                    } else {
                        s.sidebar_resize = Some(SidebarResize {
                            side,
                            start_x: event.position.x,
                            start_width: width,
                            preview_width: None,
                            preview_ratio: None,
                        });
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .role(Role::Splitter)
            .aria_label(match side {
                SidebarSide::Left => t("Resize Left Sidebar", "调整左侧栏宽度"),
                SidebarSide::Right => t("Resize Right Sidebar", "调整右侧栏宽度"),
            })
            .aria_value(format!("{width:.0}"))
            .when(side == SidebarSide::Left, |d| {
                d.aria_description(t(
                    "Use Left and Right arrow keys to resize",
                    "使用左、右方向键调整宽度",
                ))
                .track_focus(&self.left_resize_focus)
                .focus_visible(|style| style.bg(active.opacity(0.22)))
                .on_key_down(cx.listener(
                    move |s, event: &KeyDownEvent, w, cx| {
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
                    },
                ))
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
// Unlike use_keyed_state, this keeps a view's frame notifications local.
// Its lifetime is still tied to the element being mounted.
fn local_view<T: 'static>(
    id: impl Into<ElementId>,
    window: &mut Window,
    cx: &mut App,
    init: impl FnOnce(&mut Window, &mut Context<T>) -> T,
) -> Entity<T> {
    window.with_global_id(id.into(), |id, window| {
        window.with_element_state(id, |previous: Option<Entity<T>>, window| {
            let view = previous.unwrap_or_else(|| cx.new(|cx| init(window, cx)));
            (view.clone(), view)
        })
    })
}

fn center_pane(surfaces: &Surfaces, window: &mut Window, cx: &mut App) -> Div {
    effects::glass_pane(
        col().flex_1().min_w_0().min_h_0(),
        "pane-frost-center",
        surfaces.content,
        surfaces,
        window,
        cx,
    )
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.settings.open {
            self.browser.hide_all_native();
            if window.focused(cx).is_none() {
                self.settings.focus.focus(window, cx);
            }
            return self.settings_page(window, cx).into_any_element();
        }
        if let Some(active) = &self.active_machine {
            return div()
                .id(("machine", active.entity_id()))
                .size_full()
                .child(active.clone())
                .into_any_element();
        }
        if window.focused(cx).is_none() {
            self.focus.focus(window, cx);
        }
        if let Some(slug) = acp_chat::task(&self.view).map(|session| session.slug.clone()) {
            self.chats.sync_collaboration_rows(&slug);
            if self.chats.search_needs_update(&slug) {
                self.update_chat_search(0, cx);
            }
        }
        let viewport_w = f32::from(window.viewport_size().width);
        let left_progress = spring(
            "left-sidebar-drawer",
            if self.left_sidebar_open { 1. } else { 0. },
            SIDEBAR_SPRING,
            window,
            cx,
        )
        .clamp(0.0_f32, 1.);
        let drawer_id = self
            .view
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
        let toast_progress =
            self.toast_animation_progress("operation-notice-toast-spring", window, cx);
        let browser_surface_allowed = self.browser_surface_allowed(right_progress);
        self.reconcile_browser_visibility(browser_surface_allowed, window, cx);
        let v = &self.view;
        let group = v
            .library
            .active_group()
            .and_then(|id| v.library.group(id))
            .map(|(_, g)| g);
        let chat = acp_chat::task(v);
        let right_expanded = self.is_right_sidebar_expanded();
        if let Some(files) = &self.panels.files {
            files.update(cx, |tree, cx| {
                if tree.panel_expanded != right_expanded {
                    tree.panel_expanded = right_expanded;
                    cx.notify();
                }
            });
        }
        let right_mounted = self.panels.open || right_progress > 0.;
        let left_width = self.left_sidebar_width(viewport_w, right_mounted);
        let left_full_extent = left_width + SIDEBAR_HANDLE;
        let left_extent = if right_expanded {
            0.
        } else {
            left_full_extent * left_progress
        };
        let brand_min = ACTIVITY_BAR_RESERVE + 150.;
        let brand_open = ACTIVITY_BAR_RESERVE + left_full_extent;
        let brand_width = if right_expanded {
            brand_min
        } else {
            brand_min + (brand_open - brand_min) * left_progress
        };
        let left_reserved = ACTIVITY_BAR_RESERVE
            + if !right_expanded && (self.left_sidebar_open || left_progress > 0.) {
                left_full_extent
            } else {
                0.
            };
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let full_drawer_w =
            (viewport_w - 2. * PANEL_GAP - 2. * ACTIVITY_BAR_RESERVE).max(RIGHT_SIDEBAR_MIN);
        let drawer_w = self.right_sidebar_width(v.work_dir.as_ref(), viewport_w, left_reserved);
        let right_extent = (drawer_w + SIDEBAR_HANDLE) * right_progress;
        let center_width =
            (viewport_w - 2. * PANEL_GAP - 2. * ACTIVITY_BAR_RESERVE - left_extent - right_extent)
                .max(240.);
        let transcript_width = transcript_width_for_center(center_width - 2.);
        let in_inline_view = self.in_schedule_view();
        let in_scheduled_session = v
            .library
            .session()
            .is_some_and(|session| session.is_scheduled());
        let project_workspace = v
            .library
            .project()
            .filter(|p| !p.scratch && !in_inline_view && !in_scheduled_session)
            .and_then(|p| p.workspace());
        let show_center_header =
            !in_inline_view && (project_workspace.is_some() || group.is_some() || chat.is_some());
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
                let (width, preview_ratio) = match drag.side {
                    SidebarSide::Left => (
                        (drag.start_width + delta).clamp(
                            LEFT_SIDEBAR_MIN,
                            Self::left_sidebar_max(viewport, s.panels.open),
                        ),
                        None,
                    ),
                    SidebarSide::Right => {
                        let left = ACTIVITY_BAR_RESERVE
                            + if s.left_sidebar_open {
                                s.left_sidebar_width(viewport, true) + SIDEBAR_HANDLE
                            } else {
                                0.
                            };
                        let clamped = (drag.start_width - delta)
                            .clamp(RIGHT_SIDEBAR_MIN, Self::right_sidebar_max(viewport, left));
                        (
                            clamped,
                            (clamped != drag.start_width)
                                .then(|| Self::right_sidebar_ratio_for(clamped, viewport)),
                        )
                    }
                };
                s.sidebar_resize = Some(SidebarResize {
                    preview_width: (width != drag.start_width).then_some(width),
                    preview_ratio,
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
            .on_action(cx.listener(|s, _: &ShowAbout, w, cx| s.open_about_settings(w, cx)))
            .on_action(cx.listener(|s, _: &QuitWorkbench, w, cx| s.quit_workbench(w, cx)))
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
            .on_action(cx.listener(|s, _: &ToggleLeftSidebar, w, cx| {
                s.click(Click::ToggleLeftSidebar, w, cx);
            }))
            .on_action(cx.listener(|s, _: &ToggleRightSidebarExpand, w, cx| {
                if !s.settings.open
                    && !s.form.as_ref().is_some_and(Form::is_modal)
                    && !s.is_processing()
                {
                    s.click(Click::ToggleRightSidebarExpand, w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &OpenSettings, w, cx| {
                if s.tx.is_some() || s.connection.is_some() {
                    s.open_settings_dialog(w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &Changes, w, cx| {
                if !s.view.is_git {
                    return;
                }
                if s.panels.open && s.active_side_tab() == Some(SideTab::Review) {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::Review), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &OpenTerminalPanel, w, cx| {
                if s.panels.open && s.active_side_tab() == Some(SideTab::Terminal) {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::Terminal), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &OpenFilesPanel, w, cx| {
                if s.panels.open && s.active_side_tab() == Some(SideTab::Files) {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::Files), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &OpenSideChat, w, cx| {
                if s.panels.open && s.active_side_tab() == Some(SideTab::SideChat) {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::SideChat), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &OpenBrowserPanel, w, cx| {
                if s.panels.open && s.active_side_tab() == Some(SideTab::Browser) {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::Browser), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &OpenSystemFlowPanel, w, cx| {
                if !SideTab::SystemFlow.can_open(&s.view) {
                    return;
                }
                if s.panels.open && s.active_side_tab() == Some(SideTab::SystemFlow) {
                    s.click(Click::ToggleSidebar, w, cx);
                } else {
                    s.click(Click::SideTab(SideTab::SystemFlow), w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &CancelForm, w, cx| {
                if s.is_browser_annotating() {
                    s.cancel_browser_annotation(w, cx);
                } else if let Some(mut preview) = s.image_preview.take() {
                    preview.drop_ephemeral_images(w);
                    s.focus.focus(w, cx);
                    cx.notify();
                } else if s.form.as_ref().is_some_and(Form::is_modal) {
                    s.click(Click::Cancel, w, cx);
                } else if s.diff_modal_open {
                    s.set_diff_modal_open(false, cx);
                    s.focus.focus(w, cx);
                } else if s.panels.open
                    && s.active_side_tab() == Some(SideTab::SystemFlow)
                    && s.panels
                        .flow
                        .as_ref()
                        .is_some_and(|panel| panel.update(cx, |p, cx| p.dismiss_inline_overlay(cx)))
                {
                    cx.notify();
                } else if s.chats.has_open_popup() {
                    s.dismiss_composer_popup(cx);
                } else if s.form.is_some() {
                    s.click(Click::Cancel, w, cx);
                } else if s.chats.search_open {
                    s.close_chat_search(w, cx);
                } else if s.chats.scratch_notes.is_input_focused(w, cx).is_some()
                    || (!s.terminal.focus.is_focused(w) && s.chats.scratch_notes.any_expanded())
                {
                    s.handle_scratch_escape(w, cx);
                } else if s.terminal.focus.is_focused(w) {
                    cx.propagate();
                } else if s.view.library.active_group().is_some() {
                    s.run(Command::SelectGroup(None), cx);
                } else if s.settings.general.escape_stops_agent {
                    s.stop_active_chat(w, cx);
                } else {
                    s.click(Click::Cancel, w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &FindInChat, w, cx| {
                if s.form.is_none() && acp_chat::task(&s.view).is_some() {
                    s.panels.expanded = false;
                    s.open_chat_search(w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &ToggleScratchpad, w, cx| {
                s.toggle_scratchpad_shortcut(w, cx);
            }))
            .on_action(cx.listener(|s, _: &StashToScratchpad, w, cx| {
                s.stash_composer_shortcut(w, cx);
            }))
            .on_action(cx.listener(|s, _: &PopScratchpadNote, w, cx| {
                s.pop_scratchpad_shortcut(w, cx);
            }))
            .on_action(cx.listener(|s, _: &SteerQueued, w, cx| {
                s.steer_queued_chat(w, cx);
            }))
            .on_action(cx.listener(|s, _: &FocusTerminal, w, cx| {
                if s.form.is_none() {
                    if s.panels.open && s.active_side_tab() == Some(SideTab::Terminal) {
                        s.terminal.focus.focus(w, cx);
                    } else {
                        s.click(Click::SideTab(SideTab::Terminal), w, cx);
                    }
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|s, _: &FocusInput, w, cx| {
                if s.form.is_none() && s.view.library.active_group().is_some() {
                    s.panels.expanded = false;
                    s.groups.input.focus_handle(cx).focus(w, cx);
                    cx.notify();
                } else if s.form.is_none() && acp_chat::task(&s.view).is_some() {
                    s.panels.expanded = false;
                    s.chats.input.focus_handle(cx).focus(w, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|s, _: &FocusSearch, w, cx| {
                s.panels.expanded = false;
                s.left_sidebar_open = true;
                s.sidebar_search.focus_handle(cx).focus(w, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|s, _: &OpenNextPending, w, cx| {
                s.open_next_pending(w, cx);
            }))
            .child(window_title_bar(self.title_bar(brand_width, window, cx)))
            .children(self.context_menu.as_ref().map(WorkspaceMenu::element))
            .child(
                row()
                    .relative()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .px(px(PANEL_GAP))
                    .pb(px(PANEL_GAP))
                    .child(
                        div()
                            .flex_shrink_0()
                            .h_full()
                            .pr(px(ACTIVITY_BAR_GAP))
                            .child(self.activity_bar(cx)),
                    )
                    .when(!right_expanded && left_progress > 0., |d| {
                        let bleed = px(effects::PANE_SHADOW_BLEED);
                        d.child(
                            div()
                                .flex()
                                .justify_start()
                                .w(px(left_extent + effects::PANE_SHADOW_BLEED))
                                .ml(-bleed)
                                .pl(bleed)
                                .my(-bleed)
                                .py(bleed)
                                .flex_shrink_0()
                                .overflow_hidden()
                                .opacity(left_progress)
                                .child(
                                    row()
                                        .flex_shrink_0()
                                        .w(px(left_full_extent))
                                        .h_full()
                                        .items_stretch()
                                        .child(navigation::NavigationView::sidebar(
                                            left_width,
                                            left_progress,
                                            window,
                                            cx,
                                        ))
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
                            .when(!right_expanded, |d| {
                                d.child(
                                    center_pane(&surfaces, window, cx)
                                        .when(show_center_header, |d| {
                                            d.child(navigation::NavigationView::header(
                                                center_width,
                                                window,
                                                cx,
                                            ))
                                        })
                                        .child(
                                            col()
                                                .relative()
                                                .flex_1()
                                                .min_h_0()
                                                .when_some(
                                                    self.form
                                                        .as_ref()
                                                        .filter(|f| !f.is_modal())
                                                        .or(self.form_backdrop.as_ref()),
                                                    |d, form| {
                                                        if matches!(form, Form::Schedules) {
                                                            d.child(
                                                            col()
                                                                .flex_1()
                                                                .min_h_0()
                                                                .items_center()
                                                                .px_6()
                                                                .py_5()
                                                                .child(
                                                                    col()
                                                                        .w_full()
                                                                        .max_w(px(820.))
                                                                        .flex_1()
                                                                        .min_h_0()
                                                                        .child(
                                                                            self.schedules_view(
                                                                                window, cx,
                                                                            ),
                                                                        ),
                                                                ),
                                                        )
                                                        } else {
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
                                                                            .child(
                                                                                self.form_panel(
                                                                                    form, window,
                                                                                    cx,
                                                                                ),
                                                                            ),
                                                                    ),
                                                            )
                                                            .flex_1(),
                                                        )
                                                        }
                                                    },
                                                )
                                                .when(
                                                    self.form
                                                        .as_ref()
                                                        .filter(|f| !f.is_modal())
                                                        .or(self.form_backdrop.as_ref())
                                                        .is_none(),
                                                    |d| {
                                                        let main = if let Some(group) = group {
                                                            self.render_group(group, window, cx)
                                                        } else if let Some(chat) = chat {
                                                            self.render_chat(
                                                                chat,
                                                                transcript_width,
                                                                window,
                                                                cx,
                                                            )
                                                        } else {
                                                            self.empty_workspace(cx)
                                                        };
                                                        d.child(main)
                                                    },
                                                ),
                                        )
                                        .child(effects::pane_glass_rim(cx)),
                                )
                            })
                            .when(right_expanded, |d| {
                                d.child(
                                    effects::glass_pane(
                                        col().flex_1().min_w_0().h_full().opacity(right_progress),
                                        "pane-frost-right-expanded",
                                        self.right_sidebar_bg(&surfaces),
                                        &surfaces,
                                        window,
                                        cx,
                                    )
                                    .child(self.right_sidebar(
                                        full_drawer_w,
                                        f32::from(window.viewport_size().height),
                                        browser_surface_allowed,
                                        window,
                                        cx,
                                    ))
                                    .child(effects::pane_glass_rim(cx)),
                                )
                            })
                            .when(!right_expanded && right_mounted, |d| {
                                let bleed = px(effects::PANE_SHADOW_BLEED);
                                d.child(
                                    div()
                                        .flex()
                                        .justify_end()
                                        .w(px(right_extent + effects::PANE_SHADOW_BLEED))
                                        .mr(-bleed)
                                        .pr(bleed)
                                        .my(-bleed)
                                        .py(bleed)
                                        .flex_shrink_0()
                                        .overflow_hidden()
                                        .opacity(right_progress)
                                        .child(
                                            row()
                                                .flex_shrink_0()
                                                .w(px(drawer_w + SIDEBAR_HANDLE))
                                                .h_full()
                                                .items_stretch()
                                                .child(self.resize_handle(
                                                    SidebarSide::Right,
                                                    drawer_w,
                                                    cx,
                                                ))
                                                .child(
                                                    effects::glass_pane(
                                                        col().w(px(drawer_w)).h_full(),
                                                        "pane-frost-right",
                                                        self.right_sidebar_bg(&surfaces),
                                                        &surfaces,
                                                        window,
                                                        cx,
                                                    )
                                                    .child(self.right_sidebar(
                                                        drawer_w,
                                                        f32::from(window.viewport_size().height),
                                                        browser_surface_allowed,
                                                        window,
                                                        cx,
                                                    ))
                                                    .child(effects::pane_glass_rim(cx)),
                                                ),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .h_full()
                            .pl(px(ACTIVITY_BAR_GAP))
                            .child(self.right_activity_bar(toast_progress, cx)),
                    )
                    .children(self.notification_toast(
                        &surfaces,
                        notices::ToastPlacement::RightActivityBar,
                        toast_progress,
                        window,
                        cx,
                    ))
                    .when(
                        self.diff_modal_open
                            && self
                                .form
                                .as_ref()
                                .filter(|f| !f.is_modal())
                                .or(self.form_backdrop.as_ref())
                                .is_none(),
                        |d| {
                            d.when_some(self.review_diff_modal(&surfaces, cx), |d, modal| {
                                d.child(modal)
                            })
                        },
                    )
                    .when_some(self.form.as_ref().filter(|f| f.is_modal()), |d, form| {
                        d.child(self.form_modal(form, &surfaces, window, cx))
                    })
                    .when_some(
                        self.image_preview_modal(&surfaces, window, cx),
                        |d, modal| d.child(modal),
                    ),
            )
            .into_any_element()
    }
}

fn cleanable_merged_worktree<'a>(
    workspace: &crate::store::WorkArea,
    merged_map: &'a std::collections::HashMap<String, crate::git::MergedBranchInfo>,
    status: impl Fn(&crate::store::Conversation) -> acp_chat::SessionStatus,
) -> Option<&'a crate::git::MergedBranchInfo> {
    use acp_chat::SessionStatus;

    workspace.worktree.as_ref()?;
    let info = merged_map.get(&workspace.id).filter(|info| info.clean)?;
    if workspace.sessions.iter().any(|session| {
        matches!(
            status(session),
            SessionStatus::Connecting
                | SessionStatus::Running
                | SessionStatus::Approval
                | SessionStatus::Question
                | SessionStatus::Queued
        )
    }) {
        return None;
    }
    Some(info)
}

fn next_auto_clean_candidate(
    library: &crate::store::Library,
    merged_map: &std::collections::HashMap<String, crate::git::MergedBranchInfo>,
    attempted: &HashSet<(String, String)>,
    status: impl Fn(&crate::store::Conversation) -> acp_chat::SessionStatus,
) -> Option<(String, String, String)> {
    for project in &library.projects {
        if project.scratch || !project.is_git() {
            continue;
        }
        for workspace in &project.workspaces {
            let Some(info) = cleanable_merged_worktree(workspace, merged_map, &status) else {
                continue;
            };
            if attempted.contains(&(workspace.id.clone(), info.branch.clone())) {
                continue;
            }
            return Some((
                workspace.id.clone(),
                info.branch.clone(),
                info.base_branch.clone(),
            ));
        }
    }
    None
}

#[cfg(test)]
mod tooltip_tests {
    use super::{TOOLTIP_MAX_WIDTH, Tooltip};
    use gpui::{AnyView, Context, IntoElement, ParentElement, Render, Styled, Window, div, px};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[gpui::test]
    fn tooltips_respect_unified_max_width_and_wrap(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });

        struct TooltipHarness {
            short_tip: AnyView,
            long_tip: AnyView,
            path_tip: AnyView,
            measured: Rc<RefCell<Vec<(f32, f32)>>>,
        }

        impl Render for TooltipHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let measured = self.measured.clone();
                div()
                    .w(px(1200.))
                    .flex()
                    .flex_col()
                    .items_start()
                    .on_children_prepainted(move |bounds, _, _| {
                        *measured.borrow_mut() = bounds
                            .iter()
                            .map(|b| (f32::from(b.size.width), f32::from(b.size.height)))
                            .collect();
                    })
                    .child(self.short_tip.clone())
                    .child(self.long_tip.clone())
                    .child(self.path_tip.clone())
            }
        }

        let measured = Rc::new(RefCell::new(Vec::new()));
        let (_view, cx) = cx.add_window_view(|w, cx| TooltipHarness {
            short_tip: Tooltip::new("设置（Ctrl+,）").build(w, cx),
            long_tip: Tooltip::new(
                "alma-send-file · Send a file to the user in the Alma chat when you run inside a Herdr pane. Use it whenever the user asks you to send, share, give or show them a file.",
            )
            .build(w, cx),
            path_tip: Tooltip::new(
                r"D:\code\yi-code\src\ui\acp_chat\groups\very_long_component_path_without_any_spaces_1234567890_abcdef.rs",
            )
            .build(w, cx),
            measured: measured.clone(),
        });
        cx.run_until_parked();

        let sizes = measured.borrow().clone();
        assert_eq!(sizes.len(), 3, "sizes={sizes:?}");
        let (short_w, short_h) = sizes[0];
        let (long_w, long_h) = sizes[1];
        let (path_w, _path_h) = sizes[2];

        // KitTooltip adds m_3 (24px) + px_2 (16px) + border (2px) = 42px horizontal chrome.
        let max_outer_w = TOOLTIP_MAX_WIDTH + 48.;
        assert!(
            short_w < 220.,
            "short tooltip should stay compact: {sizes:?}"
        );
        assert!(
            long_w <= max_outer_w,
            "long tooltip exceeded max width: {sizes:?}"
        );
        assert!(
            long_h > short_h + 10.,
            "long tooltip should wrap to multiple lines: {sizes:?}"
        );
        assert!(
            path_w <= max_outer_w,
            "unbroken path tooltip exceeded max width: {sizes:?}"
        );
    }

    #[test]
    fn custom_theme_icons_parse_as_balanced_24px_svgs() {
        for (name, bytes) in [
            ("sun", super::SUN_ICON_SVG),
            ("moon", super::MOON_ICON_SVG),
            ("pi", super::PI_ICON_SVG),
        ] {
            let tree = resvg::usvg::Tree::from_data(bytes, &resvg::usvg::Options::default())
                .unwrap_or_else(|err| panic!("{name}.svg should parse: {err}"));
            let size = tree.size();
            assert_eq!((size.width(), size.height()), (24.0, 24.0));
            let mut pixmap = resvg::tiny_skia::Pixmap::new(24, 24).expect("24x24 pixmap");
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut pixmap.as_mut(),
            );
            let inked = pixmap.pixels().iter().filter(|px| px.alpha() > 40).count();
            assert!(
                (110..=240).contains(&inked),
                "{name}.svg inked pixel count {inked} outside balanced visual range"
            );
        }
    }

    #[test]
    fn transcript_width_tracks_center_width_up_to_the_table_limit() {
        use super::transcript_width_for_center;

        for (center, expected) in [
            (612.4, 612.0),
            (740.8, 740.0),
            (855.1, 855.0),
            (1125.7, 1125.0),
            (1336.0, 1200.0),
            (1210.4, 1200.0),
            (855.9, 855.0),
            (780.3, 780.0),
            (604.0, 604.0),
        ] {
            assert_eq!(transcript_width_for_center(center), expected);
        }
    }

    #[test]
    fn next_auto_clean_candidate_respects_worktree_clean_active_and_attempted_guards() {
        use super::{
            acp_chat::SessionStatus, cleanable_merged_worktree, next_auto_clean_candidate,
        };
        use crate::git::MergedBranchInfo;
        use crate::store::{Checkout, Store};
        use std::collections::{HashMap, HashSet};
        use std::process::Command as ProcessCommand;

        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-b", "main"][..],
            &["config", "user.name", "Test"][..],
            &["config", "user.email", "test@example.invalid"][..],
        ] {
            let status = ProcessCommand::new("git")
                .args(["-C"])
                .arg(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }
        std::fs::write(repo.join("a.txt"), "init\n").unwrap();
        for args in [&["add", "."][..], &["commit", "-m", "init"][..]] {
            let status = ProcessCommand::new("git")
                .args(["-C"])
                .arg(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }

        let mut store = Store::open(data).unwrap();
        store.add_with_name(&repo, None).unwrap();
        let p = store.library.selected.unwrap();
        store
            .create_workspace(p, "主目录".into(), Checkout::Project)
            .unwrap();
        store
            .create_workspace(p, "分支A".into(), Checkout::NewWorktree)
            .unwrap();
        store
            .create_workspace(p, "分支B".into(), Checkout::NewWorktree)
            .unwrap();
        let ws_primary = store.library.projects[p].workspaces[0].id.clone();
        let ws_a = store.library.projects[p].workspaces[1].id.clone();
        let ws_b = store.library.projects[p].workspaces[2].id.clone();
        store
            .new_session(p, 1, crate::agent::Agent::CodexChat)
            .unwrap();
        let active_slug = store.library.projects[p].workspaces[1].sessions[0]
            .slug
            .clone();

        let mut merged = HashMap::new();
        // Primary project directory workspace must never be auto-cleaned.
        merged.insert(
            ws_primary,
            MergedBranchInfo {
                branch: "feat/primary".into(),
                base_branch: "main".into(),
                clean: true,
            },
        );
        // ws_a is clean & merged, but has an active running session.
        merged.insert(
            ws_a.clone(),
            MergedBranchInfo {
                branch: "feat/a".into(),
                base_branch: "main".into(),
                clean: true,
            },
        );
        // ws_b is merged, but dirty.
        merged.insert(
            ws_b.clone(),
            MergedBranchInfo {
                branch: "feat/b".into(),
                base_branch: "main".into(),
                clean: false,
            },
        );

        let status = |s: &crate::store::Conversation| {
            if s.slug == active_slug {
                SessionStatus::Running
            } else {
                SessionStatus::Ready
            }
        };
        let workspaces = &store.library.projects[p].workspaces;
        for workspace in workspaces {
            assert!(cleanable_merged_worktree(workspace, &merged, status).is_none());
        }
        let mut attempted = HashSet::new();
        assert_eq!(
            next_auto_clean_candidate(&store.library, &merged, &attempted, status),
            None
        );

        // Once ws_b becomes clean, it is picked.
        merged.get_mut(&ws_b).unwrap().clean = true;
        assert_eq!(
            cleanable_merged_worktree(&workspaces[2], &merged, status),
            merged.get(&ws_b)
        );
        assert_eq!(
            next_auto_clean_candidate(&store.library, &merged, &attempted, status),
            Some((ws_b.clone(), "feat/b".into(), "main".into()))
        );

        // Marking ws_b attempted prevents retrying it; once ws_a's session is idle, ws_a is picked.
        attempted.insert((ws_b, "feat/b".into()));
        assert_eq!(
            next_auto_clean_candidate(&store.library, &merged, &attempted, |_| {
                SessionStatus::Ready
            }),
            Some((ws_a, "feat/a".into(), "main".into()))
        );
    }

    #[gpui::test]
    fn close_hides_to_tray_and_tray_quit_clears_background_state(cx: &mut gpui::TestAppContext) {
        use super::{
            UiState, Workspace,
            state_store::{SavedTerminalGroup, SavedTerminalTab},
        };

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let data_dir = root.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.ui_state_dir = data_dir.clone();
            workspace.tray_enabled = true;
            workspace
                .ui_state
                .background_sessions
                .insert("chat-1".into(), uuid::Uuid::new_v4());
            workspace.ui_state.background_terminals.insert(
                root.path().to_path_buf(),
                SavedTerminalGroup {
                    tabs: vec![SavedTerminalTab {
                        worker_id: uuid::Uuid::new_v4(),
                        title: "终端".into(),
                        shell: crate::shells::TerminalShell::Pwsh,
                        shell_name: "PowerShell".into(),
                        script_id: None,
                    }],
                    active: 0,
                    next_index: 2,
                },
            );
            workspace
        });

        let should_close = workspace.update_in(cx, |s, w, cx| s.handle_window_close_request(w, cx));
        assert!(
            !should_close,
            "closing with tray enabled should hide instead of quitting"
        );
        workspace.read_with(cx, |s, _| {
            assert!(s.hidden_to_tray);
            assert!(!s.ui_state.background_sessions.is_empty());
            assert!(!s.ui_state.background_terminals.is_empty());
        });

        workspace.update_in(cx, |s, w, cx| s.restore_from_tray(w, cx));
        workspace.read_with(cx, |s, _| {
            assert!(!s.hidden_to_tray);
        });

        workspace.update_in(cx, |s, w, cx| s.terminate_all_on_exit(w, cx, true));
        workspace.read_with(cx, |s, _| {
            assert!(s.ui_state.background_sessions.is_empty());
            assert!(s.ui_state.background_terminals.is_empty());
        });
        let saved = UiState::load(&data_dir);
        assert!(saved.background_sessions.is_empty());
        assert!(saved.background_terminals.is_empty());
    }

    #[::core::prelude::v1::test]
    fn right_sidebar_ratio_scales_across_maximize_and_restore_without_crushing_chat() {
        use super::*;
        let left_reserved = ACTIVITY_BAR_RESERVE + LEFT_SIDEBAR_WIDTH + SIDEBAR_HANDLE;

        // Maximized at 1920px: user drags right sidebar to 750px.
        let ratio = Workspace::right_sidebar_ratio_for(750., 1920.);
        let maximized_w =
            Workspace::resolve_right_sidebar_width(None, Some(ratio), None, 1920., left_reserved);
        assert_eq!(maximized_w, 750.);

        // Restored to 1280px: scales proportionally and keeps chat >= CENTER_MIN (420px).
        let restored_w =
            Workspace::resolve_right_sidebar_width(None, Some(ratio), None, 1280., left_reserved);
        let restored_split = Workspace::right_sidebar_split_space(1280., left_reserved);
        assert!(restored_w < maximized_w);
        assert!(restored_split - restored_w >= CENTER_MIN);

        // Restored to default 1180px: chat still stays >= CENTER_MIN.
        let compact_w =
            Workspace::resolve_right_sidebar_width(None, Some(ratio), None, 1180., left_reserved);
        let compact_split = Workspace::right_sidebar_split_space(1180., left_reserved);
        assert!(compact_split - compact_w >= CENTER_MIN);

        // Maximized again: restores exact 750px width.
        let remaximized_w =
            Workspace::resolve_right_sidebar_width(None, Some(ratio), None, 1920., left_reserved);
        assert_eq!(remaximized_w, 750.);
    }

    #[::core::prelude::v1::test]
    fn right_sidebar_ratio_does_not_jitter_when_toggling_left_sidebar() {
        use super::*;
        let ratio = Workspace::right_sidebar_ratio_for(600., 1920.);
        let with_left = ACTIVITY_BAR_RESERVE + LEFT_SIDEBAR_WIDTH + SIDEBAR_HANDLE;
        let without_left = ACTIVITY_BAR_RESERVE;

        let w_open =
            Workspace::resolve_right_sidebar_width(None, Some(ratio), None, 1920., with_left);
        let w_closed =
            Workspace::resolve_right_sidebar_width(None, Some(ratio), None, 1920., without_left);
        assert_eq!(w_open, 600.);
        assert_eq!(w_closed, 600.);
    }

    #[::core::prelude::v1::test]
    fn legacy_pixel_right_sidebar_width_yields_on_restore() {
        use super::*;
        let left_reserved = ACTIVITY_BAR_RESERVE + LEFT_SIDEBAR_WIDTH + SIDEBAR_HANDLE;
        let restored_w =
            Workspace::resolve_right_sidebar_width(None, None, Some(900.), 1280., left_reserved);
        let restored_split = Workspace::right_sidebar_split_space(1280., left_reserved);
        assert!(restored_split - restored_w >= CENTER_MIN);
        assert!(restored_w <= (restored_split * LEGACY_RIGHT_SIDEBAR_MAX_SHARE).ceil());
    }

    #[::core::prelude::v1::test]
    fn sidebar_toggle_icon_geometry_animates_and_mirrors_cleanly() {
        use super::*;

        let closed_l = SidebarToggleIconGeometry::compute(SidebarSide::Left, 0.0);
        let open_l = SidebarToggleIconGeometry::compute(SidebarSide::Left, 1.0);
        assert!(closed_l.pane_fill.is_none());
        assert!(closed_l.bars.iter().all(Option::is_none));
        assert!(open_l.divider.x > closed_l.divider.x);
        assert!(open_l.pane_fill.is_some());
        assert!(open_l.bars.iter().all(Option::is_some));

        for progress in [-0.15_f32, 0.0, 0.35, 0.7, 1.0, 1.15] {
            let left = SidebarToggleIconGeometry::compute(SidebarSide::Left, progress);
            let right = SidebarToggleIconGeometry::compute(SidebarSide::Right, progress);
            let eps = 1e-4;
            assert!(
                ((left.divider.x + left.divider.w) + right.divider.x - SIDEBAR_ICON_BOX).abs()
                    < eps
            );
            assert!(left.divider.x > left.frame.x + SIDEBAR_ICON_STROKE);
            assert!(
                left.divider.x + left.divider.w < left.frame.x + left.frame.w - SIDEBAR_ICON_STROKE
            );
            assert!((0.0..=1.0).contains(&left.divider_opacity));
            if let (Some((lr, _, lo)), Some((rr, _, ro))) = (left.pane_fill, right.pane_fill) {
                assert!((lr.w - rr.w).abs() < eps);
                assert!(((lr.x + lr.w) + rr.x - SIDEBAR_ICON_BOX).abs() < eps);
                assert!((lo - ro).abs() < eps);
                assert!((0.0..=1.0).contains(&lo));
            }
            for (lb, rb) in left.bars.into_iter().zip(right.bars) {
                assert_eq!(lb.is_some(), rb.is_some());
                if let (Some(lb), Some(rb)) = (lb, rb) {
                    assert!((lb.rect.w - rb.rect.w).abs() < eps);
                    assert!(((lb.rect.x + lb.rect.w) + rb.rect.x - SIDEBAR_ICON_BOX).abs() < eps);
                    assert!((0.0..=1.0).contains(&lb.opacity));
                }
            }
        }
    }
}
