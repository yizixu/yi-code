use super::acp_chat::{PendingSeverity, SessionStatus, StatusLabel};
use super::*;
use crate::{
    memory::MemoryScope,
    store::{Bot, Conversation, WorkArea},
};
use gpui::{
    assets::IconName as Asset,
    base::{
        Tab as BaseTab, Tabs as BaseTabs,
        motion::{Easing, Transition, transition},
    },
    component::{
        popover::{Popover, PopoverState},
        scroll::ScrollableMask,
    },
};

const SIDEBAR_INSET: Pixels = px(12.);
const ITEM_RADIUS: Pixels = px(10.);
const WORKSPACE_ROW_HEIGHT: Pixels = px(36.);
const CONVERSATION_ROW_HEIGHT: Pixels = px(36.);
const SESSION_ICON_SIZE: Pixels = px(15.);
const ARCHIVED_SESSIONS_PAGE_SIZE: usize = 20;
const ARCHIVED_SESSIONS_LOAD_THRESHOLD: f32 = 96.0;

pub(super) struct NavigationView {
    workspace: WeakEntity<Workspace>,
    width: f32,
    tabs: bool,
}

impl NavigationView {
    fn mount(
        width: f32,
        tabs: bool,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let workspace = cx.entity();
        let key = if tabs {
            "navigation-tabs"
        } else {
            "navigation-sidebar"
        };
        let view = local_view(key, window, cx, |_, cx| {
            cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
            Self {
                workspace: workspace.downgrade(),
                width,
                tabs,
            }
        });
        view.update(cx, |view, _| view.width = width);
        view
    }

    pub(super) fn sidebar(
        width: f32,
        progress: f32,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> AnyElement {
        let view = Self::mount(width, false, window, cx);
        // GPUI's paint cache omits inherited opacity and accessibility nodes.
        if progress < 1. || window.is_a11y_active() {
            return view.into_any_element();
        }
        view.cached(
            StyleRefinement::default()
                .w(px(width))
                .h_full()
                .flex_shrink_0(),
        )
        .into_any_element()
    }

    pub(super) fn tabs(width: f32, window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
        let view = Self::mount(width, true, window, cx);
        if window.is_a11y_active() {
            return view.into_any_element();
        }
        view.cached(
            StyleRefinement::default()
                .w_full()
                .h(STRIP_HEIGHT)
                .flex_shrink_0(),
        )
        .into_any_element()
    }
}

impl Render for NavigationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.workspace
            .update(cx, |workspace, cx| {
                if self.tabs {
                    let Some(area) = workspace.view.library.workspace() else {
                        return div();
                    };
                    workspace.session_tabs(area, self.width, window, cx)
                } else {
                    workspace.sidebar(self.width, window, cx).h_full()
                }
            })
            .unwrap_or_else(|_| div())
    }
}

pub(super) struct ArchiveModalState {
    pub(super) search: Entity<InputState>,
    pub(super) scroll: ScrollHandle,
    pub(super) visible_limit: usize,
}

impl ArchiveModalState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "Search archived sessions (name, project, workspace, or agent)…",
                "搜索已归档会话（名称、项目、工作区或智能体）…",
            ))
        });
        cx.subscribe_in(&search, window, |s, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                s.archive_modal.visible_limit = ARCHIVED_SESSIONS_PAGE_SIZE;
                s.archive_modal.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
        })
        .detach();
        Self {
            search,
            scroll: ScrollHandle::new(),
            visible_limit: ARCHIVED_SESSIONS_PAGE_SIZE,
        }
    }

    pub(super) fn reset(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.visible_limit = ARCHIVED_SESSIONS_PAGE_SIZE;
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.search.update(cx, |input, cx| {
            if !input.value().is_empty() {
                input.set_value("", window, cx);
            }
        });
        self.search.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.visible_limit = ARCHIVED_SESSIONS_PAGE_SIZE;
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.search.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn load_more(&mut self, total_count: usize) -> bool {
        if self.visible_limit >= total_count {
            return false;
        }
        let next = self
            .visible_limit
            .saturating_add(ARCHIVED_SESSIONS_PAGE_SIZE)
            .min(total_count);
        if next == self.visible_limit {
            return false;
        }
        self.visible_limit = next;
        true
    }

    pub(super) fn maybe_load_more_from_scroll(
        &mut self,
        rendered_count: usize,
        total_count: usize,
    ) -> bool {
        if self.visible_limit > rendered_count {
            return false;
        }
        let viewport_height = f32::from(self.scroll.bounds().size.height);
        let max_y = f32::from(self.scroll.max_offset().y);
        let offset_y = f32::from(self.scroll.offset().y);
        if should_load_more_archived(
            rendered_count,
            total_count,
            viewport_height,
            max_y,
            offset_y,
        ) {
            self.load_more(total_count)
        } else {
            false
        }
    }
}

fn archived_session_scope_label(
    project: &crate::store::Project,
    ws: &WorkArea,
    session: &Conversation,
) -> String {
    if project.scratch {
        tf!("Chat · {}", "对话 · {}", session.name)
    } else {
        format!("{} / {} · {}", project.name(), ws.name, session.name)
    }
}

fn archived_session_matches_query(
    scope_label: &str,
    session: &Conversation,
    raw_query: &str,
) -> bool {
    let query = raw_query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let scope_lower = scope_label.to_lowercase();
    let slug_lower = session.slug.to_lowercase();
    let agent_lower = session.agent.name().to_lowercase();
    query.split_whitespace().all(|token| {
        scope_lower.contains(token) || slug_lower.contains(token) || agent_lower.contains(token)
    })
}

fn should_load_more_archived(
    rendered_count: usize,
    total_count: usize,
    viewport_height: f32,
    max_y: f32,
    offset_y: f32,
) -> bool {
    if rendered_count >= total_count || viewport_height <= 1.0 {
        return false;
    }
    let max_y = max_y.max(0.0);
    let offset_y = offset_y.clamp(-max_y, 0.0);
    let distance_from_bottom = max_y + offset_y;
    distance_from_bottom <= ARCHIVED_SESSIONS_LOAD_THRESHOLD
}

pub(super) fn sidebar_reveal_progress(
    id: ElementId,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    transition(
        (id, "sidebar-reveal"),
        if open { 1. } else { 0. },
        Transition::new(Duration::from_millis(210)).easing(Easing::EaseInOut),
        window,
        cx,
    )
}

pub(super) fn sidebar_reveal_panel(
    id: ElementId,
    progress: f32,
    content: impl IntoElement + Styled,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let measured = window.use_keyed_state((id, "sidebar-reveal-height"), cx, |_, _| px(0.));
    let cap = (progress < 1.).then(|| *measured.read(cx) * progress);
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
        .child(content.opacity(0.6 + 0.4 * progress).flex_shrink_0())
}

pub(super) fn format_short_time(time: chrono::DateTime<chrono::Local>) -> String {
    let today = chrono::Local::now().date_naive();
    let date = time.date_naive();
    if date == today {
        time.format("%H:%M").to_string()
    } else if Some(date) == today.pred_opt() {
        t("Yesterday", "昨天").into()
    } else {
        time.format("%m-%d").to_string()
    }
}

pub(super) fn status_group(status: SessionStatus) -> Option<WorkspaceStatusGroup> {
    match status {
        SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
            Some(WorkspaceStatusGroup::Pending)
        }
        SessionStatus::Running => Some(WorkspaceStatusGroup::Running),
        SessionStatus::Unread => Some(WorkspaceStatusGroup::Unread),
        SessionStatus::Connecting
        | SessionStatus::Queued
        | SessionStatus::Ready
        | SessionStatus::Offline => None,
    }
}

fn is_idle_session_status(status: SessionStatus) -> bool {
    matches!(status, SessionStatus::Ready | SessionStatus::Offline)
}

pub(super) fn shows_session_status_icon(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Approval
            | SessionStatus::Question
            | SessionStatus::Failed
            | SessionStatus::Running
            | SessionStatus::Queued
            | SessionStatus::Unread
    )
}

fn compute_tab_max_width(strip_width: f32) -> f32 {
    if strip_width > 1.0 {
        strip_width.clamp(80.0, 196.0)
    } else {
        196.0
    }
}

fn pending_queue_button_style(
    next_severity: PendingSeverity,
    surfaces: &Surfaces,
    cx: &App,
) -> (Asset, Hsla, Hsla, Hsla) {
    match next_severity {
        PendingSeverity::NeedsAttention => (
            Asset::CircleAlert,
            surfaces.warning,
            surfaces.warning.opacity(0.12),
            surfaces.warning.opacity(0.28),
        ),
        PendingSeverity::Unread => (
            Asset::CircleCheck,
            surfaces.positive_badge_fg,
            surfaces.positive.opacity(0.11),
            surfaces.positive.opacity(0.24),
        ),
        PendingSeverity::Running => (
            Asset::LoaderCircle,
            cx.theme().ring,
            cx.theme().ring.opacity(0.12),
            cx.theme().ring.opacity(0.28),
        ),
    }
}

fn pending_queue_button_label(
    next_severity: PendingSeverity,
    attention_count: usize,
    unread_count: usize,
    running_count: usize,
    compact: bool,
) -> String {
    match next_severity {
        PendingSeverity::Running => {
            if compact {
                running_count.to_string()
            } else {
                tf!("Running ({running_count})", "进行中（{running_count}）")
            }
        }
        PendingSeverity::NeedsAttention | PendingSeverity::Unread => {
            let count = attention_count + unread_count;
            if compact {
                count.to_string()
            } else {
                tf!("Pending ({count})", "待处理（{count}）")
            }
        }
    }
}

pub(super) fn pending_queue_button_compact(
    viewport_width: f32,
    brand_width: f32,
    has_update_button: bool,
) -> bool {
    let update_reserve = if has_update_button { 96.0 } else { 0.0 };
    (viewport_width - brand_width - update_reserve) < 620.0
}

pub(super) fn status_icon(status: SessionStatus, size: Pixels, cx: &App) -> AnyElement {
    let surfaces = Surfaces::new(cx);
    let muted = cx.theme().muted_foreground;
    let (icon, color) = match status {
        SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
            (Asset::CircleAlert, surfaces.warning)
        }
        SessionStatus::Running | SessionStatus::Connecting => {
            return effects::running_icon(size, cx.theme().ring);
        }
        SessionStatus::Queued => (Asset::Clock, muted),
        SessionStatus::Unread => (Asset::CircleCheck, surfaces.positive_badge_fg),
        SessionStatus::Ready => (Asset::CircleCheck, muted),
        SessionStatus::Offline => (Asset::CircleDashed, muted),
    };
    Icon::new(icon)
        .with_size(size)
        .text_color(color)
        .into_any_element()
}

fn group_meta(
    group: WorkspaceStatusGroup,
    surfaces: &Surfaces,
    cx: &App,
) -> (&'static str, Hsla, Hsla) {
    match group {
        WorkspaceStatusGroup::Pending => (
            t("Pending", "待处理"),
            surfaces.warning,
            surfaces.warning.opacity(0.12),
        ),
        WorkspaceStatusGroup::Running => (
            t("Running", "正在回复"),
            cx.theme().ring,
            cx.theme().ring.opacity(0.12),
        ),
        WorkspaceStatusGroup::Unread => (
            t("Unread", "已完成未读"),
            surfaces.positive_badge_fg,
            surfaces.positive.opacity(0.11),
        ),
    }
}

fn group_glyph(group: WorkspaceStatusGroup, color: Hsla) -> AnyElement {
    match group {
        WorkspaceStatusGroup::Pending => Icon::new(Asset::CircleAlert)
            .with_size(px(14.))
            .text_color(color)
            .into_any_element(),
        WorkspaceStatusGroup::Running => effects::running_icon(px(14.), color),
        WorkspaceStatusGroup::Unread => Icon::new(Asset::CircleCheck)
            .with_size(px(14.))
            .text_color(color)
            .into_any_element(),
    }
}

fn merge_status_group(
    best: Option<WorkspaceStatusGroup>,
    next: Option<WorkspaceStatusGroup>,
) -> Option<WorkspaceStatusGroup> {
    match (best, next) {
        (Some(WorkspaceStatusGroup::Pending), _) | (_, Some(WorkspaceStatusGroup::Pending)) => {
            Some(WorkspaceStatusGroup::Pending)
        }
        (Some(WorkspaceStatusGroup::Running), _) | (_, Some(WorkspaceStatusGroup::Running)) => {
            Some(WorkspaceStatusGroup::Running)
        }
        (Some(WorkspaceStatusGroup::Unread), _) | (_, Some(WorkspaceStatusGroup::Unread)) => {
            Some(WorkspaceStatusGroup::Unread)
        }
        (None, None) => None,
    }
}

fn workspace_status_sessions(
    workspace: &WorkArea,
    group: WorkspaceStatusGroup,
    mut session_status: impl FnMut(&Conversation) -> SessionStatus,
) -> Vec<(&Conversation, SessionStatus)> {
    workspace
        .open_tabs()
        .map(|session| (session, session_status(session)))
        .filter(|(_, status)| status_group(*status) == Some(group))
        .collect()
}

fn projects_nav_status(
    library: &crate::store::Library,
    mut session_status: impl FnMut(&Conversation) -> SessionStatus,
) -> Option<WorkspaceStatusGroup> {
    let mut best = None;
    for project in library.projects.iter().filter(|p| !p.scratch) {
        for workspace in &project.workspaces {
            for session in workspace.open_tabs() {
                best = merge_status_group(best, status_group(session_status(session)));
                if best == Some(WorkspaceStatusGroup::Pending) {
                    return best;
                }
            }
        }
    }
    best
}

fn matches_query(haystack: &str, query: &str) -> bool {
    query.is_empty() || haystack.to_lowercase().contains(query)
}

impl Workspace {
    fn select_nav_section(&mut self, section: NavSection, cx: &mut Context<Self>) {
        if self.is_right_sidebar_expanded() {
            self.panels.expanded = false;
            self.ui_state.active_nav = section;
            self.left_sidebar_open = true;
            self.schedule_ui_state_save(cx);
        } else if self.ui_state.active_nav == section {
            self.left_sidebar_open = !self.left_sidebar_open;
        } else {
            self.ui_state.active_nav = section;
            self.left_sidebar_open = true;
            self.schedule_ui_state_save(cx);
        }
        cx.notify();
    }

    fn nav_section_status(&self, section: NavSection) -> Option<WorkspaceStatusGroup> {
        let library = &self.view.library;
        let mut best = None;
        match section {
            NavSection::Projects => {
                return projects_nav_status(library, |session| self.chats.session_status(session));
            }
            NavSection::Conversations => {
                if let Some(workspace) = library.scratch_workspace() {
                    for session in workspace.sessions.iter().filter(|s| {
                        !s.archived
                            && s.is_regular()
                            && s.bot_id.is_none_or(|id| library.global_bot(id).is_none())
                    }) {
                        best = merge_status_group(
                            best,
                            status_group(self.chats.session_status(session)),
                        );
                        if best == Some(WorkspaceStatusGroup::Pending) {
                            return best;
                        }
                    }
                }
            }
            NavSection::BotsAndGroups => {
                for bot in &library.global_bots {
                    for (session, _, _) in self.bot_topics(bot.id) {
                        best = merge_status_group(
                            best,
                            status_group(self.chats.session_status(session)),
                        );
                        if best == Some(WorkspaceStatusGroup::Pending) {
                            return best;
                        }
                    }
                }
                for (_, workspace, group) in library.ordered_groups() {
                    if self.ui_state.unread_group_mentions.contains(&group.id) {
                        best = merge_status_group(best, Some(WorkspaceStatusGroup::Unread));
                    }
                    for member in &group.members {
                        if let Some(session) =
                            workspace.sessions.iter().find(|s| s.slug == member.slug)
                        {
                            best = merge_status_group(
                                best,
                                status_group(self.chats.session_status(session)),
                            );
                            if best == Some(WorkspaceStatusGroup::Pending) {
                                return best;
                            }
                        }
                    }
                }
            }
            NavSection::Schedules => {
                if self.schedules.store.has_recent_failure() {
                    return Some(WorkspaceStatusGroup::Pending);
                }
                for task in self.schedules.store.tasks() {
                    for (session, status, _) in self.schedule_sessions(task) {
                        let _ = session;
                        best = merge_status_group(best, status_group(status));
                        if best == Some(WorkspaceStatusGroup::Pending) {
                            return best;
                        }
                    }
                }
            }
        }
        best
    }

    pub(super) fn activity_bar(&self, cx: &mut Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let archived_total: usize = self
            .view
            .library
            .sessions()
            .filter(|session| session.archived)
            .count();
        let active_nav = self.ui_state.active_nav;
        let sidebar_open = self.left_sidebar_open;
        let busy = self.is_processing();
        let ready = self.tx.is_some();

        let nav_button = |id: &'static str,
                          section: NavSection,
                          icon: Asset,
                          label: &'static str,
                          cx: &mut Context<Self>| {
            let active = active_nav == section;
            let open_active = active && sidebar_open;
            let status = self.nav_section_status(section);
            let dot_color = status.filter(|_| !open_active).map(|group| match group {
                WorkspaceStatusGroup::Pending => surfaces.warning,
                WorkspaceStatusGroup::Running => cx.theme().ring,
                WorkspaceStatusGroup::Unread => surfaces.positive_badge_fg,
            });
            let tip = match status {
                Some(WorkspaceStatusGroup::Pending) => {
                    tf!("{label} · Pending approvals", "{label} · 有待处理审批")
                }
                Some(WorkspaceStatusGroup::Running) => {
                    tf!("{label} · Active responses", "{label} · 有正在回复的会话")
                }
                Some(WorkspaceStatusGroup::Unread) => {
                    tf!("{label} · Unread responses", "{label} · 有已完成未读")
                }
                None => label.to_owned(),
            };
            let icon_color = if open_active {
                cx.theme().ring
            } else if active {
                cx.theme().foreground
            } else {
                surfaces.soft
            };
            div()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .child(
                    Button::new(id)
                        .ghost()
                        .size(px(34.))
                        .px_0()
                        .rounded(px(10.))
                        .cursor_pointer()
                        .border_1()
                        .border_color(if open_active {
                            surfaces.accent_edge
                        } else {
                            transparent_black()
                        })
                        .when(open_active, |b| b.bg(surfaces.tint))
                        .when(active && !open_active, |b| {
                            b.bg(surfaces.over.opacity(0.65))
                        })
                        .accessibility_label(label)
                        .tooltip(tip)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(icon_color)
                                .child(Icon::new(icon).with_size(px(17.))),
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.select_nav_section(section, cx);
                        })),
                )
                .when_some(dot_color, |d, color| {
                    let slot = match section {
                        NavSection::Projects => 0usize,
                        NavSection::Conversations => 1,
                        NavSection::BotsAndGroups => 2,
                        NavSection::Schedules => 3,
                    };
                    d.child(
                        div()
                            .absolute()
                            .top(px(5.))
                            .right(px(5.))
                            .child(effects::pulse_beacon(("left-nav-beacon", slot), color, 6.)),
                    )
                })
        };

        let memory_active = matches!(self.form, Some(Form::Memory { .. }));
        let memory_btn = Button::new("activity-memory-center")
            .ghost()
            .size(px(34.))
            .px_0()
            .rounded(px(10.))
            .disabled(busy || !ready)
            .when(!busy && ready, |b| b.cursor_pointer())
            .border_1()
            .border_color(if memory_active {
                surfaces.accent_edge
            } else {
                transparent_black()
            })
            .when(memory_active, |b| b.bg(surfaces.tint))
            .accessibility_label(t("Memory Center", "记忆中心"))
            .tooltip(t("Memory Center", "记忆中心"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(if memory_active {
                        cx.theme().ring
                    } else {
                        surfaces.soft
                    })
                    .child(Icon::new(Asset::Brain).with_size(px(17.))),
            )
            .on_click(cx.listener(|s, _, w, cx| {
                if matches!(s.form, Some(Form::Memory { .. })) {
                    s.click(Click::Cancel, w, cx);
                } else {
                    s.click(
                        Click::Form(Form::Memory {
                            scope: MemoryScope::Global,
                        }),
                        w,
                        cx,
                    );
                }
            }));

        let archived_active = matches!(self.form, Some(Form::AllArchives));
        let archived_btn = Button::new("sidebar-archived")
            .ghost()
            .size(px(34.))
            .px_0()
            .rounded(px(10.))
            .disabled(busy || !ready)
            .when(!busy && ready, |b| b.cursor_pointer())
            .border_1()
            .border_color(if archived_active {
                surfaces.accent_edge
            } else {
                transparent_black()
            })
            .when(archived_active, |b| b.bg(surfaces.tint))
            .accessibility_label(if archived_total > 0 {
                tf!("Archived ({archived_total})", "已归档（{archived_total}）")
            } else {
                t("Archived", "已归档").into()
            })
            .tooltip(if archived_total > 0 {
                tf!(
                    "Archived sessions ({archived_total})",
                    "已归档会话（{archived_total}）"
                )
            } else {
                t("Archived sessions", "已归档会话").into()
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(if archived_active {
                        cx.theme().ring
                    } else {
                        surfaces.soft
                    })
                    .child(Icon::new(Asset::Archive).with_size(px(17.))),
            )
            .on_click(cx.listener(|s, _, w, cx| {
                if matches!(s.form, Some(Form::AllArchives)) {
                    s.click(Click::Cancel, w, cx);
                } else {
                    s.click(Click::Form(Form::AllArchives), w, cx);
                }
            }));

        let dark = cx.theme().is_dark();
        let theme_label = if dark {
            t("Switch to light theme", "切换为浅色主题")
        } else {
            t("Switch to dark theme", "切换为深色主题")
        };
        let theme_btn = Button::new("activity-theme-toggle")
            .ghost()
            .size(px(34.))
            .px_0()
            .rounded(px(10.))
            .cursor_pointer()
            .accessibility_label(theme_label)
            .tooltip(theme_label)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(surfaces.soft)
                    .child(if dark { sun_icon() } else { moon_icon() }.with_size(px(17.))),
            )
            .on_click(cx.listener(|s, _, w, cx| s.click(Click::ToggleTheme, w, cx)));

        let settings_active = self.settings.open;
        let settings_btn = Button::new("settings-open")
            .ghost()
            .size(px(34.))
            .px_0()
            .rounded(px(10.))
            .disabled(!ready)
            .when(ready, |b| b.cursor_pointer())
            .border_1()
            .border_color(if settings_active {
                surfaces.accent_edge
            } else {
                transparent_black()
            })
            .when(settings_active, |b| b.bg(surfaces.tint))
            .accessibility_label(t("Settings", "设置"))
            .tooltip(t("Settings (Ctrl+,)", "设置（Ctrl+,）"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(if settings_active {
                        cx.theme().ring
                    } else {
                        surfaces.soft
                    })
                    .child(Icon::new(Asset::Settings).with_size(px(17.))),
            )
            .on_click(cx.listener(|s, _, w, cx| s.open_settings_dialog(w, cx)));

        col()
            .w(px(ACTIVITY_BAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .py_1()
            .px(px(5.))
            .items_center()
            .justify_between()
            .child(
                col()
                    .w_full()
                    .items_center()
                    .gap_1p5()
                    .child(nav_button(
                        "activity-nav-projects",
                        NavSection::Projects,
                        Asset::Folder,
                        t("Projects", "项目"),
                        cx,
                    ))
                    .child(nav_button(
                        "activity-nav-conversations",
                        NavSection::Conversations,
                        Asset::MessageSquare,
                        t("Chats", "对话"),
                        cx,
                    ))
                    .child(nav_button(
                        "activity-nav-bots-groups",
                        NavSection::BotsAndGroups,
                        Asset::BotMessageSquare,
                        t("Bots & Groups", "Bot 与群聊"),
                        cx,
                    ))
                    .child(nav_button(
                        "activity-nav-schedules",
                        NavSection::Schedules,
                        Asset::Clock,
                        t("Schedules", "定时任务"),
                        cx,
                    )),
            )
            .child(
                col()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .child(memory_btn)
                    .child(archived_btn)
                    .child(theme_btn)
                    .child(
                        div()
                            .debug_selector(|| "activity-settings-slot".into())
                            .child(settings_btn),
                    ),
            )
    }

    pub(super) fn sidebar(&self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let library = &self.view.library;
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let raw_query = self.sidebar_search.read(cx).value().trim().to_lowercase();
        let searching = !raw_query.is_empty();
        let active_nav = self.ui_state.active_nav;
        let has_projects = library.projects.iter().any(|project| !project.scratch);
        let mut project_slots: Vec<usize> = Vec::new();
        let mut project_els: Vec<Div> = Vec::new();
        let mut conversations = None;
        for (index, project) in library.projects.iter().enumerate() {
            if project.scratch {
                if searching || active_nav == NavSection::Conversations {
                    conversations =
                        project
                            .workspace()
                            .zip(project.selected)
                            .and_then(|(workspace, slot)| {
                                self.sidebar_conversations(
                                    Click::NewSession(index, slot),
                                    workspace,
                                    &raw_query,
                                    &surfaces,
                                    window,
                                    cx,
                                )
                            });
                }
                continue;
            }
            if searching || active_nav == NavSection::Projects {
                let slot = project_slots.len();
                if let Some(el) =
                    self.sidebar_project(index, slot, &raw_query, &surfaces, window, cx)
                {
                    project_slots.push(index);
                    project_els.push(el);
                }
            }
        }
        let matched_projects = project_els.len();
        let can_reorder_projects = !searching && !self.is_processing() && matched_projects > 1;
        let projects = col()
            .gap_1()
            .on_children_prepainted(|bounds, _, cx| {
                drag_sort::record_layout(
                    drag_sort::SortListId::Projects,
                    drag_sort::SortAxis::Vertical,
                    bounds,
                    cx,
                );
            })
            .when(can_reorder_projects, |c| {
                let slots = project_slots.clone();
                c.on_drag_move(cx.listener(
                    |_, event: &DragMoveEvent<drag_sort::DragProject>, _, cx| {
                        if drag_sort::update_pointer(
                            &drag_sort::SortListId::Projects,
                            event.event.position,
                            None,
                            cx,
                        ) {
                            cx.notify();
                        }
                    },
                ))
                .can_drop(|drag, _, _| drag.downcast_ref::<drag_sort::DragProject>().is_some())
                .on_drop(cx.listener(
                    move |s, _: &drag_sort::DragProject, w, cx| {
                        if let Some((from, to)) =
                            drag_sort::take_drop(&drag_sort::SortListId::Projects, cx)
                            && from != to
                            && let (Some(&from_idx), Some(&to_idx)) =
                                (slots.get(from), slots.get(to))
                        {
                            s.click(Click::Run(Command::ReorderProject(from_idx, to_idx)), w, cx);
                        }
                    },
                ))
            })
            .children(project_els);
        let search_bar = row()
            .flex_shrink_0()
            .h(px(36.))
            .pl_2p5()
            .pr(px(4.))
            .mb_3()
            .gap_2()
            .rounded(px(11.))
            .bg(surfaces.inset)
            .border_1()
            .border_color(surfaces.line)
            .child(
                Icon::new(Asset::Search)
                    .with_size(px(14.))
                    .text_color(surfaces.sub),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.sidebar_search)
                        .appearance(false)
                        .h(px(28.))
                        .aria_label(t("Search", "搜索")),
                ),
            )
            .map(|bar| {
                if searching {
                    bar.child(
                        Button::new("clear-sidebar-search")
                            .ghost()
                            .xsmall()
                            .size(px(26.))
                            .rounded(px(6.))
                            .icon(IconName::Close)
                            .tooltip(t("Clear search", "清除搜索"))
                            .accessibility_label(t("Clear search", "清除搜索"))
                            .on_click(
                                cx.listener(|s, _, w, cx| s.click(Click::ClearSearch, w, cx)),
                            ),
                    )
                } else {
                    bar.child(
                        row()
                            .flex_shrink_0()
                            .justify_center()
                            .h(px(26.))
                            .px_1p5()
                            .rounded(px(6.))
                            .bg(surfaces.over)
                            .border_1()
                            .border_color(surfaces.line)
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(surfaces.sub)
                            .child("Ctrl K"),
                    )
                }
            });

        let projects_section = if !searching || matched_projects > 0 {
            Some(
                col()
                    .flex_shrink_0()
                    .min_w_0()
                    .gap_1()
                    .child(
                        row()
                            .group("sidebar-section-projects")
                            .flex_shrink_0()
                            .h(px(30.))
                            .justify_between()
                            .pl_2()
                            .pr(px(7.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(surfaces.sub)
                                    .child(t("Projects", "项目")),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .opacity(0.6)
                                    .group_hover("sidebar-section-projects", |s| s.opacity(1.))
                                    .child(
                                        self.toolbar_button(
                                            "add",
                                            t("Add project (Ctrl+O)", "添加项目（Ctrl+O）"),
                                            Asset::FolderPlus,
                                            Click::Form(Form::Project),
                                            cx,
                                        )
                                        .small()
                                        .size(px(24.))
                                        .rounded(px(7.)),
                                    ),
                            ),
                    )
                    .child(projects)
                    .when(!has_projects && !searching, |d| {
                        d.child(
                            div()
                                .px_2()
                                .py_1()
                                .child(hint(t("No projects added yet", "尚未添加项目"), cx)),
                        )
                    }),
            )
        } else {
            None
        };

        let mut sections: Vec<Div> = Vec::new();
        if searching {
            if let Some(section) = self.sidebar_schedules(&raw_query, &surfaces, window, cx) {
                sections.push(section.flex_shrink_0());
            }
            if let Some(section) = self.sidebar_bots(&raw_query, &surfaces, window, cx) {
                sections.push(section.flex_shrink_0());
            }
            if let Some(section) = self.group_sidebar(&raw_query, window, cx) {
                sections.push(section.flex_shrink_0());
            }
            if let Some(section) = conversations {
                sections.push(section.flex_shrink_0());
            }
            if let Some(section) = projects_section {
                sections.push(section.flex_shrink_0());
            }
        } else {
            match active_nav {
                NavSection::Projects => {
                    if let Some(section) = projects_section {
                        sections.push(section.flex_shrink_0());
                    }
                }
                NavSection::Conversations => {
                    if let Some(section) = conversations {
                        sections.push(section.flex_shrink_0());
                    }
                }
                NavSection::BotsAndGroups => {
                    if let Some(section) = self.sidebar_bots(&raw_query, &surfaces, window, cx) {
                        sections.push(section.flex_shrink_0());
                    }
                    if let Some(section) = self.group_sidebar(&raw_query, window, cx) {
                        sections.push(section.flex_shrink_0());
                    }
                }
                NavSection::Schedules => {
                    if let Some(section) = self.sidebar_schedules(&raw_query, &surfaces, window, cx)
                    {
                        sections.push(section.flex_shrink_0());
                    }
                }
            }
        }

        let mut list = col().id("sidebar-scroll").min_w_0();
        if sections.is_empty() && searching {
            list = list.child(
                div()
                    .px_2()
                    .py_2()
                    .child(hint(t("No matching results", "没有找到匹配的结果"), cx)),
            );
        } else {
            for (idx, section) in sections.into_iter().enumerate() {
                if idx > 0 {
                    list = list.child(
                        div()
                            .flex_shrink_0()
                            .h(px(1.))
                            .mx_2()
                            .my_3()
                            .bg(surfaces.line),
                    );
                }
                list = list.child(section);
            }
        }

        effects::glass_pane(
            col().w(px(width)).min_h_0().flex_shrink_0(),
            "pane-frost-left",
            surfaces.sidebar,
            &surfaces,
            window,
            cx,
        )
        .p(SIDEBAR_INSET)
        .child(search_bar)
        .child(
            scroll_edges::VerticalScroll::new(list)
                .track_scroll(&self.left_sidebar_scroll)
                .flex_1(),
        )
        .child(effects::pane_glass_rim(cx))
    }

    pub(super) fn shortcuts_options(&self, cx: &App) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let send_key = self.settings.general.send_key;
        let send_combos: &[&[&str]] = match send_key {
            SendKey::Enter => &[&["Enter"], &["Ctrl", "Enter"]],
            SendKey::ControlEnter => &[&["Ctrl", "Enter"]],
        };
        let newline_keys: &[&str] = match send_key {
            SendKey::Enter => &["Shift", "Enter"],
            SendKey::ControlEnter => &["Enter"],
        };

        let keycap = |label: &str| {
            div()
                .px_1p5()
                .py(px(1.5))
                .rounded(px(5.))
                .bg(surfaces.over)
                .border_1()
                .border_color(surfaces.line)
                .font_family(mono_font(cx))
                .text_size(px(11.))
                .line_height(px(14.))
                .text_color(cx.theme().foreground)
                .child(label.to_owned())
        };

        let shortcut_row = |label: &'static str, combos: &[&[&str]]| {
            let mut keys_row = row().gap_1().flex_shrink_0();
            for (combo_idx, combo) in combos.iter().enumerate() {
                if combo_idx > 0 {
                    keys_row = keys_row.child(div().text_xs().text_color(surfaces.sub).child("/"));
                }
                for (key_idx, key) in combo.iter().enumerate() {
                    if key_idx > 0 {
                        keys_row =
                            keys_row.child(div().text_xs().text_color(surfaces.sub).child("+"));
                    }
                    keys_row = keys_row.child(keycap(key));
                }
            }
            row()
                .w_full()
                .min_h(px(26.))
                .px_2()
                .py(px(3.))
                .rounded(px(7.))
                .justify_between()
                .gap_3()
                .hover(|style| style.bg(surfaces.over.opacity(0.65)))
                .child(
                    div()
                        .id(SharedString::from(format!("shortcut-label-{label}")))
                        .min_w_0()
                        .text_xs()
                        .text_color(cx.theme().foreground)
                        .truncate()
                        .tooltip(move |w, cx| Tooltip::new(label).build(w, cx))
                        .child(label),
                )
                .child(keys_row)
        };

        let section = |icon: Asset, title: &'static str, rows: Vec<Div>| {
            let count = rows.len();
            col()
                .rounded(px(10.))
                .bg(surfaces.over.opacity(0.4))
                .border_1()
                .border_color(surfaces.line)
                .p_1p5()
                .gap(px(2.))
                .child(
                    row()
                        .w_full()
                        .px_2()
                        .py_1()
                        .justify_between()
                        .gap_2()
                        .child(
                            row()
                                .gap_1p5()
                                .child(
                                    div()
                                        .w(px(3.))
                                        .h(px(12.))
                                        .rounded_full()
                                        .bg(cx.theme().ring),
                                )
                                .child(
                                    Icon::new(icon)
                                        .with_size(px(13.))
                                        .text_color(cx.theme().ring),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(cx.theme().foreground)
                                        .child(title),
                                ),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py(px(1.))
                                .rounded_full()
                                .bg(surfaces.tint)
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().ring)
                                .child(count.to_string()),
                        ),
                )
                .child(div().h(px(1.)).mx_1().mb(px(2.)).bg(surfaces.line))
                .children(rows)
        };

        let chat_rows = vec![
            shortcut_row(t("Send message", "发送消息"), send_combos),
            shortcut_row(
                t(
                    "Steer while queued (inject into current turn)",
                    "排队时插话（插入当前轮）",
                ),
                &[&["Ctrl", "Enter"]],
            ),
            shortcut_row(t("Insert newline", "输入框换行"), &[newline_keys]),
            shortcut_row(t("Focus chat input", "聚焦聊天输入框"), &[&["Ctrl", "L"]]),
            shortcut_row(
                t(
                    "Reference files / context / commands",
                    "引用文件 / 上下文 / 命令",
                ),
                &[&["@"], &["#"], &["/"]],
            ),
            shortcut_row(
                t("Navigate completion list", "候选弹窗上下选择"),
                &[&["↑"], &["↓"]],
            ),
            shortcut_row(
                t("Accept / close completion list", "候选弹窗确认 / 关闭"),
                &[&["Enter"], &["Tab"], &["Esc"]],
            ),
            shortcut_row(
                t("Paste image or file", "粘贴图片或文件"),
                &[&["Ctrl", "V"]],
            ),
            shortcut_row(
                t("Search messages in session", "搜索当前会话消息"),
                &[&["Ctrl", "F"]],
            ),
            shortcut_row(
                t("Next / previous search match", "搜索下一条 / 上一条"),
                &[&["Enter"], &["Shift", "Enter"]],
            ),
            shortcut_row(
                if self.settings.general.escape_stops_agent {
                    t("Stop agent / close overlay", "停止智能体 / 关闭浮层")
                } else {
                    t("Close dialogs and overlays", "关闭弹窗与浮层")
                },
                &[&["Esc"]],
            ),
        ];

        let nav_rows = vec![
            shortcut_row(t("New session", "新建会话"), &[&["Ctrl", "N"]]),
            shortcut_row(
                t(
                    "Jump to next pending / running session",
                    "跳转下一条待处理 / 进行中会话",
                ),
                &[&["Ctrl", "J"]],
            ),
            shortcut_row(
                t("Search sidebar projects & sessions", "搜索侧栏项目与会话"),
                &[&["Ctrl", "K"]],
            ),
            shortcut_row(t("Add local project", "添加本地项目"), &[&["Ctrl", "O"]]),
            shortcut_row(
                t("Toggle left sidebar", "展开 / 收起左侧栏"),
                &[&["Ctrl", "B"]],
            ),
            shortcut_row(
                t("Open / return from Settings", "打开 / 返回设置"),
                &[&["Ctrl", ","]],
            ),
        ];

        let panel_rows = vec![
            shortcut_row(t("Toggle Files panel", "切换文件面板"), &[&["Ctrl", "1"]]),
            shortcut_row(
                t(
                    "Toggle Review (Git changes) panel",
                    "切换审查（Git 变更）面板",
                ),
                &[&["Ctrl", "2"]],
            ),
            shortcut_row(
                t("Toggle Terminal panel", "切换终端面板"),
                &[&["Ctrl", "3"]],
            ),
            shortcut_row(
                t("Toggle Collaboration panel", "切换协作面板"),
                &[&["Ctrl", "4"]],
            ),
            shortcut_row(
                t("Toggle Browser panel", "切换浏览器面板"),
                &[&["Ctrl", "5"]],
            ),
            shortcut_row(
                t(
                    "Expand / restore right panel width",
                    "右侧面板铺满 / 还原应用宽度",
                ),
                &[&["Ctrl", "Shift", "M"]],
            ),
            shortcut_row(t("Open and focus terminal", "打开并聚焦终端"), &[&["F6"]]),
            shortcut_row(
                t("Paste text in terminal", "终端粘贴文本"),
                &[&["Ctrl", "V"], &["Shift", "Ins"]],
            ),
        ];

        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading(t("Shortcuts", "快捷键")))
            .child(section(
                Asset::MessageSquare,
                t("Sessions & Input", "会话与输入"),
                chat_rows,
            ))
            .child(section(
                Asset::Compass,
                t("Workspace & Navigation", "工作区与导航"),
                nav_rows,
            ))
            .child(section(
                Asset::PanelRight,
                t("Right Panel & Terminal", "右侧面板与终端"),
                panel_rows,
            ))
    }

    fn sidebar_row_feedback(
        &self,
        row: Stateful<Div>,
        target: SidebarRow,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme();
        let pressed = !cx.has_active_drag() && self.pressed_sidebar_row == Some(target);
        row.when(!self.is_processing(), |row| {
            row.when(pressed, |row| row.bg(theme.button_active))
                .hover(|style| {
                    style.bg(if pressed {
                        theme.button_active
                    } else {
                        theme.button_hover
                    })
                })
                .capture_any_mouse_down(cx.listener(move |s, event: &MouseDownEvent, _, cx| {
                    if event.button == MouseButton::Left {
                        s.pressed_sidebar_row = Some(target);
                        cx.notify();
                    }
                }))
        })
    }

    fn sidebar_project(
        &self,
        index: usize,
        slot: usize,
        query: &str,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let project = &self.view.library.projects[index];
        let name = project.name();
        let project_matches = matches_query(&name, query);
        let matching_workspaces: Vec<usize> = project
            .workspaces
            .iter()
            .enumerate()
            .filter(|(_, workspace)| {
                project_matches
                    || matches_query(&workspace.name, query)
                    || workspace
                        .sessions
                        .iter()
                        .any(|s| !s.archived && s.is_regular() && matches_query(&s.name, query))
            })
            .map(|(idx, _)| idx)
            .collect();
        if !query.is_empty() && !project_matches && matching_workspaces.is_empty() {
            return None;
        }
        let expanded = !query.is_empty() || self.expanded_projects.contains(&index);
        let show_workspaces = expanded && !matching_workspaces.is_empty();
        let reveal_id: ElementId = SharedString::from(format!(
            "project-workspaces-reveal-{}",
            project.dir.display()
        ))
        .into();
        let reveal_progress =
            sidebar_reveal_progress(reveal_id.clone(), show_workspaces, window, cx);
        let chevron_progress = sidebar_reveal_progress(
            SharedString::from(format!("project-chevron-{}", project.dir.display())).into(),
            expanded,
            window,
            cx,
        );
        let can_reorder_projects = query.is_empty()
            && !self.is_processing()
            && self
                .view
                .library
                .projects
                .iter()
                .filter(|p| !p.scratch)
                .count()
                > 1;
        let can_reorder_workspaces =
            query.is_empty() && !self.is_processing() && project.workspaces.len() > 1;
        let project_motion =
            drag_sort::slot_motion(&drag_sort::SortListId::Projects, slot, window, cx);
        let project_ghost = drag_sort::GhostSpec {
            label: SharedString::from(name.clone()),
            subtitle: None,
            icon: drag_sort::GhostIcon::Asset(if expanded {
                Asset::FolderOpen
            } else {
                Asset::Folder
            }),
            icon_color: Some(surfaces.soft),
            size: None,
            max_height: Some(px(38.)),
            radius: ITEM_RADIUS,
            compact: false,
            frosted: self.settings.appearance.frosted_glass,
        };
        let header_button = ButtonCustomVariant::new(cx);
        let header = self
            .sidebar_row_feedback(
                row()
                    .id(("project-header", index))
                    .rounded(ITEM_RADIUS)
                    .pr(px(7.)),
                SidebarRow::Project(index),
                cx,
            )
            .when(can_reorder_projects, |r| {
                r.on_drag(
                    drag_sort::DragProject {
                        slot,
                        spec: project_ghost,
                    },
                    |drag, _, _, cx| {
                        let mut spec = drag.spec.clone();
                        spec.size = drag_sort::begin_drag(
                            drag_sort::SortListId::Projects,
                            drag_sort::SortAxis::Vertical,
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
                    s.show_project_menu(index, event, w, cx);
                }),
            );
        let project_label = truncated_label(
            SharedString::from(format!("project-label-{}", project.dir.display())),
            name.clone(),
            window.rem_size() * 0.875,
            FontWeight::SEMIBOLD,
            window,
            cx,
        )
        .ml_1()
        .flex_1();
        let project_block = col()
            .min_w_0()
            .child(
                header.child(
                    Button::new(("project", index))
                        .custom(header_button)
                        .focus_ring(false)
                        .small()
                        .h(px(38.))
                        .flex_1()
                        .min_w_0()
                        .w_auto()
                        .pl_2()
                        .pr_0()
                        .rounded(ITEM_RADIUS)
                        .font_weight(FontWeight::SEMIBOLD)
                        .disabled(self.is_processing())
                        .when(!self.is_processing(), |b| b.cursor_pointer())
                        .accessibility_label(tf!("Project · {name}", "项目 · {name}"))
                        .icon(
                            Icon::new(if expanded {
                                Asset::FolderOpen
                            } else {
                                Asset::Folder
                            })
                            .with_size(px(17.))
                            .text_color(surfaces.soft),
                        )
                        .child(project_label)
                        .child(
                            row().size(px(24.)).flex_shrink_0().justify_center().child(
                                Icon::new(IconName::ChevronRight)
                                    .rotate(percentage(chevron_progress * 0.25))
                                    .with_size(px(13.))
                                    .text_color(surfaces.sub),
                            ),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| {
                            if cx.has_active_drag() {
                                return;
                            }
                            s.click(Click::ToggleProject(index), w, cx);
                        })),
                ),
            )
            .when(
                !matching_workspaces.is_empty() && (show_workspaces || reveal_progress > 0.),
                |group| {
                    let count = matching_workspaces.len();
                    let ws_list_id = drag_sort::SortListId::Workspaces(index);
                    let ws_prepaint = ws_list_id.clone();
                    let ws_move = ws_list_id.clone();
                    let ws_drop = ws_list_id;
                    let ws_indices = matching_workspaces.clone();
                    let workspaces_col = col()
                        .on_children_prepainted(move |bounds, _, cx| {
                            drag_sort::record_layout(
                                ws_prepaint.clone(),
                                drag_sort::SortAxis::Vertical,
                                bounds,
                                cx,
                            );
                        })
                        .id(("project-workspaces", index))
                        .role(Role::Group)
                        .aria_label(tf!("Project workspaces · {name}", "项目工作区 · {name}"))
                        .ml(px(16.))
                        .pl(px(11.))
                        .mt_0p5()
                        .mb_1p5()
                        .when(can_reorder_workspaces, |c| {
                            c.on_drag_move(cx.listener(
                                move |_, event: &DragMoveEvent<drag_sort::DragWorkspace>, _, cx| {
                                    if event.drag(cx).project == index
                                        && drag_sort::update_pointer(
                                            &ws_move,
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
                                drag.downcast_ref::<drag_sort::DragWorkspace>()
                                    .is_some_and(|d| d.project == index)
                            })
                            .on_drop(cx.listener(
                                move |s, drag: &drag_sort::DragWorkspace, w, cx| {
                                    if drag.project != index {
                                        return;
                                    }
                                    if let Some((from, to)) = drag_sort::take_drop(&ws_drop, cx)
                                        && from != to
                                        && let (Some(&from_ws), Some(&to_ws)) =
                                            (ws_indices.get(from), ws_indices.get(to))
                                    {
                                        s.click(
                                            Click::Run(Command::ReorderWorkspace(
                                                index, from_ws, to_ws,
                                            )),
                                            w,
                                            cx,
                                        );
                                    }
                                },
                            ))
                        })
                        .children(matching_workspaces.into_iter().enumerate().map(
                            |(slot, workspace)| {
                                let is_last = slot + 1 == count;
                                self.sidebar_workspace(
                                    index,
                                    workspace,
                                    slot,
                                    is_last,
                                    can_reorder_workspaces,
                                    surfaces,
                                    window,
                                    cx,
                                )
                            },
                        ));
                    group.child(sidebar_reveal_panel(
                        reveal_id,
                        reveal_progress,
                        workspaces_col,
                        window,
                        cx,
                    ))
                },
            );
        Some(drag_sort::wrap_animated_slot(
            project_block,
            project_motion,
            ITEM_RADIUS,
            cx,
        ))
    }

    pub(super) fn bot_topics(
        &self,
        bot_id: Uuid,
    ) -> Vec<(&Conversation, SessionStatus, Option<&str>)> {
        struct Entry<'a> {
            project_idx: usize,
            session_idx: usize,
            activity: Option<chrono::DateTime<chrono::Local>>,
            session: &'a Conversation,
            status: SessionStatus,
            workspace: Option<&'a str>,
        }
        let mut collected = Vec::new();
        for (project_idx, project) in self.view.library.projects.iter().enumerate() {
            for workspace in &project.workspaces {
                let ws_label = (!project.scratch).then_some(workspace.name.as_str());
                for (session_idx, session) in workspace.sessions.iter().enumerate() {
                    if !session.archived && session.is_regular() && session.bot_id == Some(bot_id) {
                        let status = self.chats.session_status(session);
                        let activity = self
                            .chats
                            .unread_at(&session.slug)
                            .or_else(|| self.chats.last_activity_at(&session.slug));
                        collected.push(Entry {
                            project_idx,
                            session_idx,
                            activity,
                            session,
                            status,
                            workspace: ws_label,
                        });
                    }
                }
            }
        }
        collected.sort_by(|a, b| {
            b.activity
                .cmp(&a.activity)
                .then_with(|| b.session_idx.cmp(&a.session_idx))
                .then_with(|| b.project_idx.cmp(&a.project_idx))
        });
        collected
            .into_iter()
            .map(|item| (item.session, item.status, item.workspace))
            .collect()
    }

    fn sidebar_bots(
        &self,
        query: &str,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let bots = &self.view.library.global_bots;
        let searching = !query.trim().is_empty();
        let active_slug = (!self.in_schedule_view())
            .then(|| self.view.library.session().map(|s| s.slug.as_str()))
            .flatten();
        let busy = self.is_processing();
        let can_open_chat =
            self.view.library.scratch_workspace().is_some() || self.view.work_dir.is_some();

        let can_reorder_bots = !searching && !busy && bots.len() > 1;
        let mut cards = Vec::new();
        for (bot_index, bot) in bots.iter().enumerate() {
            let topics = self.bot_topics(bot.id);
            let bot_matches = matches_query(&bot.name, query) || matches_query(&bot.prompt, query);
            let topic_matches = topics.iter().any(|(s, _, _)| matches_query(&s.name, query));
            if searching && !bot_matches && !topic_matches {
                continue;
            }
            cards.push(self.sidebar_bot_card(
                bot_index,
                bot,
                &topics,
                active_slug,
                searching && topic_matches,
                busy,
                can_open_chat,
                can_reorder_bots,
                surfaces,
                window,
                cx,
            ));
        }

        if searching && cards.is_empty() {
            return None;
        }

        let theme = cx.theme();

        let header = row()
            .group("sidebar-section-bots")
            .flex_shrink_0()
            .h(px(30.))
            .pl_2()
            .pr(px(7.))
            .gap_1()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(surfaces.sub)
                    .child("Bot"),
            )
            .child(
                row()
                    .items_center()
                    .gap_0p5()
                    .flex_shrink_0()
                    .opacity(0.6)
                    .group_hover("sidebar-section-bots", |s| s.opacity(1.))
                    .child(
                        self.toolbar_button(
                            "sidebar-new-bot",
                            t("New Bot", "新建 Bot"),
                            Asset::Plus,
                            Click::Form(Form::BotEditor(None)),
                            cx,
                        )
                        .small()
                        .size(px(24.))
                        .rounded(px(7.)),
                    ),
            );

        let body = if cards.is_empty() {
            col().child(
                row()
                    .id("sidebar-empty-bot-cta")
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded(px(12.))
                    .bg(surfaces.card.opacity(0.65))
                    .border_1()
                    .border_color(surfaces.line)
                    .cursor_pointer()
                    .hover(|s| {
                        s.border_color(theme.ring.opacity(0.55))
                            .bg(surfaces.over.opacity(0.6))
                    })
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.click(Click::Form(Form::BotEditor(None)), w, cx);
                    }))
                    .child(
                        row()
                            .size(px(28.))
                            .rounded(px(8.))
                            .flex_shrink_0()
                            .justify_center()
                            .bg(theme.primary.opacity(0.11))
                            .child(
                                Icon::new(Asset::Bot)
                                    .with_size(px(14.))
                                    .text_color(theme.primary),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(t("Create a dedicated Bot", "创建专属 Bot")),
                            )
                            .child(div().text_xs().text_color(surfaces.sub).truncate().child(t(
                                "Custom persona + dedicated memory",
                                "独立人设 + 专属记忆",
                            ))),
                    )
                    .child(
                        Icon::new(Asset::Plus)
                            .with_size(px(13.))
                            .text_color(surfaces.sub),
                    ),
            )
        } else {
            let bot_ids: Vec<Uuid> = bots.iter().map(|b| b.id).collect();
            col()
                .gap_1p5()
                .on_children_prepainted(|bounds, _, cx| {
                    drag_sort::record_layout(
                        drag_sort::SortListId::Bots,
                        drag_sort::SortAxis::Vertical,
                        bounds,
                        cx,
                    );
                })
                .when(can_reorder_bots, |c| {
                    c.on_drag_move(cx.listener(
                        |_, event: &DragMoveEvent<drag_sort::DragBot>, _, cx| {
                            if drag_sort::update_pointer(
                                &drag_sort::SortListId::Bots,
                                event.event.position,
                                None,
                                cx,
                            ) {
                                cx.notify();
                            }
                        },
                    ))
                    .can_drop(|drag, _, _| drag.downcast_ref::<drag_sort::DragBot>().is_some())
                    .on_drop(cx.listener(
                        move |s, _: &drag_sort::DragBot, w, cx| {
                            if let Some((from, to)) =
                                drag_sort::take_drop(&drag_sort::SortListId::Bots, cx)
                                && from != to
                                && let (Some(&from_id), Some(&to_id)) =
                                    (bot_ids.get(from), bot_ids.get(to))
                            {
                                s.click(
                                    Click::Run(Command::ReorderGlobalBot(from_id, to_id)),
                                    w,
                                    cx,
                                );
                            }
                        },
                    ))
                })
                .children(cards)
        };

        Some(col().min_w_0().gap_1().child(header).child(body))
    }

    #[allow(clippy::too_many_arguments)]
    fn sidebar_bot_card(
        &self,
        index: usize,
        bot: &Bot,
        topics: &[(&Conversation, SessionStatus, Option<&str>)],
        active_slug: Option<&str>,
        force_expand: bool,
        busy: bool,
        can_open_chat: bool,
        can_reorder: bool,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let is_active = active_slug
            .is_some_and(|slug| topics.iter().any(|(session, _, _)| session.slug == slug));
        let can_chat = can_open_chat && self.settings.can_use_provider(bot.agent);

        let highlight_status = topics
            .iter()
            .map(|(_, status, _)| *status)
            .find(|s| {
                matches!(
                    s,
                    SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed
                )
            })
            .or_else(|| {
                topics
                    .iter()
                    .map(|(_, status, _)| *status)
                    .find(|s| matches!(s, SessionStatus::Running | SessionStatus::Queued))
            })
            .or_else(|| {
                topics
                    .iter()
                    .map(|(_, status, _)| *status)
                    .find(|s| *s == SessionStatus::Unread)
            });

        let badge_dot_color = match highlight_status {
            Some(SessionStatus::Failed) => Some(theme.danger),
            Some(SessionStatus::Approval | SessionStatus::Question) => Some(theme.warning),
            Some(SessionStatus::Running | SessionStatus::Queued) => Some(theme.primary),
            Some(SessionStatus::Unread) => Some(theme.ring),
            _ => None,
        };

        let (subtitle_text, subtitle_color) = match highlight_status {
            Some(SessionStatus::Approval) => {
                (t("Pending approval", "待审批").to_owned(), theme.warning)
            }
            Some(SessionStatus::Question) => {
                (t("Needs input", "等待回答").to_owned(), theme.warning)
            }
            Some(SessionStatus::Failed) => (t("Reply error", "回复异常").to_owned(), theme.danger),
            Some(SessionStatus::Running) => (t("Thinking…", "思考中…").to_owned(), theme.primary),
            Some(SessionStatus::Queued) => (t("Queued", "排队中").to_owned(), theme.primary),
            Some(SessionStatus::Unread) => (t("New reply", "有新回复").to_owned(), theme.ring),
            _ => (bot.agent.name().to_owned(), surfaces.sub),
        };

        let card_bg = if is_active {
            surfaces.tint
        } else {
            surfaces.card
        };
        let card_border = if is_active {
            surfaces.accent_edge
        } else {
            surfaces.line
        };

        let bot_id = bot.id;
        let weak = cx.entity().downgrade();

        let avatar = div()
            .relative()
            .size(px(30.))
            .flex_shrink_0()
            .rounded(px(9.))
            .bg(if is_active {
                theme.primary.opacity(0.16)
            } else {
                theme.primary.opacity(0.09)
            })
            .border_1()
            .border_color(if is_active {
                theme.primary.opacity(0.32)
            } else {
                theme.primary.opacity(0.18)
            })
            .flex()
            .items_center()
            .justify_center()
            .child(
                Icon::new(Asset::Bot)
                    .with_size(px(15.))
                    .text_color(theme.primary),
            )
            .when_some(badge_dot_color, |d, color| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(-2.))
                        .right(px(-2.))
                        .size(px(9.))
                        .rounded_full()
                        .bg(color)
                        .border(px(1.5))
                        .border_color(card_bg),
                )
            });

        let bot_name_weight = if is_active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        };
        let fg = theme.foreground;
        let bot_name_label = truncated_label(
            SharedString::from(format!("sidebar-bot-name-{}", bot.id)),
            bot.name.clone(),
            window.rem_size() * 0.875,
            bot_name_weight,
            window,
            cx,
        )
        .text_sm()
        .font_weight(bot_name_weight)
        .text_color(fg);

        let main_click = row()
            .id(SharedString::from(format!("sidebar-bot-{}", bot.id)))
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_1()
            .py_0p5()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|s| s.bg(surfaces.over.opacity(0.65)))
            .on_click(cx.listener(move |s, _, w, cx| {
                if cx.has_active_drag() {
                    return;
                }
                s.click(Click::OpenBot(bot_id), w, cx);
            }))
            .child(avatar)
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(bot_name_label)
                    .child(
                        row()
                            .min_w_0()
                            .items_center()
                            .gap_1()
                            .child(agent_icon(bot.agent, cx).with_size(px(11.)).flex_shrink_0())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(subtitle_color)
                                    .truncate()
                                    .child(subtitle_text),
                            ),
                    ),
            );

        let has_project_workspaces = self
            .view
            .library
            .projects
            .iter()
            .any(|project| !project.scratch && !project.workspaces.is_empty());

        let topic_button_base =
            Button::new(SharedString::from(format!("sidebar-bot-topic-{}", bot.id)))
                .ghost()
                .focus_ring(false)
                .xsmall()
                .size(px(24.))
                .rounded(px(7.))
                .icon(Asset::Plus)
                .disabled(busy || self.tx.is_none() || !can_chat)
                .tooltip(if can_chat {
                    tf!("New topic with \"{}\"", "与「{}」新建话题", bot.name)
                } else if !can_open_chat {
                    t("No available workspace directory", "当前无可用工作区目录").into()
                } else {
                    tf!(
                        "{} is currently unavailable",
                        "{} 当前不可用",
                        bot.agent.name()
                    )
                })
                .accessibility_label(tf!("New topic with {}", "与 {} 新建话题", bot.name));

        let new_topic_button: AnyElement = if !has_project_workspaces {
            topic_button_base
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.click(Click::NewBotTopic(bot_id), w, cx);
                }))
                .into_any_element()
        } else {
            let topic_weak = weak.clone();
            topic_button_base
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, cx| {
                    menu = menu.scrollable(true).max_h(px(320.));
                    let global_weak = topic_weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t("Global topic", "全局话题"))
                            .icon(Asset::Globe)
                            .on_click(move |_, w, cx| {
                                _ = global_weak.update(cx, |s, cx| {
                                    s.click(Click::NewBotTopic(bot_id), w, cx);
                                });
                            }),
                    );
                    let project_workspaces: Vec<(String, String, String)> = topic_weak
                        .read_with(cx, |s, _| {
                            s.view
                                .library
                                .projects
                                .iter()
                                .filter(|project| !project.scratch)
                                .flat_map(|project| {
                                    let project_name = project.name();
                                    project
                                        .workspaces
                                        .iter()
                                        .filter(|ws| ws.directory(project).is_dir())
                                        .map(move |ws| {
                                            (ws.id.clone(), project_name.clone(), ws.name.clone())
                                        })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if !project_workspaces.is_empty() {
                        menu = menu.separator();
                    }
                    for (ws_id, proj_name, ws_name) in &project_workspaces {
                        let w_weak = topic_weak.clone();
                        let ws_id = ws_id.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{proj_name} / {ws_name}"))
                                .icon(Asset::Folder)
                                .on_click(move |_, w, cx| {
                                    _ = w_weak.update(cx, |s, cx| {
                                        s.click(
                                            Click::StartBotInWorkspace(bot_id, ws_id.clone()),
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element()
        };

        let show_topic_drawer = topics.len() > 1 || (force_expand && !topics.is_empty());
        let expanded = force_expand || self.expanded_bots.contains(&bot.id);

        let latest_time = topics.first().and_then(|(session, _, _)| {
            self.chats
                .unread_at(&session.slug)
                .or_else(|| self.chats.last_activity_at(&session.slug))
                .map(format_short_time)
        });

        let bot_header_group = SharedString::from(format!("bot-card-header-{}", bot.id));
        let bot_motion = drag_sort::slot_motion(&drag_sort::SortListId::Bots, index, window, cx);
        let bot_ghost = drag_sort::GhostSpec {
            label: SharedString::from(bot.name.clone()),
            subtitle: Some(SharedString::from(bot.agent.name())),
            icon: drag_sort::GhostIcon::Asset(Asset::Bot),
            icon_color: Some(cx.theme().primary),
            size: None,
            max_height: Some(px(54.)),
            radius: px(12.),
            compact: false,
            frosted: self.settings.appearance.frosted_glass,
        };
        let mut card = col()
            .id(SharedString::from(format!("sidebar-bot-card-{bot_id}")))
            .w_full()
            .min_w_0()
            .rounded(px(12.))
            .border_1()
            .border_color(card_border)
            .bg(card_bg)
            .overflow_hidden()
            .when(can_reorder, |c| {
                c.on_drag(
                    drag_sort::DragBot {
                        slot: index,
                        spec: bot_ghost,
                    },
                    |drag, _, _, cx| {
                        let mut spec = drag.spec.clone();
                        spec.size = drag_sort::begin_drag(
                            drag_sort::SortListId::Bots,
                            drag_sort::SortAxis::Vertical,
                            drag.slot,
                            cx,
                        );
                        drag_sort::DragGhost::spawn(spec, cx)
                    },
                )
            })
            .child(
                row()
                    .group(bot_header_group.clone())
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .px_1p5()
                    .py_1p5()
                    .gap_1()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |s, event, w, cx| {
                            s.show_bot_menu(bot_id, event, w, cx);
                        }),
                    )
                    .child(main_click)
                    .child(
                        row()
                            .items_center()
                            .flex_shrink_0()
                            .opacity(0.)
                            .group_hover(bot_header_group, |s| s.opacity(1.))
                            .child(new_topic_button),
                    ),
            );

        if show_topic_drawer {
            let topics_reveal_id: ElementId =
                SharedString::from(format!("bot-topics-reveal-{}", bot.id)).into();
            let topics_progress =
                sidebar_reveal_progress(topics_reveal_id.clone(), expanded, window, cx);
            let hover_fg = cx.theme().foreground;
            let active_fg = cx.theme().primary;
            let toggle = row()
                .id(SharedString::from(format!("sidebar-bot-topics-{}", bot.id)))
                .w_full()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1()
                .border_t_1()
                .border_color(surfaces.line.opacity(0.65))
                .cursor_pointer()
                .text_xs()
                .text_color(surfaces.sub)
                .hover(move |s| s.bg(surfaces.over.opacity(0.5)).text_color(hover_fg))
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.click(Click::ToggleBotTopics(bot_id), w, cx);
                }))
                .child(
                    Icon::new(Asset::ChevronRight)
                        .rotate(percentage(topics_progress * 0.25))
                        .with_size(px(11.))
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(if topics.len() == 1 {
                            tf!("{} topic", "{} 个话题", topics.len())
                        } else {
                            tf!("{} topics", "{} 个话题", topics.len())
                        }),
                )
                .when_some(latest_time.filter(|_| !expanded), |d, time| {
                    d.child(div().flex_shrink_0().text_xs().child(time))
                });
            card = card.child(toggle);

            if expanded || topics_progress > 0. {
                let topic_font_size = window.rem_size() * 0.75;
                let mut topic_rows = Vec::with_capacity(topics.len());
                for (session, status, ws_label) in topics.iter() {
                    let selected = active_slug == Some(session.slug.as_str());
                    let slug = session.slug.clone();
                    let topic_label = strip_bot_run_prefix(&session.name, &bot.name);
                    let topic_time = self
                        .chats
                        .unread_at(&session.slug)
                        .or_else(|| self.chats.last_activity_at(&session.slug))
                        .map(format_short_time);
                    let icon: AnyElement = if shows_session_status_icon(*status) {
                        status_icon(*status, px(13.), cx)
                    } else {
                        Icon::new(Asset::MessageSquare)
                            .with_size(px(12.))
                            .text_color(if selected { active_fg } else { surfaces.sub })
                            .into_any_element()
                    };
                    let topic_weight = if selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    };
                    let topic_text = truncated_label(
                        SharedString::from(format!("bot-topic-label-{slug}")),
                        topic_label,
                        topic_font_size,
                        topic_weight,
                        window,
                        cx,
                    )
                    .flex_1()
                    .text_xs()
                    .text_color(if selected {
                        hover_fg
                    } else {
                        surfaces.soft
                    });
                    let ws_pill = ws_label.map(|ws| {
                        div()
                            .flex_shrink_0()
                            .max_w(relative(0.45))
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(5.))
                            .bg(surfaces.on)
                            .border_1()
                            .border_color(surfaces.line)
                            .text_size(px(11.))
                            .line_height(px(16.))
                            .text_color(surfaces.sub)
                            .child(truncated_label(
                                SharedString::from(format!("bot-topic-ws-{slug}")),
                                ws.to_owned(),
                                px(11.),
                                FontWeight::NORMAL,
                                window,
                                cx,
                            ))
                    });
                    topic_rows.push(
                        div()
                            .relative()
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener({
                                    let slug = slug.clone();
                                    move |s, event, w, cx| {
                                        s.show_session_menu(&slug, false, event, w, cx)
                                    }
                                }),
                            )
                            .child(
                                row()
                                    .id(SharedString::from(format!("bot-topic-row-{slug}")))
                                    .w_full()
                                    .min_w_0()
                                    .h(px(28.))
                                    .px_2()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded(px(7.))
                                    .cursor_pointer()
                                    .when(selected, |r| {
                                        r.bg(surfaces.over.opacity(0.9))
                                            .font_weight(FontWeight::MEDIUM)
                                    })
                                    .hover(|s| s.bg(surfaces.over.opacity(0.65)))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Run(Command::SelectSession(slug.clone())),
                                            w,
                                            cx,
                                        );
                                    }))
                                    .child(
                                        row()
                                            .size(px(14.))
                                            .flex_shrink_0()
                                            .justify_center()
                                            .child(icon),
                                    )
                                    .child(topic_text)
                                    .when_some(ws_pill, |d, pill| d.child(pill))
                                    .when_some(
                                        topic_time.filter(|_| ws_label.is_none()),
                                        |d, time| {
                                            d.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .text_color(surfaces.sub)
                                                    .child(time),
                                            )
                                        },
                                    ),
                            ),
                    );
                }
                card = card.child(sidebar_reveal_panel(
                    topics_reveal_id,
                    topics_progress,
                    col().px_1p5().pb_1p5().gap_0p5().children(topic_rows),
                    window,
                    cx,
                ));
            }
        }

        drag_sort::wrap_animated_slot(card, bot_motion, px(12.), cx)
    }

    fn show_bot_menu(
        &mut self,
        bot_id: Uuid,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_processing() {
            return;
        }
        cx.stop_propagation();
        let weak = cx.weak_entity();
        let item = |label, icon, action: Click| {
            let weak = weak.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |s, cx| s.click(action.clone(), window, cx));
                })
        };
        self.show_menu_at(event.position, window, cx, |menu| {
            menu.item(item(
                t("Bot memory", "专属记忆"),
                Asset::Brain,
                Click::Form(Form::Memory {
                    scope: MemoryScope::Bot(bot_id),
                }),
            ))
            .item(item(
                t("Persona & settings", "人设与配置"),
                Asset::Pencil,
                Click::Form(Form::BotEditor(Some(bot_id))),
            ))
            .separator()
            .item(item(
                t("Delete Bot", "删除 Bot"),
                Asset::Trash,
                Click::Form(Form::DeleteBot(bot_id)),
            ))
        });
    }

    fn sidebar_conversations(
        &self,
        new_session: Click,
        workspace: &WorkArea,
        query: &str,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let searching = !query.trim().is_empty();
        let active = (!self.in_schedule_view())
            .then(|| self.view.library.session())
            .flatten();
        let sessions: Vec<_> = workspace
            .sessions
            .iter()
            .rev()
            .filter(|session| {
                !session.archived
                    && session.is_regular()
                    && session
                        .bot_id
                        .is_none_or(|id| self.view.library.global_bot(id).is_none())
                    && matches_query(&session.name, query)
            })
            .collect();
        if searching && sessions.is_empty() {
            return None;
        }
        let row_font_size = window.rem_size() * 0.875;
        let mut rows = Vec::with_capacity(sessions.len());
        for session in sessions {
            let selected = active.is_some_and(|active| active.slug == session.slug);
            let status = self.chats.session_status(session);
            let show_status = shows_session_status_icon(status);
            let icon: AnyElement = if show_status {
                status_icon(status, SESSION_ICON_SIZE, cx)
            } else {
                agent_icon(session.agent, cx)
                    .with_size(SESSION_ICON_SIZE)
                    .into_any_element()
            };
            let timestamp = self
                .chats
                .unread_at(&session.slug)
                .or_else(|| self.chats.last_activity_at(&session.slug))
                .map(format_short_time);
            let slug = session.slug.clone();
            let label = session.name.clone();
            let label_el = truncated_label(
                SharedString::from(format!("conversation-label-{slug}")),
                label,
                row_font_size,
                if selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                },
                window,
                cx,
            )
            .flex_1();
            rows.push(
                div()
                    .relative()
                    .flex_shrink_0()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener({
                            let slug = slug.clone();
                            move |s, event, w, cx| s.show_session_menu(&slug, false, event, w, cx)
                        }),
                    )
                    .child(
                        Button::new(SharedString::from(format!("conversation-{slug}")))
                            .ghost()
                            .focus_ring(false)
                            .w_full()
                            .h(CONVERSATION_ROW_HEIGHT)
                            .px_2p5()
                            .rounded(ITEM_RADIUS)
                            .border_1()
                            .border_color(if selected {
                                surfaces.accent_edge
                            } else {
                                transparent_black()
                            })
                            .when(selected, |button| {
                                button.bg(surfaces.tint).font_weight(FontWeight::MEDIUM)
                            })
                            .disabled(self.is_processing())
                            .when(!self.is_processing(), |b| b.cursor_pointer())
                            .accessibility_label(self.chats.task_label(session))
                            .child(
                                row()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2p5()
                                    .text_sm()
                                    .text_color(if selected {
                                        cx.theme().foreground
                                    } else {
                                        surfaces.soft
                                    })
                                    .child(
                                        row()
                                            .size(SESSION_ICON_SIZE)
                                            .flex_shrink_0()
                                            .justify_center()
                                            .child(icon),
                                    )
                                    .child(label_el)
                                    .when_some(timestamp, |d, time| {
                                        d.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(surfaces.sub)
                                                .child(time),
                                        )
                                    }),
                            )
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(Click::Run(Command::SelectSession(slug.clone())), w, cx);
                            })),
                    ),
            );
        }
        let has_rows = !rows.is_empty();
        Some(
            col()
                .flex_shrink_0()
                .min_w_0()
                .gap_1()
                .child(
                    row()
                        .group("sidebar-section-conversations")
                        .flex_shrink_0()
                        .h(px(30.))
                        .pl_2()
                        .pr(px(7.))
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(surfaces.sub)
                                .child(t("Chats", "对话")),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .opacity(0.6)
                                .group_hover("sidebar-section-conversations", |s| s.opacity(1.))
                                .child(
                                    self.toolbar_button(
                                        "new-conversation",
                                        t("New chat", "新建对话"),
                                        Asset::Plus,
                                        new_session,
                                        cx,
                                    )
                                    .small()
                                    .size(px(24.))
                                    .rounded(px(7.)),
                                ),
                        ),
                )
                .when(has_rows, |d| {
                    d.child(
                        col()
                            .on_children_prepainted(cx.processor(|s, _, w, cx| {
                                if let Some(index) = s.reveal_conversation.take() {
                                    s.conversation_scroll.scroll_to_item(index);
                                    cx.defer_in(w, |_, _, cx| cx.notify());
                                }
                            }))
                            .id("conversation-list")
                            .role(Role::List)
                            .aria_label(t("Chat list", "对话列表"))
                            .flex_shrink_0()
                            .gap_0p5()
                            .children(rows),
                    )
                })
                .when(!has_rows && !searching, |d| {
                    d.child(div().px_2().py_1().child(hint(
                        t(
                            "No chats yet — click + above to start one",
                            "还没有对话，点击右上角 + 新建",
                        ),
                        cx,
                    )))
                }),
        )
    }

    fn workspace_group_sessions<'a>(
        &self,
        workspace: &'a WorkArea,
        group: WorkspaceStatusGroup,
    ) -> Vec<(&'a Conversation, SessionStatus)> {
        let mut items = workspace_status_sessions(workspace, group, |session| {
            self.chats.session_status(session)
        });
        if group == WorkspaceStatusGroup::Unread {
            items.sort_by_key(|(session, _)| self.chats.unread_at(&session.slug));
        }
        items
    }

    #[allow(clippy::too_many_arguments)]
    fn sidebar_workspace(
        &self,
        project_index: usize,
        index: usize,
        slot: usize,
        is_last: bool,
        can_reorder: bool,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let project = &self.view.library.projects[project_index];
        let workspace = &project.workspaces[index];
        let selected = !self.in_schedule_view()
            && self.view.library.selected_group().is_none()
            && self.view.library.selected_scheduled().is_none()
            && self.view.library.selected == Some(project_index)
            && project.selected == Some(index);
        let groups = [
            WorkspaceStatusGroup::Pending,
            WorkspaceStatusGroup::Running,
            WorkspaceStatusGroup::Unread,
        ];
        let merged_info = cleanable_merged_worktree(workspace, &self.workspace_merged, |session| {
            self.chats.session_status(session)
        });
        let icon = if merged_info.is_some() {
            Asset::GitMerge
        } else if workspace.worktree.is_some() {
            Asset::GitBranch
        } else {
            Asset::Layers
        };
        let icon_color = if merged_info.is_some() {
            surfaces.positive_badge_fg
        } else if selected {
            cx.theme().ring
        } else {
            surfaces.sub
        };
        let grouped: Vec<(WorkspaceStatusGroup, Vec<(&Conversation, SessionStatus)>)> = groups
            .into_iter()
            .map(|group| (group, self.workspace_group_sessions(workspace, group)))
            .filter(|(_, items)| !items.is_empty())
            .collect();
        let dense = grouped.len() >= 3;
        let expanded_group = self
            .expanded_workspace_groups
            .get(&workspace.id)
            .copied()
            .filter(|group| {
                grouped
                    .iter()
                    .any(|(g, items)| g == group && items.len() > 1)
            });

        let row_button = ButtonCustomVariant::new(cx);
        let ws_name_label = truncated_label(
            SharedString::from(format!("workspace-label-{}", workspace.id)),
            workspace.name.clone(),
            window.rem_size() * 0.875,
            if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            },
            window,
            cx,
        )
        .flex_1();
        let merged_tip = merged_info.map(|info| {
            tf!(
                "Branch {} merged into {}",
                "分支 {} 已合并到 {}",
                info.branch,
                info.base_branch
            )
        });
        let workspace_a11y = match merged_info {
            Some(info) => tf!(
                "Workspace · {} · Merged into {}",
                "工作区 · {} · 已合并到 {}",
                workspace.name,
                info.base_branch
            ),
            None => tf!("Workspace · {}", "工作区 · {}", workspace.name),
        };
        let title = Button::new(SharedString::from(workspace.id.clone()))
            .custom(row_button)
            .focus_ring(false)
            .small()
            .h(WORKSPACE_ROW_HEIGHT)
            .flex_1()
            .min_w_0()
            .w_auto()
            .px_2()
            .rounded(ITEM_RADIUS)
            .disabled(self.is_processing())
            .when(!self.is_processing(), |b| b.cursor_pointer())
            .when_some(merged_tip, |b, tip| b.tooltip(tip))
            .accessibility_label(workspace_a11y)
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .gap(if dense { px(6.) } else { px(8.) })
                    .text_sm()
                    .text_color(if selected {
                        cx.theme().foreground
                    } else {
                        surfaces.soft
                    })
                    .when(selected, |r| r.font_weight(FontWeight::SEMIBOLD))
                    .child(Icon::new(icon).with_size(px(14.)).text_color(icon_color))
                    .child(ws_name_label),
            )
            .on_click(cx.listener(move |s, _, w, cx| {
                if cx.has_active_drag() {
                    return;
                }
                s.click(
                    Click::Run(Command::SelectWorkspace(project_index, index)),
                    w,
                    cx,
                );
            }));

        let can_select = !self.is_processing() && self.tx.is_some();
        let workspace_id = workspace.id.clone();
        let counters: Vec<_> = grouped
            .iter()
            .map(|(group, items)| {
                let count = items.len();
                let expanded = expanded_group == Some(*group);
                let (group_label, fg, bg) = group_meta(*group, surfaces, cx);
                let tip = if count == 1 {
                    format!("{group_label} · {}", items[0].0.name)
                } else if is_zh() {
                    format!(
                        "{} {} 条{}会话",
                        if expanded { "收起" } else { "展开" },
                        count,
                        group_label
                    )
                } else {
                    format!(
                        "{} {} {} sessions",
                        if expanded { "Collapse" } else { "Expand" },
                        count,
                        group_label.to_lowercase()
                    )
                };
                let action = if count == 1 {
                    Click::Run(Command::SelectSession(items[0].0.slug.clone()))
                } else {
                    Click::ToggleWorkspaceStatus(workspace_id.clone(), *group)
                };
                Button::new(SharedString::from(format!(
                    "ws-counter-{}-{}",
                    workspace_id, *group as usize
                )))
                .ghost()
                .focus_ring(false)
                .xsmall()
                .h(px(26.))
                .min_w(if dense { px(30.) } else { px(36.) })
                .px(if dense { px(4.) } else { px(6.) })
                .rounded(px(8.))
                .bg(bg)
                .border_1()
                .border_color(if expanded {
                    fg.opacity(0.45)
                } else {
                    transparent_black()
                })
                .disabled(!can_select)
                .tooltip(tip.clone())
                .accessibility_label(tip)
                .child(
                    row()
                        .gap(if dense { px(2.) } else { px(4.) })
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(group_glyph(*group, fg))
                        .child(count.to_string()),
                )
                .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
            })
            .collect();

        let id_for_menu = workspace.id.clone();

        let status_item_font_size = window.rem_size() * 0.75;
        let status_list = expanded_group.and_then(|group| {
            let (_, items) = grouped.iter().find(|(g, _)| *g == group)?;
            if items.len() <= 1 {
                return None;
            }
            let mut list_rows = Vec::with_capacity(items.len());
            for (session, status) in items.iter() {
                let slug = session.slug.clone();
                let time = (group == WorkspaceStatusGroup::Unread)
                    .then(|| self.chats.unread_at(&slug).map(format_short_time))
                    .flatten();
                let item_label = truncated_label(
                    SharedString::from(format!("status-item-label-{slug}")),
                    session.name.clone(),
                    status_item_font_size,
                    FontWeight::NORMAL,
                    window,
                    cx,
                )
                .flex_1();
                list_rows.push(
                    Button::new(SharedString::from(format!("status-item-{slug}")))
                        .ghost()
                        .focus_ring(false)
                        .w_full()
                        .h(px(32.))
                        .px_2()
                        .rounded(px(8.))
                        .disabled(!can_select)
                        .when(can_select, |b| b.cursor_pointer())
                        .accessibility_label(format!("{} · {}", session.name, status.label()))
                        .child(
                            row()
                                .w_full()
                                .min_w_0()
                                .gap_2()
                                .text_xs()
                                .text_color(surfaces.soft)
                                .child(status_icon(*status, px(14.), cx))
                                .child(item_label)
                                .when_some(time, |d, time| {
                                    d.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(surfaces.sub)
                                            .child(time),
                                    )
                                }),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(Click::Run(Command::SelectSession(slug.clone())), w, cx);
                        })),
                );
            }
            Some(
                scroll_edges::VerticalScroll::new(
                    col()
                        .id(SharedString::from(format!("status-list-{}", workspace.id)))
                        .p_1()
                        .gap_0p5()
                        .children(list_rows),
                )
                .max_h(px(184.))
                .mt_1()
                .mb_1()
                .rounded(px(11.))
                .bg(surfaces.inset)
                .border_1()
                .border_color(surfaces.line),
            )
        });

        let ws_list_id = drag_sort::SortListId::Workspaces(project_index);
        let ws_motion = drag_sort::slot_motion(&ws_list_id, slot, window, cx);
        let ws_ghost = drag_sort::GhostSpec {
            label: SharedString::from(workspace.name.clone()),
            subtitle: None,
            icon: drag_sort::GhostIcon::Asset(icon),
            icon_color: Some(icon_color),
            size: None,
            max_height: Some(WORKSPACE_ROW_HEIGHT),
            radius: ITEM_RADIUS,
            compact: false,
            frosted: self.settings.appearance.frosted_glass,
        };

        let ws_row = self
            .sidebar_row_feedback(
                row()
                    .id(("workspace-header", project_index * 1000 + index))
                    .pr_1p5()
                    .gap(if dense { px(2.) } else { px(4.) })
                    .rounded(ITEM_RADIUS)
                    .border_1()
                    .border_color(if selected {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    })
                    .when(selected, |r| r.bg(surfaces.tint))
                    .when(can_reorder, |r| {
                        r.on_drag(
                            drag_sort::DragWorkspace {
                                project: project_index,
                                slot,
                                spec: ws_ghost,
                            },
                            move |drag, _, _, cx| {
                                let mut spec = drag.spec.clone();
                                spec.size = drag_sort::begin_drag(
                                    drag_sort::SortListId::Workspaces(project_index),
                                    drag_sort::SortAxis::Vertical,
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
                            s.show_workspace_menu(&id_for_menu, event, w, cx);
                        }),
                    ),
                SidebarRow::Workspace(project_index, index),
                cx,
            )
            .child(title)
            .children(counters);
        let ws_content = col().min_w_0().child(ws_row).children(status_list);
        let branch_y = WORKSPACE_ROW_HEIGHT / 2.;
        with_rounded_tree_connector(
            col().relative().min_w_0().when(!is_last, |d| d.pb_1()),
            px(-11.),
            branch_y,
            px(10.),
            px(10.),
            surfaces.line,
            is_last,
        )
        .child(drag_sort::wrap_animated_slot(
            ws_content,
            ws_motion,
            ITEM_RADIUS,
            cx,
        ))
    }

    fn show_project_menu(
        &mut self,
        project_index: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_processing() {
            return;
        }
        let Some(project) = self
            .view
            .library
            .projects
            .get(project_index)
            .filter(|p| !p.scratch)
        else {
            return;
        };
        let name = project.name();
        let memory_key = project.memory_key();
        cx.stop_propagation();
        let weak = cx.weak_entity();
        let item = |label, icon, form: Form| {
            let weak = weak.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |s, cx| s.click(Click::Form(form.clone()), window, cx));
                })
        };
        self.show_menu_at(event.position, window, cx, |menu| {
            menu.item(item(
                t("Rename project", "重命名项目"),
                Asset::Pencil,
                Form::RenameProject(project_index, name),
            ))
            .item(item(
                t("New workspace", "新建工作区"),
                Asset::Plus,
                Form::WorkArea(project_index),
            ))
            .separator()
            .item(item(
                t("Project memory", "项目记忆"),
                Asset::Brain,
                Form::Memory {
                    scope: crate::memory::MemoryScope::Project(memory_key),
                },
            ))
            .separator()
            .item(item(
                t("Delete project", "删除项目"),
                Asset::Trash,
                Form::DeleteProject(project_index),
            ))
        });
    }

    fn show_workspace_menu(
        &mut self,
        workspace_id: &str,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_processing() {
            return;
        }
        cx.stop_propagation();
        let weak = cx.weak_entity();
        let id = workspace_id.to_owned();
        let item = |label, icon, form: Form| {
            let weak = weak.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |s, cx| s.click(Click::Form(form.clone()), window, cx));
                })
        };
        self.show_menu_at(event.position, window, cx, |menu| {
            menu.item(item(
                t("Edit workspace", "编辑工作区"),
                Asset::Pencil,
                Form::EditWorkspace(id.clone()),
            ))
            .separator()
            .item(item(
                t("Delete workspace", "删除工作区"),
                Asset::Trash,
                Form::DeleteWorkspace(id),
            ))
        });
    }

    pub(super) fn pending_queue_button(
        &self,
        surfaces: &Surfaces,
        compact: bool,
        cx: &Context<Self>,
    ) -> Option<Button> {
        let summary = self.pending_queue_summary()?;
        let next = summary.next;
        let full_label = pending_queue_button_label(
            next.severity,
            summary.attention_count,
            summary.unread_count,
            summary.running_count,
            false,
        );
        let label = if compact {
            pending_queue_button_label(
                next.severity,
                summary.attention_count,
                summary.unread_count,
                summary.running_count,
                true,
            )
        } else {
            full_label.clone()
        };
        let target = next.target;
        let status_label = match next.status {
            SessionStatus::Approval => t("Pending approval", "待审批"),
            SessionStatus::Question => t("Needs input", "待回答"),
            SessionStatus::Failed => t("Error", "有错误"),
            SessionStatus::Unread => t("Unread", "已完成未读"),
            SessionStatus::Running => t("Running", "进行中"),
            other => other.label(),
        };
        let target_display = if next.same_workspace {
            next.label.clone()
        } else {
            format!("{} / {}", next.context_name, next.label)
        };
        let mut breakdown = Vec::new();
        if summary.attention_count > 0 {
            breakdown.push(tf!(
                "Needs attention {}",
                "需人工 {}",
                summary.attention_count
            ));
        }
        if summary.unread_count > 0 {
            breakdown.push(tf!("Unread {}", "已完成未读 {}", summary.unread_count));
        }
        if summary.running_count > 0 {
            breakdown.push(tf!("Running {}", "进行中 {}", summary.running_count));
        }
        let tip = if breakdown.len() > 1 {
            tf!(
                "Next: {} · {} (Ctrl+J)\n{}",
                "下一条：{} · {}（Ctrl+J）\n{}",
                status_label,
                target_display,
                breakdown.join(" · ")
            )
        } else {
            tf!(
                "Next: {} · {} (Ctrl+J)",
                "下一条：{} · {}（Ctrl+J）",
                status_label,
                target_display
            )
        };
        let (icon, fg, bg, border) = pending_queue_button_style(next.severity, surfaces, cx);
        let leading_icon: AnyElement = if next.severity == PendingSeverity::Running {
            effects::running_icon(px(14.), fg)
        } else {
            Icon::new(icon).with_size(px(14.)).into_any_element()
        };
        Some(
            Button::new("next-unread-session")
                .ghost()
                .h(px(32.))
                .px(if compact { px(8.) } else { px(10.) })
                .flex_shrink_0()
                .rounded(px(10.))
                .bg(bg)
                .border_1()
                .border_color(border)
                .disabled(self.is_processing())
                .tooltip(tip)
                .accessibility_label(tf!(
                    "{full_label} (Ctrl+J) · {status_label} · {target_display}",
                    "{full_label}（Ctrl+J）· {status_label} · {target_display}"
                ))
                .child(
                    row()
                        .gap(if compact { px(4.) } else { px(6.) })
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(leading_icon)
                        .child(div().whitespace_nowrap().child(label))
                        .child(Icon::new(Asset::ChevronRight).with_size(px(12.))),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.open_pending_target(target.clone(), w, cx);
                })),
        )
    }

    pub(super) fn standalone_session_strip(&self, _center_width: f32, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let active = self.view.library.session();
        row()
            .h(STRIP_HEIGHT)
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px_3p5()
            .gap_2()
            .border_b_1()
            .border_color(surfaces.line)
            .when_some(active, |d, session| {
                let name = session.name.clone();
                let tip = name.clone();
                let is_bot_session = session
                    .bot_id
                    .is_some_and(|id| self.view.library.global_bot(id).is_some());
                let icon: AnyElement = if is_bot_session {
                    Icon::new(Asset::Bot)
                        .with_size(px(15.))
                        .text_color(cx.theme().primary)
                        .flex_shrink_0()
                        .into_any_element()
                } else {
                    agent_icon(session.agent, cx)
                        .with_size(px(15.))
                        .flex_shrink_0()
                        .into_any_element()
                };
                d.child(
                    row()
                        .id("standalone-session-title")
                        .gap_2()
                        .min_w_0()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(surfaces.tab_active_fg)
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .child(icon)
                        .child(div().min_w_0().truncate().child(name)),
                )
            })
            .child(div().flex_1())
            .when_some(active, |d, session| {
                d.child(self.session_details_button(session, cx))
            })
    }

    pub(super) fn session_tabs(
        &self,
        workspace: &WorkArea,
        center_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let project = self
            .view
            .library
            .selected
            .expect("选中的工作区属于选中的项目");
        let workspace_index = self.view.library.projects[project]
            .selected
            .expect("选中的工作区有索引");
        let active = workspace.session();
        let has_sessions = workspace.sessions.iter().any(Conversation::is_regular);
        let workspace_id = workspace.id.clone();
        let pending = self.is_processing();
        let popover_bg = cx.theme().popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let weak_open = cx.weak_entity();
        let weak_content = cx.weak_entity();
        let ws_id_open = workspace_id.clone();
        let ws_id_content = workspace_id.clone();
        let session_list_trigger = Button::new("session-list")
            .ghost()
            .small()
            .size(px(30.))
            .flex_shrink_0()
            .rounded(px(8.))
            .icon(Asset::ListCollapse)
            .accessibility_label(t("Session manager", "会话管理"))
            .tooltip(t("Session manager", "会话管理"))
            .disabled(pending);
        let session_list = Popover::new("session-list-popover")
            .anchor(Anchor::TopRight)
            .offset(px(6.))
            .p_0()
            .w(px(368.))
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow)
            .on_open_change(move |open, _, cx| {
                if *open {
                    let ws_id = ws_id_open.clone();
                    let _ = weak_open.update(cx, |s, cx| {
                        s.ensure_session_list_tab(&ws_id);
                        cx.notify();
                    });
                }
            })
            .trigger(session_list_trigger)
            .content(move |_, window, cx| {
                let popover = cx.weak_entity();
                if let Some(workspace) = weak_content.upgrade() {
                    let max_body_h =
                        (f32::from(window.viewport_size().height) - 180.).clamp(160., 380.);
                    workspace.update(cx, |s, cx| {
                        s.session_list_popover_panel(
                            &ws_id_content,
                            weak_content.clone(),
                            popover,
                            max_body_h,
                            cx,
                        )
                    })
                } else {
                    div()
                }
            });

        let open_sessions: Vec<_> = workspace.open_tabs().collect();
        let open_count = open_sessions.len();
        let active_index = active.and_then(|selected| {
            open_sessions
                .iter()
                .position(|session| session.slug == selected.slug)
        });
        let reserved_right = 24.0
            + 34.0
            + 36.0
            + if active.is_some() { 36.0 } else { 0.0 }
            + if has_sessions { 36.0 } else { 0.0 };
        let estimated_strip_w = (center_width - reserved_right).max(80.0);
        let tab_max_w = compute_tab_max_width(estimated_strip_w);

        let tabs_list_id = drag_sort::SortListId::SessionTabs(workspace.id.clone());
        let can_reorder_tabs = !pending && open_count > 1;
        let tab_slugs: Vec<String> = open_sessions.iter().map(|s| s.slug.clone()).collect();
        let frosted = self.settings.appearance.frosted_glass;
        let mut tab_els = Vec::with_capacity(open_count);
        for (i, session) in open_sessions.into_iter().enumerate() {
            let slug = session.slug.clone();
            let selected = active.is_some_and(|s| s.slug == slug);
            let status = self.chats.session_status(session);
            let show_status = shows_session_status_icon(status);
            let is_bot_session = session
                .bot_id
                .is_some_and(|id| self.view.library.global_bot(id).is_some());
            let icon: AnyElement = if show_status {
                status_icon(status, px(14.), cx)
            } else if is_bot_session {
                Icon::new(Asset::Bot)
                    .with_size(px(14.))
                    .text_color(if selected {
                        cx.theme().primary
                    } else {
                        cx.theme().primary.opacity(0.75)
                    })
                    .into_any_element()
            } else {
                let mut ag = agent_icon(session.agent, cx).with_size(px(14.));
                if selected {
                    ag = ag.text_color(surfaces.tab_active_agent);
                } else {
                    ag = ag.opacity(0.8);
                }
                ag.into_any_element()
            };
            let tab_hover_bg = surfaces.over.opacity(0.65);
            let soft_fg = surfaces.soft;
            let close_slug = slug.clone();
            let menu_slug = slug.clone();
            let tab_tip = session.name.clone();
            let compact_tab = tab_max_w < 124.0;
            let motion = drag_sort::slot_motion(&tabs_list_id, i, window, cx);
            let drag_list = tabs_list_id.clone();
            let ghost = drag_sort::GhostSpec {
                label: SharedString::from(session.name.clone()),
                subtitle: None,
                icon: if is_bot_session {
                    drag_sort::GhostIcon::Asset(Asset::Bot)
                } else {
                    drag_sort::GhostIcon::Agent(session.agent)
                },
                icon_color: Some(if is_bot_session {
                    cx.theme().primary
                } else {
                    surfaces.tab_active_agent
                }),
                size: None,
                max_height: Some(px(32.)),
                radius: px(10.),
                compact: true,
                frosted,
            };
            let tab_el = BaseTab::new(SharedString::from(format!("session-tab-{slug}")))
                .selected(selected)
                .disabled(pending)
                .set_position(i + 1, open_count)
                .accessibility_label(self.chats.task_label(session))
                .h(px(32.))
                .px(if compact_tab { px(6.) } else { px(10.) })
                .flex()
                .flex_row()
                .items_center()
                .gap(if compact_tab { px(4.) } else { px(6.) })
                .flex_shrink_0()
                .max_w(px(tab_max_w))
                .rounded(px(10.))
                .border_1()
                .text_size(rems(0.8125))
                .line_height(relative(1.45))
                .cursor_pointer()
                .when(selected, |tab| {
                    tab.bg(surfaces.tab_active_bg)
                        .border_color(surfaces.tab_active_border)
                        .text_color(surfaces.tab_active_fg)
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!selected, |tab| {
                    tab.bg(transparent_black())
                        .border_color(transparent_black())
                        .text_color(surfaces.tab_inactive_fg)
                        .hover(move |style| style.bg(tab_hover_bg).text_color(soft_fg))
                })
                .when(can_reorder_tabs, |tab| {
                    tab.on_drag(
                        drag_sort::DragSessionTab {
                            list: drag_list.clone(),
                            slot: i,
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
                        s.show_session_menu(&menu_slug, true, event, w, cx);
                    }),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    if !selected || s.form.is_some() {
                        s.click(Click::Run(Command::SelectSession(slug.clone())), w, cx);
                    }
                }))
                .tooltip(move |window, cx| wrapped_tooltip(tab_tip.clone(), window, cx))
                .child(
                    row()
                        .id(SharedString::from(format!(
                            "session-tab-icon-{}",
                            session.slug
                        )))
                        .size(px(15.))
                        .flex_shrink_0()
                        .justify_center()
                        .when(show_status, |el| {
                            el.tooltip(move |window, cx| {
                                Tooltip::new(status.label()).build(window, cx)
                            })
                        })
                        .child(icon),
                )
                .child(
                    div()
                        .flex_shrink(1.)
                        .min_w_0()
                        .truncate()
                        .child(session.name.clone()),
                )
                .child(
                    Button::new(SharedString::from(format!("close-tab-{close_slug}")))
                        .ghost()
                        .focus_ring(false)
                        .xsmall()
                        .size(px(18.))
                        .flex_shrink_0()
                        .rounded(px(4.))
                        .icon(
                            Icon::new(IconName::Close)
                                .with_size(px(11.))
                                .text_color(surfaces.mut_fg),
                        )
                        .accessibility_label(tf!("Close tab · {}", "关闭标签 · {}", session.name))
                        .tooltip(tf!("Close tab · {}", "关闭标签 · {}", session.name))
                        .disabled(pending)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(Click::CloseSession(close_slug.clone()), w, cx);
                        })),
                );
            tab_els.push(drag_sort::wrap_animated_tab(
                tab_el,
                motion,
                px(10.),
                false,
                cx,
            ));
        }

        let prepaint_tabs = tabs_list_id.clone();
        let move_tabs = tabs_list_id.clone();
        let check_tabs = tabs_list_id.clone();
        let drop_tabs = tabs_list_id;
        let drop_ws = workspace.id.clone();
        let same_strip_identity = self.session_tab_reveal.workspace_id == workspace.id
            && self.session_tab_reveal.active_slug.as_deref()
                == active.map(|session| session.slug.as_str())
            && self.session_tab_reveal.active_index == active_index
            && self.session_tab_reveal.open_count == open_count
            && self.session_tab_reveal.epoch == self.session_tab_reveal_epoch;
        let tab_scroll_for_prepaint = self.session_tab_scroll.clone();
        let tab_strip_inner = row()
            .on_children_prepainted(move |_, _, cx| {
                drag_sort::record_scroll_layout(
                    prepaint_tabs.clone(),
                    drag_sort::SortAxis::Horizontal,
                    &tab_scroll_for_prepaint,
                    open_count,
                    cx,
                );
            })
            .id(SharedString::from(format!(
                "session-tabs-inner-{}",
                workspace.id
            )))
            .items_center()
            .gap_1()
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&self.session_tab_scroll)
            .when(can_reorder_tabs, |r| {
                r.on_drag_move(cx.listener(
                    move |_, event: &DragMoveEvent<drag_sort::DragSessionTab>, _, cx| {
                        if event.drag(cx).list == move_tabs
                            && drag_sort::update_pointer(&move_tabs, event.event.position, None, cx)
                        {
                            cx.notify();
                        }
                    },
                ))
            })
            .children(tab_els);
        let tab_strip = BaseTabs::new(SharedString::from(format!("session-tabs-{}", workspace.id)))
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .min_w_0()
            .child(scroll_edges::HorizontalTabRevealGuard::new(
                tab_strip_inner,
                self.session_tab_scroll.clone(),
                active_index,
                open_count,
                same_strip_identity,
            ));

        let reveal_workspace = workspace.id.clone();
        let reveal_slug = active.map(|session| session.slug.clone());
        let reveal_open = open_count;
        let reveal_index = active_index;
        let reveal_epoch = self.session_tab_reveal_epoch;
        row()
            .h(STRIP_HEIGHT)
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px(px(8.))
            .gap_1p5()
            .border_b_1()
            .border_color(surfaces.line)
            .when(can_reorder_tabs, |r| {
                r.can_drop(move |drag, _, _| {
                    drag.downcast_ref::<drag_sort::DragSessionTab>()
                        .is_some_and(|d| d.list == check_tabs)
                })
                .on_drop(cx.listener(
                    move |s, drag: &drag_sort::DragSessionTab, w, cx| {
                        if drag.list != drop_tabs {
                            return;
                        }
                        if let Some((from, to)) = drag_sort::take_drop(&drop_tabs, cx)
                            && from != to
                            && let (Some(from_slug), Some(to_slug)) =
                                (tab_slugs.get(from), tab_slugs.get(to))
                        {
                            s.click(
                                Click::Run(Command::ReorderSession(
                                    drop_ws.clone(),
                                    from_slug.clone(),
                                    to_slug.clone(),
                                )),
                                w,
                                cx,
                            );
                        }
                    },
                ))
            })
            .on_children_prepainted(cx.processor(move |s, _, window, cx| {
                let viewport_px =
                    f32::from(s.session_tab_scroll.bounds().size.width).round() as i32;
                let current = SessionTabReveal {
                    workspace_id: reveal_workspace.clone(),
                    active_slug: reveal_slug.clone(),
                    active_index: reveal_index,
                    open_count: reveal_open,
                    viewport_px,
                    epoch: reveal_epoch,
                };
                if s.session_tab_reveal != current {
                    let workspace_changed =
                        s.session_tab_reveal.workspace_id != current.workspace_id;
                    let selection_changed = workspace_changed
                        || s.session_tab_reveal.active_slug != current.active_slug
                        || s.session_tab_reveal.active_index != current.active_index
                        || s.session_tab_reveal.open_count != current.open_count
                        || s.session_tab_reveal.epoch != current.epoch;
                    if workspace_changed {
                        s.session_tab_scroll.set_offset(point(px(0.), px(0.)));
                    }
                    let mut redraw = workspace_changed;
                    let settled = if let Some(index) = reveal_index {
                        let edge_padding = if selection_changed {
                            scroll_edges::HORIZONTAL_TAB_REVEAL_PADDING
                        } else {
                            0.0
                        };
                        match scroll_edges::reveal_horizontal_tab_with_padding(
                            &s.session_tab_scroll,
                            index,
                            edge_padding,
                        ) {
                            Some(changed) => {
                                redraw |= changed;
                                true
                            }
                            None => false,
                        }
                    } else {
                        viewport_px > 0 || reveal_open == 0
                    };
                    if settled {
                        s.session_tab_reveal = current;
                    }
                    if redraw {
                        let view = cx.entity_id();
                        window.on_next_frame(move |_, cx| cx.notify(view));
                    }
                }
            }))
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .relative()
                            .min_w_0()
                            .flex_shrink(1.)
                            .child(tab_strip)
                            .child(ScrollableMask::vertical_wheel(&self.session_tab_scroll)),
                    )
                    .child(
                        Button::new("new-session")
                            .ghost()
                            .small()
                            .size(px(30.))
                            .flex_shrink_0()
                            .rounded(px(8.))
                            .icon(Asset::Plus)
                            .accessibility_label(t("New session (Ctrl+N)", "新建会话（Ctrl+N）"))
                            .tooltip(t("New session (Ctrl+N)", "新建会话（Ctrl+N）"))
                            .disabled(pending)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(Click::NewSession(project, workspace_index), w, cx);
                            })),
                    ),
            )
            .child(self.workspace_scripts_button(project, &workspace_id, &surfaces, cx))
            .when_some(active, |r, session| {
                r.child(self.session_details_button(session, cx))
            })
            .when(has_sessions, |r| r.child(session_list))
    }

    fn ensure_session_list_tab(&mut self, workspace_id: &str) {
        let Some(workspace) = self.view.library.workspace_by_id(workspace_id) else {
            return;
        };
        let open_count = workspace.open_tabs().count();
        let closed_count = workspace
            .sessions
            .iter()
            .filter(|s| s.is_regular() && !s.archived && s.closed)
            .count();
        let archived_count = workspace
            .sessions
            .iter()
            .filter(|s| s.is_regular() && s.archived)
            .count();
        let current_empty = match self.session_list_tab {
            SessionListTab::Open => open_count == 0,
            SessionListTab::Closed => closed_count == 0,
            SessionListTab::Archived => archived_count == 0,
        };
        if current_empty {
            self.session_list_tab = if open_count > 0 {
                SessionListTab::Open
            } else if closed_count > 0 {
                SessionListTab::Closed
            } else if archived_count > 0 {
                SessionListTab::Archived
            } else {
                SessionListTab::Open
            };
        }
    }

    pub(super) fn confirm_delete_sessions(
        &mut self,
        slugs: Vec<String>,
        title: String,
        detail: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if slugs.is_empty() || self.is_processing() || self.tx.is_none() {
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(&detail),
            &[t("Cancel", "取消"), t("Delete", "确认删除")],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update(cx, |s, cx| {
                    if slugs.len() == 1 {
                        s.run(Command::Delete(slugs[0].clone()), cx);
                    } else {
                        s.run(Command::DeleteSessions(slugs), cx);
                    }
                });
            }
        })
        .detach();
    }

    fn session_list_popover_panel(
        &self,
        workspace_id: &str,
        weak: WeakEntity<Self>,
        popover: WeakEntity<PopoverState>,
        max_body_h: f32,
        cx: &Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let theme = cx.theme().clone();
        let Some(workspace) = self.view.library.workspace_by_id(workspace_id) else {
            return col().w_full().py_6().items_center().child(
                div()
                    .text_xs()
                    .text_color(surfaces.sub)
                    .child(t("Workspace unavailable", "工作区不可用")),
            );
        };
        let active_slug = workspace.session().map(|s| s.slug.as_str());
        let pending = self.is_processing() || self.tx.is_none();

        let open_sessions: Vec<_> = workspace.open_tabs().collect();
        let closed_sessions: Vec<_> = workspace
            .sessions
            .iter()
            .filter(|s| s.is_regular() && !s.archived && s.closed)
            .rev()
            .collect();
        let archived_sessions: Vec<_> = workspace
            .sessions
            .iter()
            .filter(|s| s.is_regular() && s.archived)
            .rev()
            .collect();

        let open_count = open_sessions.len();
        let closed_count = closed_sessions.len();
        let archived_count = archived_sessions.len();
        let tab = self.session_list_tab;

        let closed_slugs: Vec<String> = closed_sessions
            .iter()
            .map(|session| session.slug.clone())
            .collect();

        let weak_archive_all = weak.clone();
        let weak_clear_closed = weak.clone();
        let archive_all_slugs = closed_slugs.clone();
        let clear_closed_slugs = closed_slugs;

        let header = row()
            .w_full()
            .px_3()
            .py_2p5()
            .justify_between()
            .gap_2()
            .child(
                row()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        Icon::new(Asset::ListCollapse)
                            .with_size(px(14.))
                            .text_color(theme.ring)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(t("Session Manager", "会话管理")),
                    ),
            )
            .when(tab == SessionListTab::Closed && closed_count > 0, |r| {
                r.child(
                    row()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            Button::new("session-list-archive-all-closed")
                                .ghost()
                                .xsmall()
                                .rounded(px(7.))
                                .label(t("Archive all", "全部归档"))
                                .accessibility_label(t(
                                    "Archive all closed sessions",
                                    "归档全部已关闭会话",
                                ))
                                .tooltip(t(
                                    "Archive all closed sessions",
                                    "将全部已关闭会话归档",
                                ))
                                .disabled(pending)
                                .on_click(move |_, w, cx| {
                                    let slugs = archive_all_slugs.clone();
                                    let _ = weak_archive_all.update(cx, |s, cx| {
                                        s.click(
                                            Click::Run(Command::ArchiveSessions(slugs, true)),
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .child(
                            Button::new("session-list-clear-closed")
                                .ghost()
                                .xsmall()
                                .rounded(px(7.))
                                .label(t("Clear", "清空"))
                                .accessibility_label(t(
                                    "Delete all closed sessions",
                                    "删除全部已关闭会话",
                                ))
                                .tooltip(t(
                                    "Permanently delete all closed sessions",
                                    "永久删除全部已关闭会话",
                                ))
                                .disabled(pending)
                                .on_click(move |_, w, cx| {
                                    let slugs = clear_closed_slugs.clone();
                                    let count = slugs.len();
                                    let _ = weak_clear_closed.update(cx, |s, cx| {
                                        s.confirm_delete_sessions(
                                            slugs,
                                            if count == 1 {
                                                tf!(
                                                    "Clear {count} closed session?",
                                                    "清空 {count} 个已关闭的会话？"
                                                )
                                            } else {
                                                tf!(
                                                    "Clear {count} closed sessions?",
                                                    "清空 {count} 个已关闭的会话？"
                                                )
                                            },
                                            t(
                                                "This will permanently delete these closed sessions and their chat history. This action cannot be undone. The workspace code directory will be kept.",
                                                "将永久删除这些已关闭会话及其对话记录，此操作无法撤销。工作区代码目录会保留。",
                                            )
                                            .into(),
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
            });

        let tab_button = |id: &'static str, label: String, target: SessionListTab| {
            let active = tab == target;
            let weak_tab = weak.clone();
            Button::new(id)
                .ghost()
                .xsmall()
                .h(px(24.))
                .px_2()
                .rounded(px(7.))
                .cursor_pointer()
                .border_1()
                .border_color(if active {
                    surfaces.accent_edge
                } else {
                    transparent_black()
                })
                .when(active, |b| b.bg(surfaces.tint))
                .child(
                    div()
                        .text_xs()
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            theme.foreground
                        } else {
                            surfaces.sub
                        })
                        .child(label),
                )
                .on_click(move |_, _, cx| {
                    let _ = weak_tab.update(cx, |s, cx| {
                        if s.session_list_tab != target {
                            s.session_list_tab = target;
                            cx.notify();
                        }
                    });
                })
        };

        let visible: Vec<&Conversation> = match tab {
            SessionListTab::Open => open_sessions,
            SessionListTab::Closed => closed_sessions,
            SessionListTab::Archived => archived_sessions,
        };

        let action_btn = |id: SharedString, icon: Asset, tip: &'static str, danger: bool| {
            let icon_color = if danger { surfaces.sub } else { surfaces.soft };
            let mut btn = Button::new(id)
                .ghost()
                .xsmall()
                .size(px(22.))
                .p_0()
                .rounded(px(6.))
                .flex_shrink_0()
                .disabled(pending)
                .icon(Icon::new(icon).with_size(px(12.)).text_color(icon_color))
                .accessibility_label(tip)
                .tooltip(tip);
            if danger {
                btn = btn.hover(|s| s.bg(theme.danger.opacity(0.14)));
            }
            btn
        };

        let body = if visible.is_empty() {
            let (empty_icon, empty_text) = match tab {
                SessionListTab::Open => (
                    Asset::MessageSquare,
                    t("No open sessions", "暂无打开的会话"),
                ),
                SessionListTab::Closed => (
                    Asset::ListCollapse,
                    t("No closed sessions", "暂无已关闭的会话"),
                ),
                SessionListTab::Archived => (
                    Asset::Archive,
                    t("No archived sessions", "暂无已归档的会话"),
                ),
            };
            col()
                .w_full()
                .py_8()
                .px_4()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    Icon::new(empty_icon)
                        .with_size(px(20.))
                        .text_color(surfaces.mut_fg),
                )
                .child(div().text_xs().text_color(surfaces.sub).child(empty_text))
        } else {
            col().w_full().p_2().gap_1().children(
                visible.into_iter().map(|session| {
                    let slug = session.slug.clone();
                    let name = session.name.clone();
                    let is_active =
                        tab == SessionListTab::Open && active_slug == Some(slug.as_str());
                    let status = self.chats.session_status(session);
                    let show_status =
                        tab != SessionListTab::Archived && shows_session_status_icon(status);
                    let is_bot = session
                        .bot_id
                        .is_some_and(|id| self.view.library.global_bot(id).is_some());
                    let icon: AnyElement = if show_status {
                        status_icon(status, px(14.), cx)
                    } else if is_bot {
                        Icon::new(Asset::Bot)
                            .with_size(px(14.))
                            .text_color(if is_active {
                                theme.primary
                            } else {
                                theme.primary.opacity(0.75)
                            })
                            .into_any_element()
                    } else {
                        let mut ag = agent_icon(session.agent, cx).with_size(px(14.));
                        if tab == SessionListTab::Archived {
                            ag = ag.opacity(0.65);
                        }
                        ag.into_any_element()
                    };
                    let time_text = self
                        .chats
                        .unread_at(&slug)
                        .or_else(|| self.chats.last_activity_at(&slug))
                        .map(format_short_time);
                    let row_tip = if tab != SessionListTab::Open {
                        tf!(
                            "{} · {} (click to reopen)",
                            "{} · {}（点击重新打开）",
                            name,
                            session.agent.name()
                        )
                    } else {
                        format!("{} · {} · {}", name, session.agent.name(), status.label())
                    };
                    let row_bg = if is_active {
                        surfaces.tint
                    } else {
                        transparent_black()
                    };
                    let row_border = if is_active {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    };
                    let hover_bg = if is_active {
                        surfaces.tint.blend(surfaces.over.opacity(0.35))
                    } else {
                        surfaces.over.opacity(0.65)
                    };

                    let weak_open = weak.clone();
                    let pop_open = popover.clone();
                    let open_slug = slug.clone();
                    let main = row()
                        .id(SharedString::from(format!("session-list-row-{slug}")))
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .py_0p5()
                        .cursor_pointer()
                        .tooltip(move |w, cx| Tooltip::new(row_tip.clone()).build(w, cx))
                        .on_click(move |_, w, cx| {
                            let _ = pop_open.update(cx, |state, cx| state.dismiss(w, cx));
                            let _ = weak_open.update(cx, |s, cx| {
                                if tab == SessionListTab::Archived {
                                    s.click(
                                        Click::Run(Command::Archive(open_slug.clone(), false)),
                                        w,
                                        cx,
                                    );
                                } else {
                                    s.open_session_target(open_slug.clone(), w, cx);
                                }
                            });
                        })
                        .child(
                            row()
                                .size(px(16.))
                                .flex_shrink_0()
                                .justify_center()
                                .child(icon),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_weight(if is_active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_active {
                                    theme.foreground
                                } else if tab == SessionListTab::Archived {
                                    surfaces.sub
                                } else {
                                    surfaces.soft
                                })
                                .truncate()
                                .child(name.clone()),
                        )
                        .when_some(time_text, |r, time| {
                            r.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.))
                                    .text_color(surfaces.mut_fg)
                                    .child(time),
                            )
                        });

                    let mut actions = row().gap_0p5().flex_shrink_0();
                    if tab != SessionListTab::Archived {
                        let weak_rename = weak.clone();
                        let pop_rename = popover.clone();
                        let rename_slug = slug.clone();
                        let rename_name = name.clone();
                        actions = actions.child(
                            action_btn(
                                SharedString::from(format!("sl-rename-{slug}")),
                                Asset::Pencil,
                                t("Rename", "重命名"),
                                false,
                            )
                            .on_click(move |_, w, cx| {
                                cx.stop_propagation();
                                let _ = pop_rename.update(cx, |state, cx| state.dismiss(w, cx));
                                let _ = weak_rename.update(cx, |s, cx| {
                                    s.click(
                                        Click::Form(Form::RenameSession(
                                            rename_slug.clone(),
                                            rename_name.clone(),
                                        )),
                                        w,
                                        cx,
                                    );
                                });
                            }),
                        );

                        let weak_arch = weak.clone();
                        let arch_slug = slug.clone();
                        actions = actions.child(
                            action_btn(
                                SharedString::from(format!("sl-archive-{slug}")),
                                Asset::Archive,
                                t("Archive", "归档"),
                                false,
                            )
                            .on_click(move |_, w, cx| {
                                cx.stop_propagation();
                                let _ = weak_arch.update(cx, |s, cx| {
                                    s.click(
                                        Click::Run(Command::Archive(arch_slug.clone(), true)),
                                        w,
                                        cx,
                                    );
                                });
                            }),
                        );
                    }
                    if tab == SessionListTab::Open {
                        let weak_close = weak.clone();
                        let close_slug = slug.clone();
                        actions = actions.child(
                            action_btn(
                                SharedString::from(format!("sl-close-{slug}")),
                                Asset::Close,
                                t("Close tab", "关闭标签"),
                                false,
                            )
                            .on_click(move |_, w, cx| {
                                cx.stop_propagation();
                                let _ = weak_close.update(cx, |s, cx| {
                                    s.click(Click::CloseSession(close_slug.clone()), w, cx);
                                });
                            }),
                        );
                    }
                    if tab == SessionListTab::Archived {
                        let weak_restore = weak.clone();
                        let pop_restore = popover.clone();
                        let restore_slug = slug.clone();
                        actions = actions.child(
                            action_btn(
                                SharedString::from(format!("sl-restore-{slug}")),
                                Asset::RotateCcw,
                                t("Reopen", "重新打开"),
                                false,
                            )
                            .on_click(move |_, w, cx| {
                                cx.stop_propagation();
                                let _ = pop_restore.update(cx, |state, cx| state.dismiss(w, cx));
                                let _ = weak_restore.update(cx, |s, cx| {
                                    s.click(
                                        Click::Run(Command::Archive(restore_slug.clone(), false)),
                                        w,
                                        cx,
                                    );
                                });
                            }),
                        );
                    }

                    let weak_del = weak.clone();
                    let del_slug = slug.clone();
                    let del_name = name;
                    actions = actions.child(
                        action_btn(
                            SharedString::from(format!("sl-delete-{slug}")),
                            Asset::Trash,
                            t("Delete", "删除"),
                            true,
                        )
                        .on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            let _ = weak_del.update(cx, |s, cx| {
                                s.confirm_delete_sessions(
                                    vec![del_slug.clone()],
                                    tf!("Delete session \"{del_name}\"?", "删除会话「{del_name}」？"),
                                    t(
                                        "This will permanently delete this session and its chat history. This action cannot be undone. The workspace code directory will be kept.",
                                        "将永久删除该会话及其对话记录，此操作无法撤销。工作区代码目录会保留。",
                                    )
                                    .into(),
                                    w,
                                    cx,
                                );
                            });
                        }),
                    );

                    row()
                        .id(SharedString::from(format!("session-list-item-{slug}")))
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .py_1()
                        .rounded(px(9.))
                        .bg(row_bg)
                        .border_1()
                        .border_color(row_border)
                        .hover(move |s| s.bg(hover_bg))
                        .child(main)
                        .child(actions)
                }),
            )
        };

        col()
            .w_full()
            .child(header)
            .child(
                row()
                    .w_full()
                    .px_3()
                    .pb_2()
                    .gap_1()
                    .child(tab_button(
                        "session-list-tab-open",
                        tf!("Open ({open_count})", "已打开 ({open_count})"),
                        SessionListTab::Open,
                    ))
                    .child(tab_button(
                        "session-list-tab-closed",
                        tf!("Closed ({closed_count})", "已关闭 ({closed_count})"),
                        SessionListTab::Closed,
                    ))
                    .child(tab_button(
                        "session-list-tab-archived",
                        tf!("Archived ({archived_count})", "已归档 ({archived_count})"),
                        SessionListTab::Archived,
                    )),
            )
            .child(div().h(px(1.)).bg(surfaces.line))
            .child(
                scroll_edges::VerticalScroll::new(body.id("session-list-popover-scroll"))
                    .max_h(px(max_body_h))
                    .scrollbar(),
            )
    }

    pub(super) fn show_session_menu(
        &mut self,
        slug: &str,
        is_tab: bool,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_processing() {
            return;
        }
        let Some(session) = self
            .view
            .library
            .sessions()
            .find(|session| session.slug == slug && !session.archived)
        else {
            return;
        };
        let name = session.name.clone();
        let can_promote =
            (session.side_chat || session.helper_for.is_some()) && !session.is_group_member();
        let session_id = self.chats.session_id(session);
        let tab_close_targets = if is_tab {
            self.view
                .library
                .session_workspace(slug)
                .map(|(_, workspace, _)| {
                    let open_tabs: Vec<&Conversation> = workspace.open_tabs().collect();
                    let other_slugs: Vec<String> = open_tabs
                        .iter()
                        .filter(|s| s.slug != slug)
                        .map(|s| s.slug.clone())
                        .collect();
                    let all_slugs: Vec<String> = open_tabs.iter().map(|s| s.slug.clone()).collect();
                    let idle_slugs: Vec<String> = open_tabs
                        .iter()
                        .filter(|s| is_idle_session_status(self.chats.session_status(s)))
                        .map(|s| s.slug.clone())
                        .collect();
                    (other_slugs, all_slugs, idle_slugs)
                })
        } else {
            None
        };
        cx.stop_propagation();
        let weak = cx.weak_entity();
        let slug_owned = slug.to_owned();
        self.show_menu_at(event.position, window, cx, move |menu| {
            build_session_menu_items(
                menu,
                weak,
                slug_owned,
                name,
                session_id,
                can_promote,
                tab_close_targets,
            )
        })
    }

    pub(super) fn archived_sessions_modal(&self, modal_h: f32, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let busy = self.is_processing();
        let raw_query = self.archive_modal.search.read(cx).value().to_string();
        let searching = !raw_query.trim().is_empty();

        let all_archived: Vec<(&Conversation, String)> = self
            .view
            .library
            .workspaces()
            .flat_map(|(project, ws)| {
                ws.sessions
                    .iter()
                    .filter(|s| s.archived)
                    .map(move |s| (s, archived_session_scope_label(project, ws, s)))
            })
            .collect();
        let total_count = all_archived.len();
        let filtered: Vec<(&Conversation, String)> = if searching {
            all_archived
                .into_iter()
                .filter(|(session, scope_label)| {
                    archived_session_matches_query(scope_label, session, &raw_query)
                })
                .collect()
        } else {
            all_archived
        };
        let filtered_count = filtered.len();
        let shown_count = self.archive_modal.visible_limit.min(filtered_count);
        let has_more = shown_count < filtered_count;

        let count_label = if searching {
            format!("{filtered_count} / {total_count}")
        } else {
            total_count.to_string()
        };

        let header = col()
            .flex_shrink_0()
            .gap_3()
            .px_5()
            .pt_4()
            .pb_3()
            .border_b_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .pr_10()
                    .justify_between()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .child(heading(t("Archived Sessions", "已归档会话")))
                            .when(total_count > 0, |r| {
                                r.child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(surfaces.tint)
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .font_family(mono_font(cx))
                                        .text_color(cx.theme().ring)
                                        .child(count_label),
                                )
                            }),
                    )
                    .when(total_count > 0, |r| {
                        r.child(
                            div()
                                .text_xs()
                                .text_color(surfaces.sub)
                                .child(t("Click a session to reopen it", "点击会话即可重新打开")),
                        )
                    }),
            )
            .when(total_count > 0, |col| {
                col.child(
                    row()
                        .flex_shrink_0()
                        .h(px(36.))
                        .px_2p5()
                        .gap_2()
                        .rounded(px(10.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .child(
                            Icon::new(Asset::Search)
                                .with_size(px(14.))
                                .text_color(surfaces.sub),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.archive_modal.search)
                                    .appearance(false)
                                    .h(px(28.))
                                    .aria_label(t("Search archived sessions", "搜索已归档会话")),
                            ),
                        )
                        .when(searching, |bar| {
                            bar.child(
                                Button::new("clear-archived-search")
                                    .ghost()
                                    .xsmall()
                                    .size(px(20.))
                                    .rounded(px(5.))
                                    .icon(IconName::Close)
                                    .tooltip(t("Clear search", "清除搜索"))
                                    .accessibility_label(t("Clear search", "清除搜索"))
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.archive_modal.clear_search(w, cx);
                                        cx.notify();
                                    })),
                            )
                        }),
                )
            });

        let body = if total_count == 0 {
            col()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(
                    Icon::new(Asset::Archive)
                        .with_size(px(22.))
                        .text_color(surfaces.sub.opacity(0.7)),
                )
                .child(hint(
                    t("No archived sessions yet.", "当前没有已归档的会话。"),
                    cx,
                ))
        } else if filtered_count == 0 {
            col()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(
                    Icon::new(Asset::Search)
                        .with_size(px(22.))
                        .text_color(surfaces.sub.opacity(0.7)),
                )
                .child(hint(
                    t("No matching archived sessions.", "没有匹配的已归档会话。"),
                    cx,
                ))
                .child(
                    Button::new("reset-archived-search")
                        .ghost()
                        .small()
                        .label(t("Clear search", "清除搜索"))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.archive_modal.clear_search(w, cx);
                            cx.notify();
                        })),
                )
        } else {
            let mut list = col()
                .id("archived-sessions-list")
                .px_3()
                .py_2p5()
                .gap_1()
                .children(
                    filtered
                        .into_iter()
                        .take(shown_count)
                        .map(|(session, scope_label)| {
                            let del_slug = session.slug.clone();
                            let del_name = session.name.clone();
                            row()
                                .flex_shrink_0()
                                .gap_1()
                                .child(
                                    div().flex_1().min_w_0().child(
                                        self.sidebar_button(
                                            SharedString::from(format!(
                                                "restore-{}",
                                                session.slug
                                            )),
                                            scope_label,
                                            agent_icon(session.agent, cx),
                                            Click::Run(Command::Archive(
                                                session.slug.clone(),
                                                false,
                                            )),
                                            false,
                                            cx,
                                        )
                                        .accessibility_label(tf!(
                                            "Reopen · {}",
                                            "重新打开 · {}",
                                            session.name
                                        )),
                                    ),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "delete-{}",
                                        session.slug
                                    )))
                                    .icon(gpui::assets::IconName::Trash)
                                    .accessibility_label(tf!("Delete · {}", "删除 · {}", session.name))
                                    .tooltip(tf!("Delete · {}", "删除 · {}", session.name))
                                    .ghost()
                                    .small()
                                    .focus_ring(false)
                                    .disabled(busy || self.tx.is_none())
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.confirm_delete_sessions(
                                            vec![del_slug.clone()],
                                            tf!(
                                                "Delete session \"{del_name}\"?",
                                                "删除会话「{del_name}」？"
                                            ),
                                            t(
                                                "Delete the session history and stop its associated process. The worktree, Git branch, and written files will be kept.",
                                                "删除会话记录并结束关联的进程。工作树、Git 分支和已写入的文件会保留。",
                                            )
                                            .into(),
                                            w,
                                            cx,
                                        );
                                    })),
                                )
                        }),
                );

            if has_more {
                list = list.child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .pt_2()
                        .pb_1()
                        .child(
                            Button::new("archived-sessions-load-more")
                                .ghost()
                                .small()
                                .focus_ring(false)
                                .label(tf!(
                                    "Load more (showing {shown_count} / {filtered_count})",
                                    "加载更多（已显示 {shown_count} / {filtered_count}）"
                                ))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if s.archive_modal.load_more(filtered_count) {
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            } else if filtered_count > ARCHIVED_SESSIONS_PAGE_SIZE {
                list = list.child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .py_2()
                        .text_xs()
                        .text_color(surfaces.sub)
                        .child(tf!(
                            "Showing all {filtered_count} archived sessions",
                            "已显示全部 {filtered_count} 个已归档会话"
                        )),
                );
            }

            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .on_children_prepainted(cx.processor(move |s, _, window, cx| {
                    if s.archive_modal
                        .maybe_load_more_from_scroll(shown_count, filtered_count)
                    {
                        let view = cx.entity_id();
                        window.on_next_frame(move |_, cx| cx.notify(view));
                    }
                }))
                .child(
                    scroll_edges::VerticalScroll::new(list)
                        .track_scroll(&self.archive_modal.scroll)
                        .flex_1()
                        .scrollbar(),
                )
        };

        col()
            .w_full()
            .h(px(modal_h))
            .min_h_0()
            .child(header)
            .when_some(self.error.as_ref(), |d, e| {
                d.child(
                    div()
                        .px_5()
                        .pt_3()
                        .child(error_message("command-error", e, cx)),
                )
            })
            .child(body)
    }

    pub(super) fn begin_workspace_form(
        &mut self,
        project: usize,
        workspace: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = &self.view.library.projects[project];
        let existing = workspace.map(|index| &project.workspaces[index]);
        self.checkout = existing.map(WorkArea::checkout).unwrap_or_default();
        self.worktree_choices = None;
        self.worktree_lookup = None;
        let name = existing
            .map(|workspace| workspace.name.as_str())
            .unwrap_or_default();
        self.workspace_name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.workspace_name.focus_handle(cx).focus(window, cx);
        if project.is_git() && existing.is_none_or(|workspace| workspace.sessions.is_empty()) {
            let form = self.form.clone();
            let dir = project.dir.clone();
            let load = cx.background_executor().spawn(async move {
                let primary = dir.canonicalize()?;
                let mut worktrees = crate::git::worktrees(&dir)?;
                worktrees.retain(|tree| tree.dir != primary);
                anyhow::Ok(worktrees)
            });
            self.worktree_lookup = Some(cx.spawn(async move |this, cx| {
                let result = load.await.map_err(|error| {
                    tf!(
                        "Unable to read existing worktrees ({error:#})",
                        "无法读取已有工作树（{error:#}）"
                    )
                });
                _ = this.update(cx, |s, cx| {
                    if s.form == form {
                        s.worktree_choices = Some(result);
                        cx.notify();
                    }
                });
            }));
        }
        cx.notify();
    }

    pub(super) fn workspace_form(
        &self,
        project: usize,
        workspace: Option<usize>,
        cx: &Context<Self>,
    ) -> Div {
        let project = &self.view.library.projects[project];
        let existing = workspace.map(|index| &project.workspaces[index]);
        let (title, save_id, save_label) = if existing.is_some() {
            (
                t("Edit Workspace", "编辑工作区"),
                "edit-workspace",
                t("Save Changes", "保存修改"),
            )
        } else {
            (
                t("New Workspace", "新建工作区"),
                "create-workspace",
                t("Create Workspace", "创建工作区"),
            )
        };
        let label = match &self.checkout {
            Checkout::Project => t("Project directory", "项目目录").to_owned(),
            Checkout::NewWorktree => t("New worktree", "新建工作树").to_owned(),
            Checkout::ExistingWorktree(dir) => dir
                .file_name()
                .unwrap_or(dir.as_os_str())
                .to_string_lossy()
                .into_owned(),
        };
        let current = self.checkout.clone();
        let available = self.worktree_choices.clone();
        let weak = cx.weak_entity();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let field_fill = if cx.theme().is_dark() {
            cx.theme().input_background()
        } else {
            cx.theme().secondary
        };
        let checkout = Button::new("workspace-checkout")
            .outline()
            .bg(field_fill)
            .h(px(ACTION_HEIGHT))
            .label(label)
            .dropdown_caret(true)
            .accessibility_label(t("Select workspace directory", "选择工作区目录"))
            .disabled(self.is_processing())
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                let menu_width = px(500.);
                let item = |item: PopupMenuItem, choice: Checkout| {
                    let weak = weak.clone();
                    let checked = match (&choice, &current) {
                        (Checkout::ExistingWorktree(path), Checkout::ExistingWorktree(active)) => {
                            dunce::simplified(path) == dunce::simplified(active)
                        }
                        _ => choice == current,
                    };
                    item.checked(checked).on_click(move |_, _, cx| {
                        _ = weak.update(cx, |s, cx| {
                            s.checkout = choice.clone();
                            cx.notify();
                        });
                    })
                };
                menu = menu
                    .max_w(menu_width)
                    .item(item(
                        PopupMenuItem::new(t("Project directory", "项目目录")),
                        Checkout::Project,
                    ))
                    .item(item(
                        PopupMenuItem::new(t(
                            "New worktree (from current HEAD)",
                            "新建工作树（从当前 HEAD）",
                        )),
                        Checkout::NewWorktree,
                    ));
                match &available {
                    None => menu
                        .separator()
                        .label(t("Loading existing worktrees…", "正在读取已有工作树…")),
                    Some(Err(error)) => menu.separator().label(error.clone()),
                    Some(Ok(worktrees)) if !worktrees.is_empty() => {
                        menu = menu.separator();
                        for tree in worktrees {
                            let name = tree
                                .dir
                                .file_name()
                                .unwrap_or(tree.dir.as_os_str())
                                .to_string_lossy();
                            let label = SharedString::from(format!("{name} · {}", tree.branch));
                            menu = menu.item(item(
                                PopupMenuItem::element(move |_, _| {
                                    let full_label = label.clone();
                                    div()
                                        .id("worktree-choice-label")
                                        .role(Role::Label)
                                        .aria_label(label.clone())
                                        .aria_value(label.clone())
                                        .flex_auto()
                                        .min_w_0()
                                        // Reserve the menu padding and checkmark column.
                                        .max_w(menu_width - px(48.))
                                        .truncate()
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(full_label.clone()).build(window, cx)
                                        })
                                        .child(label.clone())
                                }),
                                Checkout::ExistingWorktree(tree.dir.clone()),
                            ));
                        }
                        menu
                    }
                    Some(Ok(_)) => menu,
                }
            });
        col()
            .gap_4()
            .p_5()
            .child(div().pr_8().child(heading(title)))
            .child(readonly_form_field(
                "workspace-form-project-name",
                t("Project", "所属项目"),
                project.name(),
                Asset::Folder,
                &surfaces,
                cx,
            ))
            .child(
                col()
                    .gap_1p5()
                    .child(hint(t("Workspace name", "工作区名称"), cx))
                    .child(
                        Input::new(&self.workspace_name)
                            .bg(field_fill)
                            .h(px(ACTION_HEIGHT))
                            .aria_label(t("Workspace name", "工作区名称"))
                            .disabled(self.is_processing()),
                    ),
            )
            .when(project.is_git(), |d| {
                let directory = if let Some(workspace) =
                    existing.filter(|workspace| !workspace.sessions.is_empty())
                {
                    let path = dunce::simplified(workspace.directory(project)).display();
                    col()
                        .gap_1p5()
                        .child(hint(t("Working directory", "工作目录"), cx))
                        .child(div().child(path.to_string()))
                        .child(hint(
                            t(
                                "Existing sessions use this working directory.",
                                "已有会话使用此工作目录。",
                            ),
                            cx,
                        ))
                } else {
                    col()
                        .gap_1p5()
                        .child(hint(t("Working directory", "工作目录"), cx))
                        .child(checkout)
                        .when_some(
                            match &self.checkout {
                                Checkout::ExistingWorktree(dir) => Some(dir),
                                _ => None,
                            },
                            |d, dir| {
                                d.child(hint(dunce::simplified(dir).display().to_string(), cx))
                            },
                        )
                };
                d.child(directory)
            })
            .child(
                row()
                    .justify_end()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(self.button(
                        "cancel-workspace",
                        t("Cancel", "取消"),
                        Click::Cancel,
                        self.is_processing(),
                        cx,
                    ))
                    .child(self.action(save_id, save_label, Click::Save, cx)),
            )
    }
}

fn build_session_menu_items(
    menu: PopupMenu,
    weak: WeakEntity<Workspace>,
    slug_owned: String,
    name: String,
    session_id: Option<String>,
    can_promote: bool,
    tab_close_targets: Option<(Vec<String>, Vec<String>, Vec<String>)>,
) -> PopupMenu {
    let item = |label, icon, action: Click| {
        let weak = weak.clone();
        PopupMenuItem::new(label)
            .icon(icon)
            .on_click(move |_, window, cx| {
                let _ = weak.update(cx, |workspace, cx| {
                    workspace.click(action.clone(), window, cx);
                });
            })
    };
    let slug_details = slug_owned.clone();
    let weak_details = weak.clone();
    menu.when(can_promote, |menu| {
        menu.item(item(
            t("Promote to regular session", "转为常规会话"),
            Asset::ArrowUpRight,
            Click::Run(Command::PromoteSideChat(slug_owned.clone())),
        ))
        .separator()
    })
    .item(item(
        t("Rename session", "重命名会话"),
        Asset::Pencil,
        Click::Form(Form::RenameSession(slug_owned.clone(), name.clone())),
    ))
    .item(session_view::menu_item(weak.clone(), slug_owned.clone()))
    .item(item(
        t("Export Markdown", "导出 Markdown"),
        Asset::Download,
        Click::Chat(ChatAction::ExportMarkdown(slug_owned.clone())),
    ))
    .item(
        PopupMenuItem::new(t("Copy session details", "复制会话详情"))
            .icon(Asset::Copy)
            .on_click(move |_, _, cx| {
                let _ = weak_details.update(cx, |workspace, cx| {
                    workspace.copy_session_details(&slug_details, cx);
                });
            }),
    )
    .when_some(session_id, |menu, id| {
        menu.item(
            PopupMenuItem::new(t("Copy session ID", "复制会话 ID"))
                .icon(Asset::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
                }),
        )
    })
    .when_some(
        tab_close_targets,
        |menu, (other_slugs, all_slugs, idle_slugs)| {
            let has_other = !other_slugs.is_empty();
            let has_all = !all_slugs.is_empty();
            let has_idle = !idle_slugs.is_empty();
            menu.separator()
                .item(item(
                    t("Close tab", "关闭标签页"),
                    Asset::X,
                    Click::CloseSession(slug_owned.clone()),
                ))
                .item(
                    item(
                        t("Close other tabs", "关闭其他标签页"),
                        Asset::CopyX,
                        Click::CloseSessions(other_slugs, Some(slug_owned.clone())),
                    )
                    .disabled(!has_other),
                )
                .item(
                    item(
                        t("Close all tabs", "关闭全部标签页"),
                        Asset::SquareX,
                        Click::CloseSessions(all_slugs, None),
                    )
                    .disabled(!has_all),
                )
                .item(
                    item(
                        t("Close idle tabs", "关闭空闲标签页"),
                        Asset::BrushCleaning,
                        Click::CloseSessions(idle_slugs, None),
                    )
                    .disabled(!has_idle),
                )
        },
    )
    .separator()
    .item(item(
        t("Archive session", "归档会话"),
        Asset::Archive,
        Click::Run(Command::Archive(slug_owned.clone(), true)),
    ))
    .item(item(
        t("Delete session", "删除会话"),
        Asset::Trash,
        Click::Form(Form::Delete(slug_owned, name)),
    ))
}

fn strip_bot_run_prefix(session_name: &str, bot_name: &str) -> String {
    let trimmed = session_name
        .strip_prefix(bot_name)
        .and_then(|rest| {
            rest.trim_start()
                .strip_prefix('·')
                .or_else(|| rest.trim_start().strip_prefix('-'))
        })
        .map(str::trim)
        .filter(|rest| !rest.is_empty());
    trimmed.unwrap_or(session_name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::{
        SessionStatus, WorkspaceStatusGroup, compute_tab_max_width, is_idle_session_status,
        projects_nav_status, shows_session_status_icon, status_group, strip_bot_run_prefix,
        workspace_status_sessions,
    };

    #[test]
    fn closed_sessions_are_excluded_from_workspace_and_project_sidebar_badges() -> anyhow::Result<()>
    {
        use crate::{
            agent::Agent,
            store::{Checkout, SessionLaunch, Store},
        };
        use std::collections::HashMap;

        let temp = tempfile::tempdir()?;
        let project_dir = temp.path().join("demo");
        std::fs::create_dir(&project_dir)?;
        let mut store = Store::open(temp.path().join("data"))?;
        store.add_with_name(&project_dir, None)?;
        let p = store.library.selected.unwrap();
        store.create_workspace(p, "开发".into(), Checkout::Project)?;
        let ws_id = store.library.workspace().unwrap().id.clone();

        store.create_session(
            &ws_id,
            "s-failed".into(),
            "认证失败会话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        store.create_session(
            &ws_id,
            "s-running".into(),
            "运行中会话".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws_id,
            "s-unread".into(),
            "未读会话".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;

        let statuses = HashMap::from([
            ("s-failed", SessionStatus::Failed),
            ("s-running", SessionStatus::Running),
            ("s-unread", SessionStatus::Unread),
        ]);
        let status_of = |s: &crate::store::Conversation| {
            statuses
                .get(s.slug.as_str())
                .copied()
                .unwrap_or(SessionStatus::Offline)
        };

        let ws = store.library.workspace().unwrap();
        assert_eq!(
            workspace_status_sessions(ws, WorkspaceStatusGroup::Pending, status_of).len(),
            1
        );
        assert_eq!(
            workspace_status_sessions(ws, WorkspaceStatusGroup::Running, status_of).len(),
            1
        );
        assert_eq!(
            workspace_status_sessions(ws, WorkspaceStatusGroup::Unread, status_of).len(),
            1
        );
        assert_eq!(
            projects_nav_status(&store.library, status_of),
            Some(WorkspaceStatusGroup::Pending)
        );

        // Closing the failed session must remove its Pending badge from the workspace and activity bar.
        store.close_session("s-failed")?;
        let ws = store.library.workspace().unwrap();
        assert!(workspace_status_sessions(ws, WorkspaceStatusGroup::Pending, status_of).is_empty());
        assert_eq!(
            workspace_status_sessions(ws, WorkspaceStatusGroup::Running, status_of).len(),
            1
        );
        assert_eq!(
            projects_nav_status(&store.library, status_of),
            Some(WorkspaceStatusGroup::Running)
        );

        // Closing the remaining sessions clears all workspace and project badges.
        store.close_session("s-running")?;
        store.close_session("s-unread")?;
        let ws = store.library.workspace().unwrap();
        assert!(workspace_status_sessions(ws, WorkspaceStatusGroup::Running, status_of).is_empty());
        assert!(workspace_status_sessions(ws, WorkspaceStatusGroup::Unread, status_of).is_empty());
        assert_eq!(projects_nav_status(&store.library, status_of), None);

        // Re-opening a closed session restores its sidebar status badge.
        store.select_session("s-failed")?;
        let ws = store.library.workspace().unwrap();
        assert_eq!(
            workspace_status_sessions(ws, WorkspaceStatusGroup::Pending, status_of).len(),
            1
        );
        assert_eq!(
            projects_nav_status(&store.library, status_of),
            Some(WorkspaceStatusGroup::Pending)
        );
        Ok(())
    }

    #[test]
    fn sidebar_status_group_excludes_connecting_and_queued() {
        assert_eq!(
            status_group(SessionStatus::Approval),
            Some(WorkspaceStatusGroup::Pending)
        );
        assert_eq!(
            status_group(SessionStatus::Question),
            Some(WorkspaceStatusGroup::Pending)
        );
        assert_eq!(
            status_group(SessionStatus::Failed),
            Some(WorkspaceStatusGroup::Pending)
        );
        assert_eq!(
            status_group(SessionStatus::Running),
            Some(WorkspaceStatusGroup::Running)
        );
        assert_eq!(
            status_group(SessionStatus::Unread),
            Some(WorkspaceStatusGroup::Unread)
        );
        // Connecting/restoring and queued-but-not-running must never inflate sidebar counters.
        assert_eq!(status_group(SessionStatus::Connecting), None);
        assert_eq!(status_group(SessionStatus::Queued), None);
        assert_eq!(status_group(SessionStatus::Ready), None);
        assert_eq!(status_group(SessionStatus::Offline), None);
        // Queued still keeps its tab/conversation status icon.
        assert!(shows_session_status_icon(SessionStatus::Queued));
        assert!(!shows_session_status_icon(SessionStatus::Connecting));
    }

    #[test]
    fn tab_widths_adapt_to_narrow_viewports() {
        assert_eq!(compute_tab_max_width(400.0), 196.0);
        assert_eq!(compute_tab_max_width(120.0), 120.0);
        assert_eq!(compute_tab_max_width(40.0), 80.0);
        assert_eq!(compute_tab_max_width(0.0), 196.0);
    }

    #[gpui::test]
    fn pending_queue_button_style_follows_next_item_severity(cx: &mut gpui::TestAppContext) {
        use super::{
            Asset, PendingSeverity, Surfaces, pending_queue_button_compact,
            pending_queue_button_label, pending_queue_button_style,
        };
        use gpui::component::ActiveTheme as _;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
            let surfaces = Surfaces::new(cx);

            let (unread_icon, unread_fg, unread_bg, unread_border) =
                pending_queue_button_style(PendingSeverity::Unread, &surfaces, cx);
            assert!(matches!(unread_icon, Asset::CircleCheck));
            assert_eq!(unread_fg, surfaces.positive_badge_fg);
            assert_eq!(unread_bg, surfaces.positive.opacity(0.11));
            assert_eq!(unread_border, surfaces.positive.opacity(0.24));

            let (attn_icon, attn_fg, attn_bg, attn_border) =
                pending_queue_button_style(PendingSeverity::NeedsAttention, &surfaces, cx);
            assert!(matches!(attn_icon, Asset::CircleAlert));
            assert_eq!(attn_fg, surfaces.warning);
            assert_eq!(attn_bg, surfaces.warning.opacity(0.12));
            assert_eq!(attn_border, surfaces.warning.opacity(0.28));

            let (running_icon, running_fg, running_bg, running_border) =
                pending_queue_button_style(PendingSeverity::Running, &surfaces, cx);
            assert!(matches!(running_icon, Asset::LoaderCircle));
            assert_eq!(running_fg, cx.theme().ring);
            assert_eq!(running_bg, cx.theme().ring.opacity(0.12));
            assert_eq!(running_border, cx.theme().ring.opacity(0.28));

            assert_eq!(
                pending_queue_button_label(PendingSeverity::NeedsAttention, 1, 2, 3, false),
                "Pending (3)"
            );
            assert_eq!(
                pending_queue_button_label(PendingSeverity::Unread, 0, 2, 3, false),
                "Pending (2)"
            );
            assert_eq!(
                pending_queue_button_label(PendingSeverity::Running, 0, 0, 2, false),
                "Running (2)"
            );
            assert_eq!(
                pending_queue_button_label(PendingSeverity::NeedsAttention, 1, 2, 3, true),
                "3"
            );
            assert_eq!(
                pending_queue_button_label(PendingSeverity::Running, 0, 0, 2, true),
                "2"
            );
            assert!(!pending_queue_button_compact(1024.0, 300.0, false));
            assert!(pending_queue_button_compact(860.0, 300.0, false));
            assert!(pending_queue_button_compact(960.0, 300.0, true));
        });
    }

    #[test]
    fn idle_session_status_only_matches_ready_and_offline() {
        assert!(is_idle_session_status(SessionStatus::Ready));
        assert!(is_idle_session_status(SessionStatus::Offline));
        assert!(!is_idle_session_status(SessionStatus::Running));
        assert!(!is_idle_session_status(SessionStatus::Connecting));
        assert!(!is_idle_session_status(SessionStatus::Queued));
        assert!(!is_idle_session_status(SessionStatus::Approval));
        assert!(!is_idle_session_status(SessionStatus::Question));
        assert!(!is_idle_session_status(SessionStatus::Failed));
        assert!(!is_idle_session_status(SessionStatus::Unread));
    }

    #[test]
    fn strips_redundant_bot_name_prefix_from_nested_run_labels() {
        assert_eq!(
            strip_bot_run_prefix("秘书 · 12-14 09:57", "秘书"),
            "12-14 09:57"
        );
        assert_eq!(
            strip_bot_run_prefix("代码审查 - PR #42", "代码审查"),
            "PR #42"
        );
        assert_eq!(strip_bot_run_prefix("秘书", "秘书"), "秘书");
        assert_eq!(strip_bot_run_prefix("自定义标题", "秘书"), "自定义标题");
    }

    #[gpui::test]
    fn sidebar_footer_buttons_have_equal_widths(cx: &mut gpui::TestAppContext) {
        use super::{Button, ButtonVariants as _, Popover};
        use gpui::{
            Anchor, Context, IntoElement, ParentElement, Render, StyleRefinement, Styled, Window,
            div, px,
        };
        use std::cell::RefCell;
        use std::rc::Rc;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });

        struct FooterHarness {
            slot_widths: Rc<RefCell<Vec<f32>>>,
            btn_widths: Rc<RefCell<Vec<(usize, f32)>>>,
        }

        impl Render for FooterHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let slots = self.slot_widths.clone();
                let btns = self.btn_widths.clone();
                let track = move |idx: usize| {
                    let btns = btns.clone();
                    gpui::canvas(
                        move |bounds, _, _| {
                            btns.borrow_mut().push((idx, f32::from(bounds.size.width)));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full()
                };

                let footer_slot = |child: Button| div().flex_1().min_w_0().child(child);
                let icon_box = || {
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().size(px(15.)))
                };

                let settings_btn = footer_slot(
                    Button::new("settings-open")
                        .ghost()
                        .w_full()
                        .h(px(34.))
                        .px_0()
                        .child(icon_box())
                        .child(track(0)),
                );

                let quota_trigger = Button::new("sidebar-quota-trigger")
                    .ghost()
                    .w_full()
                    .h(px(34.))
                    .px_0()
                    .child(icon_box())
                    .child(track(1));
                let quota_popover = Popover::new("sidebar-quota")
                    .anchor(Anchor::BottomLeft)
                    .trigger_style(StyleRefinement::default().flex_1().min_w_0())
                    .trigger(quota_trigger)
                    .content(|_, _, _| div());

                let archived_btn = footer_slot(
                    Button::new("sidebar-archived")
                        .ghost()
                        .w_full()
                        .h(px(34.))
                        .px_0()
                        .child(icon_box())
                        .child(track(2)),
                );

                let shortcuts_trigger = Button::new("sidebar-shortcuts-trigger")
                    .ghost()
                    .w_full()
                    .h(px(34.))
                    .px_0()
                    .child(icon_box())
                    .child(track(3));
                let shortcuts_popover = Popover::new("sidebar-shortcuts")
                    .anchor(Anchor::BottomLeft)
                    .trigger_style(StyleRefinement::default().flex_1().min_w_0())
                    .trigger(shortcuts_trigger)
                    .content(|_, _, _| div());

                div().w(px(240.)).child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .w_full()
                        .gap_1()
                        .on_children_prepainted(move |bounds, _, _| {
                            *slots.borrow_mut() =
                                bounds.iter().map(|b| f32::from(b.size.width)).collect();
                        })
                        .child(settings_btn)
                        .child(quota_popover)
                        .child(archived_btn)
                        .child(shortcuts_popover),
                )
            }
        }

        let slot_widths = Rc::new(RefCell::new(Vec::new()));
        let btn_widths = Rc::new(RefCell::new(Vec::new()));
        let (_view, cx) = cx.add_window_view(|_, _| FooterHarness {
            slot_widths: slot_widths.clone(),
            btn_widths: btn_widths.clone(),
        });
        cx.run_until_parked();

        let slots = slot_widths.borrow().clone();
        let btns = btn_widths.borrow().clone();
        assert_eq!(slots.len(), 4);
        for w in &slots {
            assert!((*w - slots[0]).abs() < 1.0, "slots={slots:?} btns={btns:?}");
        }
        assert_eq!(btns.len(), 4);
        for &(_, w) in &btns {
            assert!((w - btns[0].1).abs() < 1.0, "slots={slots:?} btns={btns:?}");
        }
    }

    #[test]
    fn archived_session_search_matches_scope_agent_and_multi_tokens() {
        let session = crate::store::Conversation {
            archived: true,
            closed: false,
            draft: false,
            pending_bot_topic: false,
            name: "Sol · 鸿蒙设计与交付".into(),
            slug: "chat-harmony-01".into(),
            agent: crate::agent::Agent::CodexChat,
            acp: None,
            permission_mode: None,
            bot_id: None,
            helper_for: None,
            allow_delegation: false,
            side_chat: false,
            schedule_id: None,
            extensions: None,
        };
        let scope = "yi-code / 移动端 · Sol · 鸿蒙设计与交付";

        assert!(super::archived_session_matches_query(scope, &session, ""));
        assert!(super::archived_session_matches_query(
            scope, &session, "   "
        ));
        assert!(super::archived_session_matches_query(
            scope,
            &session,
            "yi-code 鸿蒙"
        ));
        assert!(super::archived_session_matches_query(
            scope,
            &session,
            "CODEX 移动端"
        ));
        assert!(super::archived_session_matches_query(
            scope,
            &session,
            "chat-harmony-01"
        ));
        assert!(!super::archived_session_matches_query(
            scope,
            &session,
            "yi-code android"
        ));
    }

    #[test]
    fn should_load_more_archived_respects_bounds_and_threshold() {
        assert!(!super::should_load_more_archived(
            20, 20, 400.0, 200.0, -200.0
        ));
        assert!(!super::should_load_more_archived(20, 60, 0.0, 0.0, 0.0));
        assert!(!super::should_load_more_archived(20, 60, 400.0, 320.0, 0.0));
        assert!(!super::should_load_more_archived(
            20, 60, 400.0, 320.0, -200.0
        ));
        assert!(super::should_load_more_archived(
            20, 60, 400.0, 320.0, -240.0
        ));
        assert!(super::should_load_more_archived(
            20, 60, 400.0, 320.0, -320.0
        ));
        // If one page did not fill the viewport, load more automatically.
        assert!(super::should_load_more_archived(20, 60, 400.0, 0.0, 0.0));
    }

    #[gpui::test]
    fn archived_sessions_scroll_loads_more_near_bottom(cx: &mut gpui::TestAppContext) {
        use gpui::{
            Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
            ScrollHandle, Styled as _, Window, div, point, px,
        };

        struct LoadMoreHarness {
            scroll: ScrollHandle,
            visible_limit: usize,
            total: usize,
        }

        impl Render for LoadMoreHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let shown = self.visible_limit.min(self.total);
                let total = self.total;
                let list = super::col()
                    .id("test-archived-sessions-list")
                    .gap_1()
                    .children((0..shown).map(|idx| {
                        div()
                            .id(("archived-row", idx))
                            .flex_shrink_0()
                            .h(px(36.))
                            .w_full()
                    }));

                div()
                    .w(px(360.))
                    .h(px(240.))
                    .flex()
                    .flex_col()
                    .on_children_prepainted(cx.processor(move |this, _, window, cx| {
                        if this.visible_limit > shown {
                            return;
                        }
                        let viewport_h = f32::from(this.scroll.bounds().size.height);
                        let max_y = f32::from(this.scroll.max_offset().y);
                        let offset_y = f32::from(this.scroll.offset().y);
                        if super::should_load_more_archived(
                            shown, total, viewport_h, max_y, offset_y,
                        ) {
                            this.visible_limit = (this.visible_limit
                                + super::ARCHIVED_SESSIONS_PAGE_SIZE)
                                .min(total);
                            let view = cx.entity_id();
                            window.on_next_frame(move |_, cx| cx.notify(view));
                        }
                    }))
                    .child(
                        super::scroll_edges::VerticalScroll::new(list)
                            .track_scroll(&self.scroll)
                            .flex_1(),
                    )
            }
        }

        let (view, cx) = cx.add_window_view(|_, _| LoadMoreHarness {
            scroll: ScrollHandle::new(),
            visible_limit: super::ARCHIVED_SESSIONS_PAGE_SIZE,
            total: 55,
        });

        let draw_settle = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };

        // Initial render stays at one page because 20 rows overflow 240px viewport.
        draw_settle(cx);
        assert_eq!(
            view.read_with(cx, |this, _| this.visible_limit),
            super::ARCHIVED_SESSIONS_PAGE_SIZE
        );

        // Scrolling near the bottom loads the second page (40 items), not all 55 at once.
        view.update(cx, |this, cx| {
            let max_y = this.scroll.max_offset().y;
            this.scroll.set_offset(point(px(0.), -max_y + px(24.)));
            cx.notify();
        });
        draw_settle(cx);
        assert_eq!(
            view.read_with(cx, |this, _| this.visible_limit),
            super::ARCHIVED_SESSIONS_PAGE_SIZE * 2
        );

        // Scrolling near the new bottom loads the remaining items (55).
        view.update(cx, |this, cx| {
            let max_y = this.scroll.max_offset().y;
            this.scroll.set_offset(point(px(0.), -max_y + px(12.)));
            cx.notify();
        });
        draw_settle(cx);
        assert_eq!(view.read_with(cx, |this, _| this.visible_limit), 55);
    }
}
