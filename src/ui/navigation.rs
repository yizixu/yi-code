use super::acp_chat::{PendingSeverity, SessionStatus, StatusLabel};
use super::*;
use crate::{
    memory::MemoryScope,
    store::{Bot, Conversation, WorkArea},
};
use gpui::{
    assets::IconName as Asset,
    base::motion::{Easing, Transition, transition},
    component::popover::{Popover, PopoverState},
};

const SIDEBAR_INSET: Pixels = px(12.);
const ITEM_RADIUS: Pixels = px(10.);
const WORKSPACE_ROW_HEIGHT: Pixels = px(36.);
const CONVERSATION_ROW_HEIGHT: Pixels = px(36.);
const SESSION_ICON_SIZE: Pixels = px(15.);
const ARCHIVED_SESSIONS_PAGE_SIZE: usize = 20;
const ARCHIVED_SESSIONS_LOAD_THRESHOLD: f32 = 96.0;
const SECTION_HEADER_HEIGHT: f32 = 28.0;
const SECTION_HEADER_GAP: f32 = 4.0;
const SECTION_HEADER_OVERHEAD: f32 = SECTION_HEADER_HEIGHT + SECTION_HEADER_GAP;
const SECTION_DIVIDER_MARGIN_Y: f32 = 8.0;
const SECTION_DIVIDER_TOTAL_HEIGHT: f32 = SECTION_DIVIDER_MARGIN_Y * 2.0 + 1.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SidebarSectionSpec {
    pub collapsed: bool,
    pub header_height: f32,
    pub natural_height: f32,
}

/// Computes the maximum allowed total height (header + body) for each present sidebar section
/// within `available_height` (after inter-section dividers are subtracted).
///
/// - Collapsed sections take `header_height` and do not participate in sharing remaining height.
/// - Expanded sections share remaining height equally (`1/3` when 3 expanded, `1/2` when 2
///   expanded, `1/1` when 1 expanded).
/// - When an expanded section's `natural_height` is less than its equal share, it takes only
///   `natural_height` and redistributes its unused height equally to the other expanded sections
///   (iterative water-filling).
/// - If all expanded sections fit with slack left over (`remaining > 0`), the slack is divided
///   equally across expanded sections' max-height caps so natural content renders unclipped
///   while same-frame tree expansions stay bounded.
pub(super) fn allocate_sidebar_section_heights(
    sections: &[SidebarSectionSpec],
    available_height: f32,
) -> Vec<f32> {
    if sections.is_empty() {
        return Vec::new();
    }
    let mut result = vec![0.0; sections.len()];
    let mut active: Vec<usize> = Vec::with_capacity(sections.len());
    let mut expanded_indices: Vec<usize> = Vec::with_capacity(sections.len());
    let mut remaining = available_height.max(0.0);

    for (idx, sec) in sections.iter().enumerate() {
        let min_h = sec.header_height.max(0.0);
        if sec.collapsed {
            result[idx] = min_h;
            remaining = (remaining - min_h).max(0.0);
        } else {
            expanded_indices.push(idx);
            if sec.natural_height <= min_h {
                result[idx] = min_h;
                remaining = (remaining - min_h).max(0.0);
            } else {
                active.push(idx);
            }
        }
    }

    let mut all_fit = true;
    while !active.is_empty() {
        let share = remaining / active.len() as f32;
        let mut froze_any = false;
        let mut next_active = Vec::with_capacity(active.len());
        for &idx in &active {
            let natural = sections[idx]
                .natural_height
                .max(sections[idx].header_height);
            if natural <= share + 0.01 {
                result[idx] = natural;
                remaining = (remaining - natural).max(0.0);
                froze_any = true;
            } else {
                next_active.push(idx);
            }
        }
        if !froze_any {
            all_fit = false;
            for &idx in &next_active {
                let min_h = sections[idx].header_height.max(0.0);
                result[idx] = share.max(min_h);
            }
            remaining = 0.0;
            break;
        }
        active = next_active;
    }

    if all_fit && remaining > 0.0 && !expanded_indices.is_empty() {
        let bonus = remaining / expanded_indices.len() as f32;
        for idx in expanded_indices {
            result[idx] += bonus;
        }
    }

    result
}

pub(super) struct NavigationView {
    workspace: WeakEntity<Workspace>,
    width: f32,
    header: bool,
}

impl NavigationView {
    fn mount(
        width: f32,
        header: bool,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let workspace = cx.entity();
        let key = if header {
            "navigation-header"
        } else {
            "navigation-sidebar"
        };
        let view = local_view(key, window, cx, |_, cx| {
            cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
            Self {
                workspace: workspace.downgrade(),
                width,
                header,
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

    pub(super) fn header(
        width: f32,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> AnyElement {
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
                if self.header {
                    workspace.center_header(self.width, window, cx)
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

const WORKSPACE_THREADS_DEFAULT_LIMIT: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorkspaceThreadMeta {
    is_pinned: bool,
    is_legacy_closed: bool,
    /// Higher value = higher priority: 2 = attention (approval/question/failed),
    /// 1 = running/queued, 0 = normal/unread/idle.
    attention_rank: u8,
    activity: Option<chrono::DateTime<chrono::Local>>,
    /// Higher value = newer creation order.
    order_rank: usize,
    is_active: bool,
}

fn thread_attention_rank(status: Option<SessionStatus>) -> u8 {
    match status {
        Some(SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed) => 2,
        Some(SessionStatus::Running | SessionStatus::Queued) => 1,
        _ => 0,
    }
}

fn plan_workspace_threads(
    items: &[WorkspaceThreadMeta],
    expanded: bool,
    searching: bool,
    limit: usize,
) -> (Vec<usize>, usize) {
    let mut indices: Vec<usize> = (0..items.len()).collect();
    indices.sort_by(|&a, &b| {
        let ia = items[a];
        let ib = items[b];
        ia.is_legacy_closed
            .cmp(&ib.is_legacy_closed)
            .then_with(|| ib.is_pinned.cmp(&ia.is_pinned))
            .then_with(|| ib.attention_rank.cmp(&ia.attention_rank))
            .then_with(|| ib.activity.cmp(&ia.activity))
            .then_with(|| ib.order_rank.cmp(&ia.order_rank))
    });
    if searching || expanded || limit == 0 || indices.len() <= limit {
        return (indices, 0);
    }
    let total = indices.len();
    let active_pos = indices.iter().position(|&idx| items[idx].is_active);
    let mut visible = indices[..limit].to_vec();
    if let Some(pos) = active_pos
        && pos >= limit
    {
        visible[limit - 1] = indices[pos];
    }
    (visible, total - limit)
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
    pub(super) fn group_sidebar_status(
        &self,
        _workspace: &WorkArea,
        group: &crate::store::Group,
        selected: bool,
    ) -> Option<SessionStatus> {
        let mut failed = false;
        let mut running = false;
        let mut queued = false;
        let mut unread = !selected && self.ui_state.unread_group_mentions.contains(&group.id);
        for member in &group.members {
            let (approval, question, member_failed, unread_done) =
                self.chats.member_status_flags(&member.slug);
            if approval {
                return Some(SessionStatus::Approval);
            }
            if question {
                return Some(SessionStatus::Question);
            }
            if member_failed {
                failed = true;
            }
            if !selected && unread_done {
                unread = true;
            }
            match self.groups.pending(group.id, &member.slug).map(|r| r.state) {
                Some(yi_session::TaskState::Running) => running = true,
                Some(yi_session::TaskState::Queued) => queued = true,
                _ => {}
            }
        }
        if failed {
            Some(SessionStatus::Failed)
        } else if running {
            Some(SessionStatus::Running)
        } else if queued {
            Some(SessionStatus::Queued)
        } else if unread {
            Some(SessionStatus::Unread)
        } else {
            None
        }
    }

    fn select_nav_section(&mut self, section: NavSection, cx: &mut Context<Self>) {
        let same = if section.is_spaces() {
            self.ui_state.active_nav.is_spaces()
        } else {
            self.ui_state.active_nav == section
        };
        if self.is_right_sidebar_expanded() {
            self.panels.expanded = false;
            self.ui_state.active_nav = section;
            self.left_sidebar_open = true;
            self.schedule_ui_state_save(cx);
        } else if same {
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
            NavSection::Projects | NavSection::Conversations | NavSection::BotsAndGroups => {
                best = merge_status_group(
                    best,
                    projects_nav_status(library, |session| self.chats.session_status(session)),
                );
                if best == Some(WorkspaceStatusGroup::Pending) {
                    return best;
                }
                if let Some(workspace) = library.scratch_workspace() {
                    for session in workspace
                        .sessions
                        .iter()
                        .filter(|s| !s.archived && s.is_regular())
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
                    let selected = !self.in_schedule_view()
                        && self.view.library.selected_group() == Some(group.id);
                    if let Some(status) = self.group_sidebar_status(workspace, group, selected) {
                        best = merge_status_group(best, status_group(status));
                        if best == Some(WorkspaceStatusGroup::Pending) {
                            return best;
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
        let connected = self.connection.is_some();
        let ready = self.tx.is_some() || connected;

        let nav_button = |id: &'static str,
                          section: NavSection,
                          icon: Asset,
                          label: &'static str,
                          cx: &mut Context<Self>| {
            let available = !connected
                || match section {
                    NavSection::Schedules => false,
                    NavSection::BotsAndGroups => !self.view.library.global_bots.is_empty(),
                    _ => true,
                };
            let active = available
                && if section.is_spaces() {
                    active_nav.is_spaces()
                } else {
                    active_nav == section
                };
            let open_active = active && sidebar_open;
            let status = available
                .then(|| self.nav_section_status(section))
                .flatten();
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
                None if !available => tf!("{label} · Open on the host", "{label} · 请在主机上打开"),
                None => label.to_owned(),
            };
            let icon_color = if !available {
                surfaces.sub.opacity(0.45)
            } else if open_active {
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
                        .disabled(!available)
                        .when(available, |b| b.cursor_pointer())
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
            .disabled(busy || !ready || connected)
            .when(!busy && ready && !connected, |b| b.cursor_pointer())
            .border_1()
            .border_color(if memory_active {
                surfaces.accent_edge
            } else {
                transparent_black()
            })
            .when(memory_active, |b| b.bg(surfaces.tint))
            .accessibility_label(t("Memory Center", "记忆中心"))
            .tooltip(if connected {
                t(
                    "Memory Center · Open on the host",
                    "记忆中心 · 请在主机上打开",
                )
            } else {
                t("Memory Center", "记忆中心")
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(if connected {
                        surfaces.sub.opacity(0.45)
                    } else if memory_active {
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
                        Asset::Layers,
                        t("Spaces", "工作台"),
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
        let avail_h_state = window.use_keyed_state("sidebar-spaces-avail-h", cx, |_, _| 0.0f32);
        let proj_body_h_state =
            window.use_keyed_state("sidebar-projects-body-h", cx, |_, _| 0.0f32);
        let library = &self.view.library;
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let raw_query = self.sidebar_search.read(cx).value().trim().to_lowercase();
        let searching = !raw_query.is_empty();
        let active_nav = self.ui_state.active_nav;
        let connected = self.connection.is_some();
        let local_directory = self
            .connection
            .as_ref()
            .is_none_or(|c| c.client.cloud_id().is_none());
        let has_projects = library.projects.iter().any(|project| !project.scratch);
        let mut project_slots: Vec<usize> = Vec::new();
        let mut project_els: Vec<Div> = Vec::new();
        let mut scratch_info: Option<(usize, usize)> = None;
        let in_spaces = searching || active_nav.is_spaces();
        for (index, project) in library.projects.iter().enumerate() {
            if project.scratch {
                if in_spaces {
                    scratch_info = project.selected.map(|slot| (index, slot));
                }
                continue;
            }
            if in_spaces {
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
        let can_reorder_projects =
            !connected && !searching && !self.is_processing() && matched_projects > 1;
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
            .mx(SIDEBAR_INSET)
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

        let pane = effects::glass_pane(
            col().w(px(width)).min_h_0().flex_shrink_0(),
            "pane-frost-left",
            surfaces.sidebar,
            &surfaces,
            window,
            cx,
        )
        .py(SIDEBAR_INSET)
        .child(search_bar);

        if in_spaces {
            let show_projects = (!searching && active_nav.is_spaces()) || matched_projects > 0;
            let projects_collapsed = !searching && self.ui_state.projects_collapsed;
            let bot_spec = self.bot_roster_spec(&raw_query);
            let scratch_spec = scratch_info
                .and_then(|(p_idx, _)| self.view.library.projects[p_idx].workspace())
                .and_then(|ws| self.scratch_space_spec(ws, &raw_query));
            let measured_proj_body = *proj_body_h_state.read(cx);
            let proj_body_natural = if measured_proj_body > 0.5 {
                measured_proj_body
            } else {
                self.estimate_projects_body_height(&project_slots, has_projects, searching)
            };
            let proj_spec = show_projects.then_some(SidebarSectionSpec {
                collapsed: projects_collapsed,
                header_height: SECTION_HEADER_HEIGHT,
                natural_height: if projects_collapsed {
                    SECTION_HEADER_HEIGHT
                } else {
                    SECTION_HEADER_OVERHEAD + proj_body_natural
                },
            });

            let stored_avail = *avail_h_state.read(cx);
            let available_body_h = if stored_avail > 1.0 {
                stored_avail
            } else {
                (f32::from(window.viewport_size().height) - 122.0).max(180.0)
            };

            let mut present_specs: Vec<SidebarSectionSpec> = Vec::with_capacity(3);
            let bot_slot = bot_spec.map(|spec| {
                let idx = present_specs.len();
                present_specs.push(spec);
                idx
            });
            let scratch_slot = scratch_spec.map(|spec| {
                let idx = present_specs.len();
                present_specs.push(spec);
                idx
            });
            let proj_slot = proj_spec.map(|spec| {
                let idx = present_specs.len();
                present_specs.push(spec);
                idx
            });
            let dividers_h =
                present_specs.len().saturating_sub(1) as f32 * SECTION_DIVIDER_TOTAL_HEIGHT;
            let caps = allocate_sidebar_section_heights(
                &present_specs,
                (available_body_h - dividers_h).max(0.0),
            );

            let bot_max_body_h = bot_slot.zip(bot_spec).and_then(|(idx, spec)| {
                let cap = caps[idx];
                (!spec.collapsed && spec.natural_height > cap + 0.5)
                    .then_some((cap - SECTION_HEADER_OVERHEAD).max(0.0))
            });
            let scratch_max_body_h = scratch_slot.zip(scratch_spec).and_then(|(idx, spec)| {
                let cap = caps[idx];
                (!spec.collapsed && spec.natural_height > cap + 0.5)
                    .then_some((cap - SECTION_HEADER_OVERHEAD).max(0.0))
            });
            let proj_max_body_h = proj_slot
                .filter(|_| !projects_collapsed)
                .map(|idx| (caps[idx] - SECTION_HEADER_OVERHEAD).max(0.0));

            let bots_section =
                self.sidebar_bot_roster(&raw_query, bot_max_body_h, &surfaces, window, cx);
            let conversations_section = scratch_info.and_then(|(index, slot)| {
                let workspace = self.view.library.projects[index].workspace()?;
                self.sidebar_scratch_space(
                    Click::NewSession(index, slot),
                    workspace,
                    &raw_query,
                    scratch_max_body_h,
                    &surfaces,
                    window,
                    cx,
                )
            });
            let projects_section = if show_projects {
                let chevron_progress = sidebar_reveal_progress(
                    "projects-section-chevron".into(),
                    !projects_collapsed,
                    window,
                    cx,
                );
                let header = row()
                    .group("sidebar-section-projects")
                    .flex_shrink_0()
                    .mx(SIDEBAR_INSET)
                    .h(px(SECTION_HEADER_HEIGHT))
                    .pl_1p5()
                    .pr(px(5.))
                    .gap_1()
                    .child(
                        row()
                            .id("sidebar-projects-toggle")
                            .flex_1()
                            .min_w_0()
                            .h(px(24.))
                            .px_1()
                            .gap_1()
                            .items_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|s| s.bg(surfaces.over.opacity(0.6)))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.ui_state.projects_collapsed = !s.ui_state.projects_collapsed;
                                s.schedule_ui_state_save(cx);
                                cx.notify();
                            }))
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .rotate(percentage(chevron_progress * 0.25))
                                    .with_size(px(12.))
                                    .text_color(surfaces.sub)
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(surfaces.sub)
                                    .truncate()
                                    .child(t("Projects", "项目")),
                            )
                            .when(matched_projects > 0, |r| {
                                r.child(
                                    div()
                                        .px_1p5()
                                        .rounded_full()
                                        .bg(surfaces.over)
                                        .text_size(px(10.))
                                        .text_color(surfaces.mut_fg)
                                        .child(matched_projects.to_string()),
                                )
                            }),
                    )
                    .when(local_directory, |header| {
                        header.child(
                            div()
                                .flex_shrink_0()
                                .opacity(0.65)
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
                        )
                    });
                Some(
                    col()
                        .min_w_0()
                        .flex_shrink_0()
                        .gap(px(SECTION_HEADER_GAP))
                        .child(header)
                        .when(!projects_collapsed, |d| {
                            d.child(
                                scroll_edges::VerticalScroll::new(
                                    col()
                                        .id("sidebar-projects-scroll")
                                        .min_w_0()
                                        .px(SIDEBAR_INSET)
                                        .child(
                                            col().flex_shrink_0().min_w_0().child(projects).when(
                                                !has_projects && !searching,
                                                |d| {
                                                    d.child(
                                                        div()
                                                            .h(px(28.))
                                                            .flex()
                                                            .items_center()
                                                            .px_2()
                                                            .child(hint(
                                                                t(
                                                                    "No projects added yet",
                                                                    "尚未添加项目",
                                                                ),
                                                                cx,
                                                            )),
                                                    )
                                                },
                                            ),
                                        ),
                                )
                                .track_scroll(&self.left_sidebar_scroll)
                                .when_some(proj_max_body_h, |s, h| s.max_h(px(h)))
                                .scrollbar(),
                            )
                        }),
                )
            } else {
                None
            };

            let mut pane = pane;
            let mut has_schedules = false;
            if !connected
                && searching
                && let Some(section) = self.sidebar_schedules(&raw_query, &surfaces, window, cx)
            {
                has_schedules = true;
                pane = pane
                    .child(
                        scroll_edges::VerticalScroll::new(
                            section
                                .id("sidebar-schedules-search-scroll")
                                .px(SIDEBAR_INSET),
                        )
                        .max_h(px(160.))
                        .scrollbar()
                        .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .h(px(1.))
                            .mx(SIDEBAR_INSET + px(8.))
                            .my(px(SECTION_DIVIDER_MARGIN_Y))
                            .bg(surfaces.line),
                    );
            }

            let sections: Vec<Div> = [bots_section, conversations_section, projects_section]
                .into_iter()
                .flatten()
                .collect();
            let mut inner_body = col().size_full().min_h_0().min_w_0().overflow_hidden();
            if sections.is_empty() && searching && !has_schedules {
                inner_body = inner_body.child(
                    div()
                        .px(SIDEBAR_INSET + px(8.))
                        .py_2()
                        .child(hint(t("No matching results", "没有找到匹配的结果"), cx)),
                );
            } else {
                for (idx, section) in sections.into_iter().enumerate() {
                    if idx > 0 {
                        inner_body = inner_body.child(
                            div()
                                .flex_shrink_0()
                                .h(px(1.))
                                .mx(SIDEBAR_INSET + px(8.))
                                .my(px(SECTION_DIVIDER_MARGIN_Y))
                                .bg(surfaces.line),
                        );
                    }
                    inner_body = inner_body.child(section);
                }
            }

            let proj_scroll_handle = self.left_sidebar_scroll.clone();
            let avail_h_measure = avail_h_state.clone();
            let proj_body_h_measure = proj_body_h_state.clone();
            let measure_proj = show_projects && !projects_collapsed;
            let body_frame = col()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .on_children_prepainted(move |bounds, window, cx| {
                    let mut changed = false;
                    if let Some(inner_bounds) = bounds.first() {
                        let h = f32::from(inner_bounds.size.height);
                        if h > 1.0 && (h - *avail_h_measure.read(cx)).abs() > 0.5 {
                            let avail_h_measure = avail_h_measure.clone();
                            changed = true;
                            window.on_next_frame(move |_, cx| {
                                avail_h_measure.update(cx, |value, cx| {
                                    *value = h;
                                    cx.notify();
                                });
                            });
                        }
                    }
                    if measure_proj && let Some(b) = proj_scroll_handle.bounds_for_item(0) {
                        let h = f32::from(b.size.height);
                        if (h - *proj_body_h_measure.read(cx)).abs() > 0.5 {
                            let proj_body_h_measure = proj_body_h_measure.clone();
                            changed = true;
                            window.on_next_frame(move |_, cx| {
                                proj_body_h_measure.update(cx, |value, cx| {
                                    *value = h;
                                    cx.notify();
                                });
                            });
                        }
                    }
                    let _ = changed;
                })
                .child(inner_body);

            pane.child(body_frame).child(effects::pane_glass_rim(cx))
        } else {
            let mut sections: Vec<Div> = Vec::new();
            if !connected
                && (searching || active_nav == NavSection::Schedules)
                && let Some(section) = self.sidebar_schedules(&raw_query, &surfaces, window, cx)
            {
                sections.push(section.flex_shrink_0());
            }
            if matched_projects > 0 {
                let header = row()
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
                    .when(local_directory, |header| {
                        header.child(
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
                        )
                    });
                sections.push(
                    col()
                        .flex_shrink_0()
                        .min_w_0()
                        .gap_1()
                        .child(header)
                        .child(projects)
                        .when(!has_projects && !searching, |d| {
                            d.child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .child(hint(t("No projects added yet", "尚未添加项目"), cx)),
                            )
                        }),
                );
            }

            let mut list = col().id("sidebar-scroll").min_w_0().px(SIDEBAR_INSET);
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
            pane.child(
                scroll_edges::VerticalScroll::new(list)
                    .track_scroll(&self.left_sidebar_scroll)
                    .flex_1(),
            )
            .child(effects::pane_glass_rim(cx))
        }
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
                t("Copy selection in terminal", "终端复制选中文本"),
                &[&["Ctrl", "C"], &["Ctrl", "Shift", "C"], &["Ctrl", "Ins"]],
            ),
            shortcut_row(
                t("Select all in terminal", "终端全选文本"),
                &[&["Ctrl", "Shift", "A"]],
            ),
            shortcut_row(
                t("Paste text in terminal", "终端粘贴文本"),
                &[&["Ctrl", "V"], &["Ctrl", "Shift", "V"], &["Shift", "Ins"]],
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
                    || workspace
                        .groups
                        .iter()
                        .any(|g| matches_query(&g.name, query))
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
        let can_reorder = self.connection.is_none() && query.is_empty() && !self.is_processing();
        let can_reorder_projects = can_reorder
            && self
                .view
                .library
                .projects
                .iter()
                .filter(|p| !p.scratch)
                .count()
                > 1;
        let can_reorder_workspaces = can_reorder && project.workspaces.len() > 1;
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
                        .ml(px(12.))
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
                                    query,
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

    fn bot_roster_spec(&self, query: &str) -> Option<SidebarSectionSpec> {
        let searching = !query.trim().is_empty();
        let connected = self.connection.is_some();
        let matched_count = self
            .view
            .library
            .global_bots
            .iter()
            .filter(|bot| {
                !searching
                    || matches_query(&bot.name, query)
                    || matches_query(&bot.prompt, query)
                    || matches_query(bot.agent.name(), query)
            })
            .count();
        if matched_count == 0 && (searching || connected) {
            return None;
        }
        let collapsed = !searching && self.ui_state.bots_collapsed;
        let natural_height = if collapsed {
            SECTION_HEADER_HEIGHT
        } else if matched_count == 0 {
            SECTION_HEADER_OVERHEAD + 46.0
        } else {
            let rows = matched_count.div_ceil(2);
            SECTION_HEADER_OVERHEAD + 2.0 + rows as f32 * 44.0 + rows.saturating_sub(1) as f32 * 6.0
        };
        Some(SidebarSectionSpec {
            collapsed,
            header_height: SECTION_HEADER_HEIGHT,
            natural_height,
        })
    }

    fn scratch_space_spec(&self, workspace: &WorkArea, query: &str) -> Option<SidebarSectionSpec> {
        let searching = !query.trim().is_empty();
        let group_count = if self.connection.is_none() {
            workspace
                .groups
                .iter()
                .filter(|g| matches_query(&g.name, query))
                .count()
        } else {
            0
        };
        let session_count = workspace
            .sessions
            .iter()
            .filter(|session| {
                !session.archived && session.is_regular() && matches_query(&session.name, query)
            })
            .count();
        let total = group_count + session_count;
        if searching && total == 0 {
            return None;
        }
        let collapsed = !searching && self.ui_state.scratch_collapsed;
        let natural_height = if collapsed {
            SECTION_HEADER_HEIGHT
        } else if total == 0 {
            SECTION_HEADER_OVERHEAD + 28.0
        } else {
            SECTION_HEADER_OVERHEAD + total as f32 * 33.0 + total.saturating_sub(1) as f32 * 2.0
        };
        Some(SidebarSectionSpec {
            collapsed,
            header_height: SECTION_HEADER_HEIGHT,
            natural_height,
        })
    }

    fn estimate_projects_body_height(
        &self,
        project_slots: &[usize],
        has_projects: bool,
        searching: bool,
    ) -> f32 {
        if !has_projects && !searching {
            return 28.0;
        }
        let active_ws = (!self.in_schedule_view()
            && self.view.library.selected_scheduled().is_none())
        .then(|| {
            let p = self.view.library.selected?;
            let w = self.view.library.projects.get(p)?.selected?;
            Some((p, w))
        })
        .flatten();
        let mut h = project_slots.len().saturating_sub(1) as f32 * 4.0;
        for &idx in project_slots {
            h += 38.0;
            if searching || self.expanded_projects.contains(&idx) {
                let project = &self.view.library.projects[idx];
                h += 8.0 + project.workspaces.len() as f32 * 40.0;
                for (ws_idx, ws) in project.workspaces.iter().enumerate() {
                    let is_selected = active_ws == Some((idx, ws_idx));
                    let expanded_threads =
                        searching || (is_selected && !self.collapsed_workspaces.contains(&ws.id));
                    if expanded_threads {
                        let count = ws
                            .sessions
                            .iter()
                            .filter(|s| !s.archived && s.is_regular())
                            .count()
                            + if self.connection.is_none() {
                                ws.groups.len()
                            } else {
                                0
                            };
                        let visible =
                            if searching || self.expanded_workspace_threads.contains(&ws.id) {
                                count
                            } else {
                                count.min(WORKSPACE_THREADS_DEFAULT_LIMIT)
                            };
                        if visible > 0 {
                            h += 6.0 + visible as f32 * 30.0;
                            if !searching && count > WORKSPACE_THREADS_DEFAULT_LIMIT {
                                h += 28.0;
                            }
                        }
                    }
                }
            }
        }
        h
    }

    fn sidebar_bot_roster(
        &self,
        query: &str,
        max_body_h: Option<f32>,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let bots = &self.view.library.global_bots;
        let searching = !query.trim().is_empty();
        let connected = self.connection.is_some();
        let busy = self.is_processing();
        let matched: Vec<&Bot> = bots
            .iter()
            .filter(|bot| {
                !searching
                    || matches_query(&bot.name, query)
                    || matches_query(&bot.prompt, query)
                    || matches_query(bot.agent.name(), query)
            })
            .collect();
        if matched.is_empty() && (searching || connected) {
            return None;
        }
        let collapsed = !searching && self.ui_state.bots_collapsed;
        let chevron_progress =
            sidebar_reveal_progress("bot-roster-chevron".into(), !collapsed, window, cx);
        let theme = cx.theme();
        let header = row()
            .group("sidebar-section-bots")
            .flex_shrink_0()
            .mx(SIDEBAR_INSET)
            .h(px(SECTION_HEADER_HEIGHT))
            .pl_1p5()
            .pr(px(5.))
            .gap_1()
            .items_center()
            .child(
                row()
                    .id("sidebar-bots-toggle")
                    .flex_1()
                    .min_w_0()
                    .h(px(24.))
                    .px_1()
                    .gap_1()
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(surfaces.over.opacity(0.6)))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.ui_state.bots_collapsed = !s.ui_state.bots_collapsed;
                        s.schedule_ui_state_save(cx);
                        cx.notify();
                    }))
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .rotate(percentage(chevron_progress * 0.25))
                            .with_size(px(12.))
                            .text_color(surfaces.sub)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(surfaces.sub)
                            .truncate()
                            .child("Bots"),
                    )
                    .when(!bots.is_empty(), |r| {
                        r.child(
                            div()
                                .px_1p5()
                                .rounded_full()
                                .bg(surfaces.over)
                                .text_size(px(10.))
                                .text_color(surfaces.mut_fg)
                                .child(bots.len().to_string()),
                        )
                    }),
            )
            .when(!connected, |header| {
                header.child(
                    div()
                        .flex_shrink_0()
                        .opacity(0.65)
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
                )
            });

        let (_, active_ws_info, can_invite_active) = self.bot_action_menu_context();
        let active_group_id = self.view.library.active_group();
        let active_session_bot = (!self.in_schedule_view())
            .then(|| {
                self.view
                    .library
                    .session()
                    .map(|s| (s.slug.clone(), s.bot_id))
            })
            .flatten();

        let body = if collapsed {
            None
        } else if matched.is_empty() {
            Some(
                col().px(SIDEBAR_INSET).child(
                    row()
                        .id("sidebar-empty-bot-cta")
                        .w_full()
                        .h(px(46.))
                        .px_2p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(11.))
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
                                .size(px(26.))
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
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(t("Create a dedicated Bot", "创建专属 Bot")),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(surfaces.sub)
                                        .truncate()
                                        .child(t(
                                            "Persona + skills + memory",
                                            "人设 · 技能 · 记忆",
                                        )),
                                ),
                        )
                        .child(
                            Icon::new(Asset::Plus)
                                .with_size(px(13.))
                                .text_color(surfaces.sub),
                        ),
                ),
            )
        } else {
            let weak = cx.weak_entity();
            let mut rows_el = Vec::new();
            for pair in matched.chunks(2) {
                let mut pair_row = row().w_full().gap_1p5();
                for bot in pair {
                    let bot_id = bot.id;
                    let bot_name = bot.name.clone();
                    let bot_agent = bot.agent;
                    let topics = self.bot_topics(bot_id);
                    let highlight_status = topics
                        .iter()
                        .map(|(_, s, _)| *s)
                        .find(|s| {
                            matches!(
                                s,
                                SessionStatus::Approval
                                    | SessionStatus::Question
                                    | SessionStatus::Failed
                            )
                        })
                        .or_else(|| {
                            topics.iter().map(|(_, s, _)| *s).find(|s| {
                                matches!(s, SessionStatus::Running | SessionStatus::Queued)
                            })
                        })
                        .or_else(|| {
                            topics
                                .iter()
                                .map(|(_, s, _)| *s)
                                .find(|s| *s == SessionStatus::Unread)
                        });
                    let in_active_thread = active_group_id
                        .and_then(|gid| self.view.library.group(gid))
                        .is_some_and(|(ws, group)| {
                            group.members.iter().any(|m| {
                                ws.sessions
                                    .iter()
                                    .any(|s| s.slug == m.slug && s.bot_id == Some(bot_id))
                            })
                        })
                        || active_session_bot
                            .as_ref()
                            .is_some_and(|(_, b)| *b == Some(bot_id));
                    let dot_color = match highlight_status {
                        Some(SessionStatus::Failed) => Some(theme.danger),
                        Some(SessionStatus::Approval | SessionStatus::Question) => {
                            Some(theme.warning)
                        }
                        Some(SessionStatus::Running | SessionStatus::Queued) => Some(theme.primary),
                        Some(SessionStatus::Unread) => Some(theme.ring),
                        _ => None,
                    };
                    let (status_text, status_color) = match highlight_status {
                        Some(SessionStatus::Approval) => (t("Approval", "待审批"), theme.warning),
                        Some(SessionStatus::Question) => (t("Question", "待回答"), theme.warning),
                        Some(SessionStatus::Failed) => (t("Error", "异常"), theme.danger),
                        Some(SessionStatus::Running) => (t("Running", "忙碌"), theme.primary),
                        Some(SessionStatus::Queued) => (t("Queued", "排队"), theme.primary),
                        Some(SessionStatus::Unread) => (t("Unread", "未读"), theme.ring),
                        _ => (bot_agent.name(), surfaces.sub),
                    };
                    let card_bg = if in_active_thread {
                        surfaces.tint
                    } else {
                        surfaces.card
                    };
                    let card_border = if in_active_thread {
                        surfaces.accent_edge
                    } else {
                        surfaces.line
                    };
                    let tile_weak = weak.clone();
                    let active_ws_for_menu = active_ws_info.clone();
                    let tile = div()
                        .flex_1()
                        .min_w_0()
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |s, event, w, cx| {
                                s.show_bot_menu(bot_id, event, w, cx);
                            }),
                        )
                        .child(
                            Button::new(SharedString::from(format!("bot-roster-tile-{bot_id}")))
                                .ghost()
                                .focus_ring(false)
                                .w_full()
                                .h(px(44.))
                                .px_1p5()
                                .py_1()
                                .rounded(px(11.))
                                .bg(card_bg)
                                .border_1()
                                .border_color(card_border)
                                .disabled(busy || !self.can_write())
                                .cursor_pointer()
                                .tooltip(tf!(
                                    "{bot_name} · Click for actions (DM, invite, configure)",
                                    "{bot_name} · 点击发起私聊、拉入当前会话或配置"
                                ))
                                .accessibility_label(bot_name.clone())
                                .child(
                                    row()
                                        .w_full()
                                        .min_w_0()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            super::bots::bot_pixel_avatar(
                                                bot.resolved_avatar(),
                                                px(26.),
                                                px(8.),
                                            )
                                            .when_some(dot_color, |d, color| {
                                                d.child(
                                                    div()
                                                        .absolute()
                                                        .bottom(px(-2.))
                                                        .right(px(-2.))
                                                        .size(px(8.))
                                                        .rounded_full()
                                                        .bg(color)
                                                        .border(px(1.5))
                                                        .border_color(card_bg),
                                                )
                                            }),
                                        )
                                        .child(
                                            col()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(1.))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(theme.foreground)
                                                        .truncate()
                                                        .child(bot_name.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(10.))
                                                        .text_color(status_color)
                                                        .truncate()
                                                        .child(status_text),
                                                ),
                                        ),
                                )
                                .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                                    Self::build_bot_action_menu(
                                        menu,
                                        bot_id,
                                        tile_weak.clone(),
                                        connected,
                                        can_invite_active,
                                        active_ws_for_menu.clone(),
                                    )
                                }),
                        );
                    pair_row = pair_row.child(tile);
                }
                if pair.len() == 1 {
                    pair_row = pair_row.child(div().flex_1().min_w_0());
                }
                rows_el.push(pair_row);
            }
            Some(
                col().child(
                    scroll_edges::VerticalScroll::new(
                        col()
                            .id("bot-roster-scroll")
                            .gap(px(6.))
                            .pt(px(2.))
                            .px(SIDEBAR_INSET)
                            .children(rows_el),
                    )
                    .track_scroll(&self.bot_roster_scroll)
                    .when_some(max_body_h, |s, h| s.max_h(px(h)))
                    .scrollbar(),
                ),
            )
        };

        Some(
            col()
                .min_w_0()
                .flex_shrink_0()
                .gap(px(SECTION_HEADER_GAP))
                .child(header)
                .children(body),
        )
    }

    #[allow(dead_code)]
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

        let can_reorder_bots = self.connection.is_none() && !searching && !busy && bots.len() > 1;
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

        if cards.is_empty() && (searching || self.connection.is_some()) {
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
            .when(self.connection.is_none(), |header| {
                header.child(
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
                )
            });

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
        let can_chat = can_open_chat
            && match &self.connection {
                Some(connection) => connection
                    .providers
                    .iter()
                    .any(|&provider| Agent::from(provider) == bot.agent),
                None => self.settings.can_use_provider(bot.agent),
            };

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

        let avatar = super::bots::bot_pixel_avatar(bot.resolved_avatar(), px(30.), px(9.))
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
                .disabled(busy || !self.can_write() || !can_chat)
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
                                        .filter(|ws| {
                                            s.connection.is_some() || ws.directory(project).is_dir()
                                        })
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
            icon: drag_sort::GhostIcon::BotAvatar(bot.resolved_avatar()),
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
                                    move |s, event, w, cx| s.show_session_menu(&slug, event, w, cx)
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

    fn bot_action_menu_context(&self) -> (bool, Option<(String, String)>, bool) {
        let connected = self.connection.is_some();
        let active_ws_info = self
            .view
            .library
            .project()
            .filter(|p| !p.scratch)
            .zip(self.view.library.workspace())
            .map(|(_, ws)| (ws.id.clone(), ws.name.clone()));
        let active_group_id = self.view.library.active_group();
        let has_active_session = !self.in_schedule_view() && self.view.library.session().is_some();
        let can_invite_active = !connected
            && (active_group_id.is_some()
                || (has_active_session && self.view.library.workspace().is_some()));
        (connected, active_ws_info, can_invite_active)
    }

    fn build_bot_action_menu(
        mut menu: PopupMenu,
        bot_id: Uuid,
        weak: WeakEntity<Self>,
        connected: bool,
        can_invite_active: bool,
        active_ws: Option<(String, String)>,
    ) -> PopupMenu {
        let w_dm = weak.clone();
        menu = menu.item(
            PopupMenuItem::new(t("Direct message (Chats)", "发私聊（对话）"))
                .icon(Asset::MessageSquare)
                .on_click(move |_, w, cx| {
                    let _ = w_dm.update(cx, |s, cx| {
                        s.click(Click::OpenBot(bot_id), w, cx);
                    });
                }),
        );
        if can_invite_active {
            let w_inv = weak.clone();
            menu = menu.item(
                PopupMenuItem::new(t("Invite into current chat / group", "拉入当前会话 / 群聊"))
                    .icon(Asset::UserPlus)
                    .on_click(move |_, w, cx| {
                        let _ = w_inv.update(cx, |s, cx| {
                            s.click(Click::InviteBotToActive(bot_id), w, cx);
                        });
                    }),
            );
        }
        if let Some((ws_id, ws_name)) = active_ws {
            let w_ws = weak.clone();
            menu = menu.item(
                PopupMenuItem::new(tf!("New chat in \"{ws_name}\"", "在「{ws_name}」新建会话"))
                    .icon(Asset::Plus)
                    .on_click(move |_, w, cx| {
                        let _ = w_ws.update(cx, |s, cx| {
                            s.click(Click::StartBotInWorkspace(bot_id, ws_id.clone()), w, cx);
                        });
                    }),
            );
        }
        if !connected {
            let w_mem = weak.clone();
            let w_edit = weak.clone();
            let w_del = weak;
            menu = menu
                .separator()
                .item(
                    PopupMenuItem::new(t("Bot memory", "专属记忆"))
                        .icon(Asset::Brain)
                        .on_click(move |_, w, cx| {
                            let _ = w_mem.update(cx, |s, cx| {
                                s.click(
                                    Click::Form(Form::Memory {
                                        scope: MemoryScope::Bot(bot_id),
                                    }),
                                    w,
                                    cx,
                                );
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(t("Persona & settings", "人设与配置"))
                        .icon(Asset::Pencil)
                        .on_click(move |_, w, cx| {
                            let _ = w_edit.update(cx, |s, cx| {
                                s.click(Click::Form(Form::BotEditor(Some(bot_id))), w, cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(t("Delete Bot", "删除 Bot"))
                        .icon(Asset::Trash)
                        .on_click(move |_, w, cx| {
                            let _ = w_del.update(cx, |s, cx| {
                                s.click(Click::Form(Form::DeleteBot(bot_id)), w, cx);
                            });
                        }),
                );
        }
        menu
    }

    fn show_bot_menu(
        &mut self,
        bot_id: Uuid,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_processing() || !self.can_write() {
            return;
        }
        cx.stop_propagation();
        let weak = cx.weak_entity();
        let (connected, active_ws_info, can_invite_active) = self.bot_action_menu_context();
        self.show_menu_at(event.position, window, cx, move |menu| {
            Self::build_bot_action_menu(
                menu,
                bot_id,
                weak,
                connected,
                can_invite_active,
                active_ws_info,
            )
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn sidebar_scratch_space(
        &self,
        new_session: Click,
        workspace: &WorkArea,
        query: &str,
        max_body_h: Option<f32>,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let searching = !query.trim().is_empty();
        let active_group = (!self.in_schedule_view())
            .then(|| self.view.library.selected_group())
            .flatten();
        let active = (!self.in_schedule_view() && active_group.is_none())
            .then(|| self.view.library.session())
            .flatten();
        let groups: Vec<_> = if self.connection.is_none() {
            workspace
                .groups
                .iter()
                .filter(|g| matches_query(&g.name, query))
                .collect()
        } else {
            Vec::new()
        };
        let sessions: Vec<_> = workspace
            .sessions
            .iter()
            .rev()
            .filter(|session| {
                !session.archived && session.is_regular() && matches_query(&session.name, query)
            })
            .collect();
        if searching && sessions.is_empty() && groups.is_empty() {
            return None;
        }
        let collapsed = !searching && self.ui_state.scratch_collapsed;
        let chevron_progress =
            sidebar_reveal_progress("scratch-space-chevron".into(), !collapsed, window, cx);
        let row_font_size = window.rem_size() * 0.84;
        let mut rows: Vec<AnyElement> = Vec::with_capacity(groups.len() + sessions.len());
        for group in &groups {
            let group_id = group.id;
            let selected = active_group == Some(group_id);
            let group_status = self.group_sidebar_status(workspace, group, selected);
            let left_icon: AnyElement = if let Some(status) = group_status {
                status_icon(status, px(14.), cx)
            } else {
                group_chat_icon()
                    .with_size(px(15.))
                    .text_color(if selected {
                        surfaces.info
                    } else {
                        surfaces.info.opacity(0.88)
                    })
                    .into_any_element()
            };
            let label_el = truncated_label(
                SharedString::from(format!("scratch-group-label-{group_id}")),
                group.name.clone(),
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
            let member_count = group.members.len();
            let is_pinned_group = self.ui_state.pinned_groups.contains(&group_id);
            rows.push(
                div()
                    .relative()
                    .flex_shrink_0()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |s, event, w, cx| {
                            s.show_group_menu(group_id, event, w, cx);
                        }),
                    )
                    .child(
                        Button::new(SharedString::from(format!("scratch-group-{group_id}")))
                            .ghost()
                            .focus_ring(false)
                            .w_full()
                            .h(px(33.))
                            .px_2()
                            .rounded(ITEM_RADIUS)
                            .border_1()
                            .border_color(if selected {
                                surfaces.accent_edge
                            } else {
                                transparent_black()
                            })
                            .when(selected, |b| {
                                b.bg(surfaces.tint).font_weight(FontWeight::MEDIUM)
                            })
                            .disabled(self.is_processing())
                            .when(!self.is_processing(), |b| b.cursor_pointer())
                            .accessibility_label(tf!("Group · {}", "群聊 · {}", group.name))
                            .child(
                                row()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .text_sm()
                                    .text_color(if selected {
                                        cx.theme().foreground
                                    } else {
                                        surfaces.soft
                                    })
                                    .child(
                                        row()
                                            .size(px(15.))
                                            .flex_shrink_0()
                                            .justify_center()
                                            .child(left_icon),
                                    )
                                    .child(label_el)
                                    .when(is_pinned_group, |r| {
                                        r.child(
                                            Icon::new(Asset::StarFill)
                                                .with_size(px(11.))
                                                .text_color(surfaces.warning.opacity(0.85))
                                                .flex_shrink_0(),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1()
                                            .rounded(px(5.))
                                            .bg(surfaces.tint)
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().ring)
                                            .child(member_count.to_string()),
                                    ),
                            )
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.run(Command::SelectGroup(Some(group_id)), cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        for session in sessions {
            let selected = active.is_some_and(|a| a.slug == session.slug);
            let status = self.chats.session_status(session);
            let show_status = shows_session_status_icon(status);
            let session_bot = session
                .bot_id
                .and_then(|id| self.view.library.global_bot(id));
            let icon: AnyElement = if show_status {
                status_icon(status, SESSION_ICON_SIZE, cx)
            } else if let Some(bot) = session_bot {
                super::bots::bot_pixel_avatar(bot.resolved_avatar(), SESSION_ICON_SIZE, px(4.))
                    .into_any_element()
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
            let is_pinned = self.ui_state.pinned_sessions.contains(&slug);
            let can_archive = !self.is_processing() && self.can_write();
            let grp_id = SharedString::from(format!("scratch-row-{slug}"));
            let archive_slug = slug.clone();
            let row_hover_bg = surfaces.over.opacity(0.6);
            let row_button = ButtonCustomVariant::new(cx);
            rows.push(
                row()
                    .group(grp_id.clone())
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .h(px(33.))
                    .pr_1p5()
                    .gap_0p5()
                    .rounded(ITEM_RADIUS)
                    .border_1()
                    .border_color(if selected {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    })
                    .when(selected, |r| r.bg(surfaces.tint))
                    .when(!selected, |r| r.hover(move |s| s.bg(row_hover_bg)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener({
                            let slug = slug.clone();
                            move |s, event, w, cx| s.show_session_menu(&slug, event, w, cx)
                        }),
                    )
                    .child(
                        Button::new(SharedString::from(format!("conversation-{slug}")))
                            .custom(row_button)
                            .focus_ring(false)
                            .h_full()
                            .flex_1()
                            .min_w_0()
                            .w_auto()
                            .pl_2()
                            .pr_1()
                            .rounded(ITEM_RADIUS)
                            .when(selected, |b| b.font_weight(FontWeight::MEDIUM))
                            .disabled(self.is_processing())
                            .when(!self.is_processing(), |b| b.cursor_pointer())
                            .accessibility_id(format!("conversation-{slug}"))
                            .accessibility_label(self.chats.task_label(session))
                            .child(
                                row()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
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
                    )
                    .child(
                        div()
                            .relative()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(21.))
                            .flex_shrink_0()
                            .when(is_pinned, |slot| {
                                slot.child(
                                    div()
                                        .when(can_archive, |d| {
                                            d.group_hover(grp_id.clone(), |s| s.opacity(0.))
                                        })
                                        .child(
                                            Icon::new(Asset::StarFill)
                                                .with_size(px(11.))
                                                .text_color(surfaces.warning.opacity(0.85)),
                                        ),
                                )
                            })
                            .when(can_archive, |slot| {
                                slot.child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .opacity(0.)
                                        .group_hover(grp_id, |s| s.opacity(1.))
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "scratch-archive-{archive_slug}"
                                            )))
                                            .ghost()
                                            .focus_ring(false)
                                            .xsmall()
                                            .size(px(21.))
                                            .rounded(px(6.))
                                            .icon(
                                                Icon::new(Asset::Archive)
                                                    .with_size(px(12.))
                                                    .text_color(surfaces.sub),
                                            )
                                            .tooltip(t("Archive session", "归档会话"))
                                            .accessibility_label(t("Archive session", "归档会话"))
                                            .on_click(cx.listener(move |s, _, w, cx| {
                                                cx.stop_propagation();
                                                s.click(
                                                    Click::Run(Command::Archive(
                                                        archive_slug.clone(),
                                                        true,
                                                    )),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                        ),
                                )
                            }),
                    )
                    .into_any_element(),
            );
        }
        let has_rows = !rows.is_empty();
        let total = rows.len();
        let ws_id = workspace.id.clone();
        let weak = cx.weak_entity();
        let can_write = !self.is_processing() && self.can_write();
        let connected = self.connection.is_some();
        let new_btn: AnyElement = if connected {
            self.new_session_button(
                &workspace.id,
                new_session,
                Button::new("new-conversation")
                    .accessibility_id("new-conversation")
                    .ghost()
                    .focus_ring(false)
                    .small()
                    .size(px(24.))
                    .rounded(px(7.))
                    .icon(Asset::Plus)
                    .accessibility_label(t("New chat", "新建对话"))
                    .tooltip(t("New chat", "新建对话")),
                cx,
            )
        } else {
            let new_click = new_session;
            Button::new("new-conversation")
                .accessibility_id("new-conversation")
                .ghost()
                .focus_ring(false)
                .small()
                .size(px(24.))
                .rounded(px(7.))
                .icon(Asset::Plus)
                .disabled(!can_write)
                .accessibility_label(t("New chat or group", "新建对话或协作群"))
                .tooltip(t("New chat or group", "新建对话或协作群"))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                    let w_new = weak.clone();
                    let new_click = new_click.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t("New chat", "新建对话"))
                            .icon(Asset::MessageSquare)
                            .on_click(move |_, w, cx| {
                                let _ = w_new.update(cx, |s, cx| s.click(new_click.clone(), w, cx));
                            }),
                    );
                    let w_grp = weak.clone();
                    let gid = ws_id.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t("New group chat", "新建协作群聊"))
                            .icon(group_chat_icon())
                            .on_click(move |_, w, cx| {
                                let _ = w_grp.update(cx, |s, cx| {
                                    s.click(Click::NewGroupInWorkspace(gid.clone()), w, cx);
                                });
                            }),
                    );
                    let bots: Vec<(Uuid, String)> = weak
                        .read_with(cx, |s, _| {
                            s.view
                                .library
                                .global_bots
                                .iter()
                                .map(|b| (b.id, b.name.clone()))
                                .collect()
                        })
                        .unwrap_or_default();
                    if !bots.is_empty() {
                        let w_sub = weak.clone();
                        menu = menu.separator().submenu_with_icon(
                            Some(Icon::new(Asset::Bot)),
                            t("Chat with Bot", "与 Bot 对话"),
                            window,
                            cx,
                            move |mut sub, _, _| {
                                for (bot_id, bot_name) in &bots {
                                    let bot_id = *bot_id;
                                    let w_b = w_sub.clone();
                                    sub = sub.item(
                                        PopupMenuItem::new(bot_name.clone())
                                            .icon(Asset::Bot)
                                            .on_click(move |_, w, cx| {
                                                let _ = w_b.update(cx, |s, cx| {
                                                    s.click(Click::NewBotTopic(bot_id), w, cx);
                                                });
                                            }),
                                    );
                                }
                                sub
                            },
                        );
                    }
                    menu
                })
                .into_any_element()
        };

        let header_row = row()
            .group("sidebar-section-conversations")
            .flex_shrink_0()
            .mx(SIDEBAR_INSET)
            .h(px(SECTION_HEADER_HEIGHT))
            .pl_1p5()
            .pr(px(5.))
            .gap_1()
            .child(
                row()
                    .id("sidebar-scratch-toggle")
                    .flex_1()
                    .min_w_0()
                    .h(px(24.))
                    .px_1()
                    .gap_1()
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(surfaces.over.opacity(0.6)))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.ui_state.scratch_collapsed = !s.ui_state.scratch_collapsed;
                        s.schedule_ui_state_save(cx);
                        cx.notify();
                    }))
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .rotate(percentage(chevron_progress * 0.25))
                            .with_size(px(12.))
                            .text_color(surfaces.sub)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(surfaces.sub)
                            .truncate()
                            .child(t("Chats", "对话")),
                    )
                    .when(total > 0, |r| {
                        r.child(
                            div()
                                .px_1p5()
                                .rounded_full()
                                .bg(surfaces.over)
                                .text_size(px(10.))
                                .text_color(surfaces.mut_fg)
                                .child(total.to_string()),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .opacity(0.65)
                    .group_hover("sidebar-section-conversations", |s| s.opacity(1.))
                    .child(new_btn),
            );

        let body = if collapsed {
            None
        } else if has_rows {
            Some(
                scroll_edges::VerticalScroll::new(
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
                        .gap(px(2.))
                        .px(SIDEBAR_INSET)
                        .children(rows),
                )
                .track_scroll(&self.conversation_scroll)
                .when_some(max_body_h, |s, h| s.max_h(px(h)))
                .scrollbar()
                .into_any_element(),
            )
        } else if !searching {
            Some(
                div()
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .px(SIDEBAR_INSET + px(8.))
                    .child(hint(
                        t(
                            "No chats yet — click + above",
                            "暂无对话，点击右上角 + 新建",
                        ),
                        cx,
                    ))
                    .into_any_element(),
            )
        } else {
            None
        };

        Some(
            col()
                .min_w_0()
                .flex_shrink_0()
                .gap(px(SECTION_HEADER_GAP))
                .child(header_row)
                .children(body),
        )
    }

    #[allow(dead_code)]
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
                            move |s, event, w, cx| s.show_session_menu(&slug, event, w, cx)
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
                            .accessibility_id(format!("conversation-{slug}"))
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
                                    self.new_session_button(
                                        &workspace.id,
                                        new_session,
                                        Button::new("new-conversation")
                                            .accessibility_id("new-conversation")
                                            .ghost()
                                            .focus_ring(false)
                                            .small()
                                            .size(px(24.))
                                            .rounded(px(7.))
                                            .icon(Asset::Plus)
                                            .accessibility_label(t("New chat", "新建对话"))
                                            .tooltip(t("New chat", "新建对话")),
                                        cx,
                                    ),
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
        query: &str,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let project = &self.view.library.projects[project_index];
        let workspace = &project.workspaces[index];
        let active_group = (!self.in_schedule_view())
            .then(|| self.view.library.selected_group())
            .flatten();
        let ws_selected = !self.in_schedule_view()
            && self.view.library.selected_scheduled().is_none()
            && self.view.library.selected == Some(project_index)
            && project.selected == Some(index);
        let selected = ws_selected && active_group.is_none();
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
        } else if ws_selected {
            cx.theme().ring
        } else {
            surfaces.sub
        };
        enum WorkspaceStatusEntry<'a> {
            Session(&'a Conversation, SessionStatus),
            Group(&'a crate::store::Group, SessionStatus),
        }
        let grouped: Vec<(WorkspaceStatusGroup, Vec<WorkspaceStatusEntry<'_>>)> = groups
            .into_iter()
            .map(|group_kind| {
                let mut items: Vec<WorkspaceStatusEntry<'_>> = self
                    .workspace_group_sessions(workspace, group_kind)
                    .into_iter()
                    .map(|(s, st)| WorkspaceStatusEntry::Session(s, st))
                    .collect();
                if self.connection.is_none() {
                    for g in &workspace.groups {
                        let g_selected = active_group == Some(g.id);
                        if let Some(st) = self.group_sidebar_status(workspace, g, g_selected)
                            && status_group(st) == Some(group_kind)
                        {
                            items.push(WorkspaceStatusEntry::Group(g, st));
                        }
                    }
                }
                (group_kind, items)
            })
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
        let searching = !query.trim().is_empty();
        let ws_collapsed = !searching && self.collapsed_workspaces.contains(&workspace.id);
        let show_threads =
            (searching || (ws_selected && !ws_collapsed)) && expanded_group.is_none();
        let has_visible_active_thread = ws_selected
            && show_threads
            && (active_group.is_some_and(|gid| {
                self.connection.is_none()
                    && workspace
                        .groups
                        .iter()
                        .any(|g| g.id == gid && (!searching || matches_query(&g.name, query)))
            }) || (selected
                && workspace.session().is_some_and(|s| {
                    !s.archived && s.is_regular() && (!searching || matches_query(&s.name, query))
                })));
        let ws_primary_selected = ws_selected && !has_visible_active_thread;
        let ws_name_weight = if ws_primary_selected {
            FontWeight::SEMIBOLD
        } else if ws_selected {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        };

        let row_button = ButtonCustomVariant::new(cx);
        let ws_name_label = truncated_label(
            SharedString::from(format!("workspace-label-{}", workspace.id)),
            workspace.name.clone(),
            window.rem_size() * 0.875,
            ws_name_weight,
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
        let ws_id_toggle = workspace.id.clone();
        let toggle_on_click = ws_selected && active_group.is_none() && self.form.is_none();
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
                    .text_color(if ws_selected {
                        cx.theme().foreground
                    } else {
                        surfaces.soft
                    })
                    .font_weight(ws_name_weight)
                    .child(Icon::new(icon).with_size(px(14.)).text_color(icon_color))
                    .child(ws_name_label),
            )
            .on_click(cx.listener(move |s, _, w, cx| {
                if cx.has_active_drag() {
                    return;
                }
                if toggle_on_click {
                    s.click(
                        Click::ToggleWorkspaceThreadsCollapse(ws_id_toggle.clone()),
                        w,
                        cx,
                    );
                } else {
                    s.click(
                        Click::Run(Command::SelectWorkspace(project_index, index)),
                        w,
                        cx,
                    );
                }
            }));

        let can_select = !self.is_processing() && (self.tx.is_some() || self.connection.is_some());
        let workspace_id = workspace.id.clone();
        let counters: Vec<_> = grouped
            .iter()
            .map(|(group, items)| {
                let count = items.len();
                let expanded = expanded_group == Some(*group);
                let (group_label, fg, bg) = group_meta(*group, surfaces, cx);
                let tip = if count == 1 {
                    let single_name = match &items[0] {
                        WorkspaceStatusEntry::Session(s, _) => s.name.as_str(),
                        WorkspaceStatusEntry::Group(g, _) => g.name.as_str(),
                    };
                    format!("{group_label} · {single_name}")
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
                    match &items[0] {
                        WorkspaceStatusEntry::Session(s, _) => {
                            Click::Run(Command::SelectSession(s.slug.clone()))
                        }
                        WorkspaceStatusEntry::Group(g, _) => {
                            Click::Run(Command::SelectGroup(Some(g.id)))
                        }
                    }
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
            for entry in items.iter() {
                match entry {
                    WorkspaceStatusEntry::Session(session, status) => {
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
                                .accessibility_label(format!(
                                    "{} · {}",
                                    session.name,
                                    status.label()
                                ))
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
                                    s.click(
                                        Click::Run(Command::SelectSession(slug.clone())),
                                        w,
                                        cx,
                                    );
                                })),
                        );
                    }
                    WorkspaceStatusEntry::Group(grp, status) => {
                        let gid = grp.id;
                        let item_label = truncated_label(
                            SharedString::from(format!("status-item-group-label-{gid}")),
                            grp.name.clone(),
                            status_item_font_size,
                            FontWeight::NORMAL,
                            window,
                            cx,
                        )
                        .flex_1();
                        list_rows.push(
                            Button::new(SharedString::from(format!("status-item-group-{gid}")))
                                .ghost()
                                .focus_ring(false)
                                .w_full()
                                .h(px(32.))
                                .px_2()
                                .rounded(px(8.))
                                .disabled(!can_select)
                                .when(can_select, |b| b.cursor_pointer())
                                .accessibility_label(format!("{} · {}", grp.name, status.label()))
                                .child(
                                    row()
                                        .w_full()
                                        .min_w_0()
                                        .gap_2()
                                        .text_xs()
                                        .text_color(surfaces.soft)
                                        .child(status_icon(*status, px(14.), cx))
                                        .child(item_label)
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1()
                                                .rounded(px(4.))
                                                .bg(surfaces.tint)
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(cx.theme().ring)
                                                .child(grp.members.len().to_string()),
                                        ),
                                )
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(Click::Run(Command::SelectGroup(Some(gid))), w, cx);
                                })),
                        );
                    }
                }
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
                    .group(SharedString::from(format!("ws-row-{}", workspace.id)))
                    .pr_1p5()
                    .gap(if dense { px(2.) } else { px(4.) })
                    .rounded(ITEM_RADIUS)
                    .border_1()
                    .border_color(if ws_primary_selected {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    })
                    .when(ws_primary_selected, |r| r.bg(surfaces.tint))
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
            .when(self.connection.is_none(), |r| {
                let weak_new = cx.weak_entity();
                let ws_id_new = workspace.id.clone();
                let ws_name_new = workspace.name.clone();
                r.child(
                    div()
                        .flex_shrink_0()
                        .opacity(0.)
                        .group_hover(
                            SharedString::from(format!("ws-row-{}", workspace.id)),
                            |s| s.opacity(1.),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "ws-quick-new-{}",
                                workspace.id
                            )))
                            .ghost()
                            .focus_ring(false)
                            .xsmall()
                            .size(px(22.))
                            .rounded(px(6.))
                            .icon(Asset::Plus)
                            .disabled(!can_select)
                            .tooltip(tf!(
                                "New chat or group in \"{ws_name_new}\"",
                                "在「{ws_name_new}」新建会话或群聊"
                            ))
                            .accessibility_label(tf!(
                                "New thread in {ws_name_new}",
                                "在 {ws_name_new} 新建线程"
                            ))
                            .dropdown_menu_with_anchor(
                                Anchor::TopRight,
                                move |mut menu, window, cx| {
                                    let w_s = weak_new.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(t("New session", "新建会话"))
                                            .icon(Asset::MessageSquare)
                                            .on_click(move |_, w, cx| {
                                                let _ = w_s.update(cx, |s, cx| {
                                                    s.click(
                                                        Click::NewSession(project_index, index),
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    );
                                    let w_g = weak_new.clone();
                                    let gid = ws_id_new.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(t("New group chat", "新建协作群聊"))
                                            .icon(group_chat_icon())
                                            .on_click(move |_, w, cx| {
                                                let _ = w_g.update(cx, |s, cx| {
                                                    s.click(
                                                        Click::NewGroupInWorkspace(gid.clone()),
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    );
                                    let bots: Vec<(Uuid, String)> = weak_new
                                        .read_with(cx, |s, _| {
                                            s.view
                                                .library
                                                .global_bots
                                                .iter()
                                                .map(|b| (b.id, b.name.clone()))
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    if !bots.is_empty() {
                                        let w_sub = weak_new.clone();
                                        let ws_id_sub = ws_id_new.clone();
                                        menu = menu.separator().submenu_with_icon(
                                            Some(Icon::new(Asset::Bot)),
                                            t("New session with Bot", "用 Bot 新建会话"),
                                            window,
                                            cx,
                                            move |mut sub, _, _| {
                                                for (bot_id, bot_name) in &bots {
                                                    let bot_id = *bot_id;
                                                    let w_b = w_sub.clone();
                                                    let ws_id_b = ws_id_sub.clone();
                                                    sub = sub.item(
                                                        PopupMenuItem::new(bot_name.clone())
                                                            .icon(Asset::Bot)
                                                            .on_click(move |_, w, cx| {
                                                                let _ = w_b.update(cx, |s, cx| {
                                                                    s.click(
                                                                        Click::StartBotInWorkspace(
                                                                            bot_id,
                                                                            ws_id_b.clone(),
                                                                        ),
                                                                        w,
                                                                        cx,
                                                                    );
                                                                });
                                                            }),
                                                    );
                                                }
                                                sub
                                            },
                                        );
                                    }
                                    menu
                                },
                            ),
                        ),
                )
            })
            .children(counters);

        let unified_threads = if show_threads {
            enum ThreadEntry<'a> {
                Group(&'a crate::store::Group),
                Session(&'a Conversation),
            }
            let active_session_slug = if selected {
                workspace.session().map(|s| s.slug.as_str())
            } else {
                None
            };
            let mut entries: Vec<(ThreadEntry<'_>, WorkspaceThreadMeta)> = Vec::new();
            if self.connection.is_none() {
                for (group_idx, group) in workspace.groups.iter().enumerate() {
                    if searching && !matches_query(&group.name, query) {
                        continue;
                    }
                    let gid = group.id;
                    let g_selected = active_group == Some(gid);
                    let g_status = self.group_sidebar_status(workspace, group, g_selected);
                    let activity = group
                        .members
                        .iter()
                        .filter_map(|m| {
                            self.chats
                                .unread_at(&m.slug)
                                .or_else(|| self.chats.last_activity_at(&m.slug))
                        })
                        .max();
                    entries.push((
                        ThreadEntry::Group(group),
                        WorkspaceThreadMeta {
                            is_pinned: self.ui_state.pinned_groups.contains(&gid),
                            is_legacy_closed: false,
                            attention_rank: thread_attention_rank(g_status),
                            activity,
                            order_rank: workspace.sessions.len() + group_idx,
                            is_active: g_selected,
                        },
                    ));
                }
            }
            for (session_idx, session) in workspace.sessions.iter().enumerate() {
                if session.archived || !session.is_regular() {
                    continue;
                }
                if searching && !matches_query(&session.name, query) {
                    continue;
                }
                let st = self.chats.session_status(session);
                let activity = self
                    .chats
                    .unread_at(&session.slug)
                    .or_else(|| self.chats.last_activity_at(&session.slug));
                entries.push((
                    ThreadEntry::Session(session),
                    WorkspaceThreadMeta {
                        is_pinned: self.ui_state.pinned_sessions.contains(&session.slug),
                        is_legacy_closed: session.closed,
                        attention_rank: thread_attention_rank(Some(st)),
                        activity,
                        order_rank: session_idx,
                        is_active: active_session_slug == Some(session.slug.as_str()),
                    },
                ));
            }
            let total_entries = entries.len();
            let expanded_more = self.expanded_workspace_threads.contains(&workspace.id);
            let metas: Vec<WorkspaceThreadMeta> = entries.iter().map(|(_, m)| *m).collect();
            let (visible_indices, hidden_count) = plan_workspace_threads(
                &metas,
                expanded_more,
                searching,
                WORKSPACE_THREADS_DEFAULT_LIMIT,
            );
            let mut items: Vec<AnyElement> = Vec::with_capacity(visible_indices.len() + 1);
            let thread_font = window.rem_size() * 0.78;
            let can_archive = !self.is_processing() && self.can_write();
            for entry_idx in visible_indices {
                let (entry, meta) = &entries[entry_idx];
                match entry {
                    ThreadEntry::Group(group) => {
                        let gid = group.id;
                        let g_selected = active_group == Some(gid);
                        let g_status = self.group_sidebar_status(workspace, group, g_selected);
                        let g_icon: AnyElement = if let Some(status) = g_status {
                            status_icon(status, px(13.), cx)
                        } else {
                            group_chat_icon()
                                .with_size(px(14.))
                                .text_color(if g_selected {
                                    surfaces.info
                                } else {
                                    surfaces.info.opacity(0.88)
                                })
                                .into_any_element()
                        };
                        let g_label = truncated_label(
                            SharedString::from(format!("ws-group-label-{gid}")),
                            group.name.clone(),
                            thread_font,
                            if g_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            },
                            window,
                            cx,
                        )
                        .flex_1()
                        .text_xs();
                        items.push(
                            div()
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |s, event, w, cx| {
                                        s.show_group_menu(gid, event, w, cx);
                                    }),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("ws-group-row-{gid}")))
                                        .ghost()
                                        .focus_ring(false)
                                        .w_full()
                                        .h(px(28.))
                                        .px_2()
                                        .rounded(px(8.))
                                        .border_1()
                                        .border_color(if g_selected {
                                            surfaces.accent_edge
                                        } else {
                                            transparent_black()
                                        })
                                        .when(g_selected, |b| b.bg(surfaces.tint))
                                        .disabled(!can_select)
                                        .when(can_select, |b| b.cursor_pointer())
                                        .child(
                                            row()
                                                .w_full()
                                                .min_w_0()
                                                .gap_1p5()
                                                .text_color(if g_selected {
                                                    cx.theme().foreground
                                                } else {
                                                    surfaces.soft
                                                })
                                                .when(g_selected, |r| {
                                                    r.font_weight(FontWeight::SEMIBOLD)
                                                })
                                                .child(
                                                    row()
                                                        .size(px(14.))
                                                        .flex_shrink_0()
                                                        .justify_center()
                                                        .child(g_icon),
                                                )
                                                .child(g_label)
                                                .when(meta.is_pinned, |r| {
                                                    r.child(
                                                        Icon::new(Asset::StarFill)
                                                            .with_size(px(10.))
                                                            .text_color(
                                                                surfaces.warning.opacity(0.85),
                                                            )
                                                            .flex_shrink_0(),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_1()
                                                        .rounded(px(4.))
                                                        .bg(surfaces.tint)
                                                        .text_size(px(10.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(cx.theme().ring)
                                                        .child(group.members.len().to_string()),
                                                ),
                                        )
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.run(Command::SelectGroup(Some(gid)), cx);
                                        })),
                                )
                                .into_any_element(),
                        );
                    }
                    ThreadEntry::Session(session) => {
                        let slug = session.slug.clone();
                        let s_selected = active_session_slug == Some(slug.as_str());
                        let st = self.chats.session_status(session);
                        let session_bot = session
                            .bot_id
                            .and_then(|id| self.view.library.global_bot(id));
                        let s_icon: AnyElement = if shows_session_status_icon(st) {
                            status_icon(st, px(13.), cx)
                        } else if let Some(bot) = session_bot {
                            super::bots::bot_pixel_avatar(bot.resolved_avatar(), px(14.), px(4.))
                                .into_any_element()
                        } else {
                            agent_icon(session.agent, cx)
                                .with_size(px(13.))
                                .into_any_element()
                        };
                        let s_label = truncated_label(
                            SharedString::from(format!("ws-thread-label-{slug}")),
                            session.name.clone(),
                            thread_font,
                            if s_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            },
                            window,
                            cx,
                        )
                        .flex_1()
                        .text_xs();
                        let grp_id = SharedString::from(format!("ws-thread-grp-{slug}"));
                        let archive_slug = slug.clone();
                        let row_hover_bg = surfaces.over.opacity(0.6);
                        let thread_button = ButtonCustomVariant::new(cx);
                        items.push(
                            row()
                                .group(grp_id.clone())
                                .w_full()
                                .min_w_0()
                                .h(px(28.))
                                .pr_1()
                                .gap_0p5()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(if s_selected {
                                    surfaces.accent_edge
                                } else {
                                    transparent_black()
                                })
                                .when(s_selected, |r| r.bg(surfaces.tint))
                                .when(!s_selected, |r| r.hover(move |s| s.bg(row_hover_bg)))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener({
                                        let slug = slug.clone();
                                        move |s, event, w, cx| {
                                            s.show_session_menu(&slug, event, w, cx)
                                        }
                                    }),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "ws-thread-row-{slug}"
                                    )))
                                    .custom(thread_button)
                                    .focus_ring(false)
                                    .h_full()
                                    .flex_1()
                                    .min_w_0()
                                    .w_auto()
                                    .pl_2()
                                    .pr_0p5()
                                    .rounded(px(8.))
                                    .disabled(!can_select)
                                    .when(can_select, |b| b.cursor_pointer())
                                    .child(
                                        row()
                                            .w_full()
                                            .min_w_0()
                                            .gap_1p5()
                                            .text_color(if s_selected {
                                                cx.theme().foreground
                                            } else if meta.is_legacy_closed {
                                                surfaces.sub
                                            } else {
                                                surfaces.soft
                                            })
                                            .when(s_selected, |r| {
                                                r.font_weight(FontWeight::SEMIBOLD)
                                            })
                                            .child(
                                                row()
                                                    .size(px(14.))
                                                    .flex_shrink_0()
                                                    .justify_center()
                                                    .child(s_icon),
                                            )
                                            .child(s_label),
                                    )
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Run(Command::SelectSession(slug.clone())),
                                            w,
                                            cx,
                                        );
                                    })),
                                )
                                .child(
                                    div()
                                        .relative()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(20.))
                                        .flex_shrink_0()
                                        .when(meta.is_pinned, |slot| {
                                            slot.child(
                                                div()
                                                    .when(can_archive, |d| {
                                                        d.group_hover(grp_id.clone(), |s| {
                                                            s.opacity(0.)
                                                        })
                                                    })
                                                    .child(
                                                        Icon::new(Asset::StarFill)
                                                            .with_size(px(10.))
                                                            .text_color(
                                                                surfaces.warning.opacity(0.85),
                                                            ),
                                                    ),
                                            )
                                        })
                                        .when(can_archive, |slot| {
                                            slot.child(
                                                div()
                                                    .absolute()
                                                    .inset_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .opacity(0.)
                                                    .group_hover(grp_id, |s| s.opacity(1.))
                                                    .child(
                                                        Button::new(SharedString::from(format!(
                                                            "ws-thread-archive-{archive_slug}"
                                                        )))
                                                        .ghost()
                                                        .focus_ring(false)
                                                        .xsmall()
                                                        .size(px(20.))
                                                        .rounded(px(5.))
                                                        .icon(
                                                            Icon::new(Asset::Archive)
                                                                .with_size(px(11.))
                                                                .text_color(surfaces.sub),
                                                        )
                                                        .tooltip(t("Archive session", "归档会话"))
                                                        .accessibility_label(t(
                                                            "Archive session",
                                                            "归档会话",
                                                        ))
                                                        .on_click(cx.listener(
                                                            move |s, _, w, cx| {
                                                                cx.stop_propagation();
                                                                s.click(
                                                                    Click::Run(Command::Archive(
                                                                        archive_slug.clone(),
                                                                        true,
                                                                    )),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                    ),
                                            )
                                        }),
                                )
                                .into_any_element(),
                        );
                    }
                }
            }
            if hidden_count > 0 {
                let ws_more = workspace.id.clone();
                items.push(
                    Button::new(SharedString::from(format!(
                        "ws-threads-more-{}",
                        workspace.id
                    )))
                    .ghost()
                    .focus_ring(false)
                    .w_full()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .gap_1p5()
                            .text_xs()
                            .text_color(surfaces.sub)
                            .child(Icon::new(IconName::ChevronDown).with_size(px(12.)))
                            .child(div().min_w_0().truncate().child(tf!(
                                "Show {hidden_count} more…",
                                "展开其余 {hidden_count} 条会话…"
                            ))),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.click(Click::ToggleWorkspaceThreadsMore(ws_more.clone()), w, cx);
                    }))
                    .into_any_element(),
                );
            } else if !searching && expanded_more && total_entries > WORKSPACE_THREADS_DEFAULT_LIMIT
            {
                let ws_less = workspace.id.clone();
                items.push(
                    Button::new(SharedString::from(format!(
                        "ws-threads-less-{}",
                        workspace.id
                    )))
                    .ghost()
                    .focus_ring(false)
                    .w_full()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .gap_1p5()
                            .text_xs()
                            .text_color(surfaces.sub)
                            .child(Icon::new(IconName::ChevronUp).with_size(px(12.)))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(t("Show less", "收起较早会话")),
                            ),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.click(Click::ToggleWorkspaceThreadsMore(ws_less.clone()), w, cx);
                    }))
                    .into_any_element(),
                );
            }
            (!items.is_empty()).then(|| {
                col()
                    .ml(px(16.))
                    .pl(px(9.))
                    .mt_0p5()
                    .mb_1()
                    .border_l_1()
                    .border_color(if ws_selected {
                        surfaces.accent_edge
                    } else {
                        surfaces.line.opacity(0.75)
                    })
                    .gap_0p5()
                    .children(items)
            })
        } else {
            None
        };
        let ws_content = col()
            .min_w_0()
            .child(ws_row)
            .children(status_list)
            .children(unified_threads);
        col()
            .min_w_0()
            .when(!is_last, |d| d.pb_1())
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
        if self.is_processing() || !self.can_write() {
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
        cx.stop_propagation();
        let weak = cx.weak_entity();
        // Project order can change while the menu is open.
        let path = project.dir.clone();
        let create = PopupMenuItem::new(t("New workspace", "新建工作区"))
            .icon(Asset::Plus)
            .on_click(move |_, w, cx| {
                let _ = weak.update(cx, |s, cx| {
                    if let Some(index) = s
                        .view
                        .library
                        .projects
                        .iter()
                        .position(|p| !p.scratch && p.dir == path)
                    {
                        s.click(Click::Form(Form::WorkArea(index)), w, cx);
                    }
                });
            });
        if self.connection.is_some() {
            self.show_menu_at(event.position, window, cx, |menu| menu.item(create));
            return;
        }
        let name = project.name();
        let memory_key = project.memory_key();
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
            .item(create)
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
        if self.is_processing() || !self.can_write() {
            return;
        }
        cx.stop_propagation();
        let weak = cx.weak_entity();
        let id = workspace_id.to_owned();
        let active_slug = self.view.library.session().map(|s| s.slug.as_str());
        let idle_slugs: Vec<String> = self
            .view
            .library
            .workspace_by_id(workspace_id)
            .map(|ws| {
                ws.sessions
                    .iter()
                    .filter(|s| {
                        !s.archived
                            && s.is_regular()
                            && active_slug != Some(s.slug.as_str())
                            && is_idle_session_status(self.chats.session_status(s))
                            && !self
                                .ui_state
                                .drafts
                                .get(&s.slug)
                                .is_some_and(|d| !d.trim().is_empty())
                    })
                    .map(|s| s.slug.clone())
                    .collect()
            })
            .unwrap_or_default();
        let weak_archive = weak.clone();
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
            .when(!idle_slugs.is_empty(), |menu| {
                menu.item(
                    PopupMenuItem::new(t("Archive idle sessions", "归档空闲会话"))
                        .icon(Asset::Archive)
                        .on_click(move |_, window, cx| {
                            let slugs = idle_slugs.clone();
                            let _ = weak_archive.update(cx, |s, cx| {
                                s.click(
                                    Click::Run(Command::ArchiveSessions(slugs, true)),
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
            })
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

    fn new_session_button(
        &self,
        workspace: &str,
        action: Click,
        button: Button,
        cx: &Context<Self>,
    ) -> AnyElement {
        let button = button.disabled(self.is_processing() || !self.can_write());
        let Some(connection) = &self.connection else {
            return button
                .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
                .into_any_element();
        };
        let id = workspace.to_owned();
        match connection.providers.as_slice() {
            [] => button
                .disabled(true)
                .tooltip(t("No available agents", "暂无可用智能体"))
                .into_any_element(),
            [provider] => {
                let agent = Agent::from(*provider);
                button
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.create_connected_session(&id, agent, w, cx);
                    }))
                    .into_any_element()
            }
            _ => {
                let providers = connection.providers.clone();
                let weak = cx.weak_entity();
                button
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, cx| {
                        for &provider in &providers {
                            let agent = Agent::from(provider);
                            let weak = weak.clone();
                            let id = id.clone();
                            menu = menu.item(
                                PopupMenuItem::new(agent.name())
                                    .icon(agent_icon(agent, cx))
                                    .on_click(move |_, w, cx| {
                                        let _ = weak.update(cx, |s, cx| {
                                            s.create_connected_session(&id, agent, w, cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element()
            }
        }
    }

    fn session_info_button(&self, session: &Conversation, cx: &Context<Self>) -> AnyElement {
        if self.connection.is_none() {
            return self.session_details_button(session, cx).into_any_element();
        }
        let label = t("Search history", "搜索历史");
        Button::new("search-history")
            .ghost()
            .small()
            .size(px(30.))
            .flex_shrink_0()
            .rounded(px(8.))
            .icon(Asset::Search)
            .accessibility_label(label)
            .tooltip(label)
            .on_click(cx.listener(|s, _, w, cx| s.open_chat_search(w, cx)))
            .into_any_element()
    }

    fn other_workspace_thread_status(
        &self,
        workspace: &WorkArea,
        active_slug: Option<&str>,
        active_group: Option<Uuid>,
    ) -> Option<WorkspaceStatusGroup> {
        let mut best = None;
        for session in &workspace.sessions {
            if session.archived || !session.is_regular() {
                continue;
            }
            if active_group.is_none() && active_slug == Some(session.slug.as_str()) {
                continue;
            }
            best = merge_status_group(best, status_group(self.chats.session_status(session)));
            if best == Some(WorkspaceStatusGroup::Pending) {
                return best;
            }
        }
        if self.connection.is_none() {
            for group in &workspace.groups {
                if active_group == Some(group.id) {
                    continue;
                }
                if let Some(st) = self.group_sidebar_status(workspace, group, false) {
                    best = merge_status_group(best, status_group(st));
                    if best == Some(WorkspaceStatusGroup::Pending) {
                        return best;
                    }
                }
            }
        }
        best
    }

    fn focus_switcher_popover(
        &self,
        trigger: Button,
        workspace_id: String,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Popover {
        let popover_bg = cx.theme().popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let weak = cx.weak_entity();
        Popover::new("focus-thread-switcher")
            .anchor(Anchor::TopLeft)
            .offset(px(6.))
            .p_0()
            .w(px(348.))
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow)
            .trigger(trigger)
            .content(move |_, window, cx| {
                let popover = cx.weak_entity();
                if let Some(entity) = weak.upgrade() {
                    let max_body_h =
                        (f32::from(window.viewport_size().height) - 180.).clamp(160., 400.);
                    entity.update(cx, |s, cx| {
                        s.focus_thread_switcher_panel(
                            &workspace_id,
                            weak.clone(),
                            popover,
                            max_body_h,
                            window,
                            cx,
                        )
                    })
                } else {
                    div()
                }
            })
    }

    fn focus_thread_switcher_panel(
        &self,
        workspace_id: &str,
        weak: WeakEntity<Self>,
        popover: WeakEntity<PopoverState>,
        max_body_h: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let theme = cx.theme().clone();
        let Some((project_idx, ws_idx)) = self.view.library.workspace_index(workspace_id) else {
            return col().w_full().py_6().items_center().child(
                div()
                    .text_xs()
                    .text_color(surfaces.sub)
                    .child(t("Workspace unavailable", "工作区不可用")),
            );
        };
        let project = &self.view.library.projects[project_idx];
        let workspace = &project.workspaces[ws_idx];
        let space_name = if project.scratch {
            t("Chat", "对话").to_owned()
        } else {
            workspace.name.clone()
        };
        let active_group = self.view.library.active_group();
        let active_slug = active_group
            .is_none()
            .then(|| workspace.session().map(|s| s.slug.as_str()))
            .flatten();
        let can_select = !self.is_processing() && (self.tx.is_some() || self.connection.is_some());
        let can_archive = !self.is_processing() && self.can_write();

        enum SwitcherEntry<'a> {
            Group(&'a crate::store::Group),
            Session(&'a Conversation),
        }
        let mut entries: Vec<(SwitcherEntry<'_>, WorkspaceThreadMeta)> = Vec::new();
        if self.connection.is_none() {
            for (group_idx, group) in workspace.groups.iter().enumerate() {
                let g_selected = active_group == Some(group.id);
                let g_status = self.group_sidebar_status(workspace, group, g_selected);
                let activity = group
                    .members
                    .iter()
                    .filter_map(|m| {
                        self.chats
                            .unread_at(&m.slug)
                            .or_else(|| self.chats.last_activity_at(&m.slug))
                    })
                    .max();
                entries.push((
                    SwitcherEntry::Group(group),
                    WorkspaceThreadMeta {
                        is_pinned: self.ui_state.pinned_groups.contains(&group.id),
                        is_legacy_closed: false,
                        attention_rank: thread_attention_rank(g_status),
                        activity,
                        order_rank: workspace.sessions.len() + group_idx,
                        is_active: g_selected,
                    },
                ));
            }
        }
        for (session_idx, session) in workspace.sessions.iter().enumerate() {
            if session.archived || !session.is_regular() {
                continue;
            }
            let st = self.chats.session_status(session);
            let activity = self
                .chats
                .unread_at(&session.slug)
                .or_else(|| self.chats.last_activity_at(&session.slug));
            entries.push((
                SwitcherEntry::Session(session),
                WorkspaceThreadMeta {
                    is_pinned: self.ui_state.pinned_sessions.contains(&session.slug),
                    is_legacy_closed: session.closed,
                    attention_rank: thread_attention_rank(Some(st)),
                    activity,
                    order_rank: session_idx,
                    is_active: active_slug == Some(session.slug.as_str()),
                },
            ));
        }
        let metas: Vec<WorkspaceThreadMeta> = entries.iter().map(|(_, m)| *m).collect();
        let (ordered, _) = plan_workspace_threads(&metas, true, false, 0);

        let pop_new = popover.clone();
        let weak_new = weak.clone();
        let ws_id_new = workspace.id.clone();
        let header_new: AnyElement = if self.connection.is_some() {
            self.new_session_button(
                &workspace.id,
                Click::NewSession(project_idx, ws_idx),
                Button::new("focus-switcher-new")
                    .ghost()
                    .xsmall()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(7.))
                    .icon(Asset::Plus)
                    .label(t("New", "新建"))
                    .accessibility_label(t("New session", "新建会话")),
                cx,
            )
        } else {
            Button::new("focus-switcher-new")
                .ghost()
                .xsmall()
                .h(px(26.))
                .px_2()
                .rounded(px(7.))
                .icon(Asset::Plus)
                .label(t("New", "新建"))
                .disabled(!can_archive)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    let w_s = weak_new.clone();
                    let p_s = pop_new.clone();
                    let w_g = weak_new.clone();
                    let p_g = pop_new.clone();
                    let gid = ws_id_new.clone();
                    menu.item(
                        PopupMenuItem::new(t("New session", "新建会话"))
                            .icon(Asset::MessageSquare)
                            .on_click(move |_, w, cx| {
                                let _ = p_s.update(cx, |st, cx| st.dismiss(w, cx));
                                let _ = w_s.update(cx, |s, cx| {
                                    s.click(Click::NewSession(project_idx, ws_idx), w, cx);
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(t("New group chat", "新建协作群聊"))
                            .icon(group_chat_icon())
                            .on_click(move |_, w, cx| {
                                let _ = p_g.update(cx, |st, cx| st.dismiss(w, cx));
                                let _ = w_g.update(cx, |s, cx| {
                                    s.click(Click::NewGroupInWorkspace(gid.clone()), w, cx);
                                });
                            }),
                    )
                })
                .into_any_element()
        };

        let header = row()
            .w_full()
            .px_3()
            .py_2()
            .justify_between()
            .gap_2()
            .child(
                row()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        Icon::new(if project.scratch {
                            Asset::MessageSquare
                        } else if workspace.worktree.is_some() {
                            Asset::GitBranch
                        } else {
                            Asset::Layers
                        })
                        .with_size(px(14.))
                        .text_color(theme.ring)
                        .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(space_name),
                    ),
            )
            .child(header_new);

        let row_font = window.rem_size() * 0.8125;
        let mut rows: Vec<AnyElement> = Vec::with_capacity(ordered.len());
        for entry_idx in ordered {
            let (entry, meta) = &entries[entry_idx];
            match entry {
                SwitcherEntry::Group(grp) => {
                    let gid = grp.id;
                    let selected = active_group == Some(gid);
                    let status = self.group_sidebar_status(workspace, grp, selected);
                    let icon: AnyElement = if let Some(st) = status {
                        status_icon(st, px(14.), cx)
                    } else {
                        group_chat_icon()
                            .with_size(px(14.))
                            .text_color(if selected {
                                surfaces.info
                            } else {
                                surfaces.info.opacity(0.88)
                            })
                            .into_any_element()
                    };
                    let label = truncated_label(
                        SharedString::from(format!("switcher-group-label-{gid}")),
                        grp.name.clone(),
                        row_font,
                        if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        },
                        window,
                        cx,
                    )
                    .flex_1();
                    let pop_click = popover.clone();
                    let weak_click = weak.clone();
                    rows.push(
                        Button::new(SharedString::from(format!("switcher-group-{gid}")))
                            .ghost()
                            .focus_ring(false)
                            .w_full()
                            .h(px(32.))
                            .px_2()
                            .rounded(px(8.))
                            .when(selected, |b| b.bg(surfaces.tint))
                            .disabled(!can_select)
                            .when(can_select, |b| b.cursor_pointer())
                            .child(
                                row()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .text_color(if selected {
                                        theme.foreground
                                    } else {
                                        surfaces.soft
                                    })
                                    .child(
                                        row()
                                            .size(px(15.))
                                            .flex_shrink_0()
                                            .justify_center()
                                            .child(icon),
                                    )
                                    .child(label)
                                    .when(meta.is_pinned, |r| {
                                        r.child(
                                            Icon::new(Asset::StarFill)
                                                .with_size(px(11.))
                                                .text_color(surfaces.warning.opacity(0.85))
                                                .flex_shrink_0(),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1()
                                            .rounded(px(4.))
                                            .bg(surfaces.tint)
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ring)
                                            .child(grp.members.len().to_string()),
                                    ),
                            )
                            .on_click(move |_, w, cx| {
                                let _ = pop_click.update(cx, |st, cx| st.dismiss(w, cx));
                                let _ = weak_click.update(cx, |s, cx| {
                                    s.run(Command::SelectGroup(Some(gid)), cx);
                                });
                            })
                            .into_any_element(),
                    );
                }
                SwitcherEntry::Session(session) => {
                    let slug = session.slug.clone();
                    let selected = active_slug == Some(slug.as_str());
                    let st = self.chats.session_status(session);
                    let session_bot = session
                        .bot_id
                        .and_then(|id| self.view.library.global_bot(id));
                    let icon: AnyElement = if shows_session_status_icon(st) {
                        status_icon(st, px(14.), cx)
                    } else if let Some(bot) = session_bot {
                        super::bots::bot_pixel_avatar(bot.resolved_avatar(), px(14.), px(4.))
                            .into_any_element()
                    } else {
                        agent_icon(session.agent, cx)
                            .with_size(px(14.))
                            .into_any_element()
                    };
                    let time = meta.activity.map(format_short_time);
                    let label = truncated_label(
                        SharedString::from(format!("switcher-session-label-{slug}")),
                        session.name.clone(),
                        row_font,
                        if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        },
                        window,
                        cx,
                    )
                    .flex_1();
                    let grp_id = SharedString::from(format!("switcher-row-{slug}"));
                    let pop_click = popover.clone();
                    let weak_click = weak.clone();
                    let click_slug = slug.clone();
                    let weak_arch = weak.clone();
                    let arch_slug = slug.clone();
                    let is_pinned = meta.is_pinned;
                    let row_hover_bg = surfaces.over.opacity(0.6);
                    let row_button = ButtonCustomVariant::new(cx);
                    rows.push(
                        row()
                            .group(grp_id.clone())
                            .w_full()
                            .min_w_0()
                            .h(px(32.))
                            .pr_1p5()
                            .gap_0p5()
                            .rounded(px(8.))
                            .when(selected, |r| r.bg(surfaces.tint))
                            .when(!selected, |r| r.hover(move |s| s.bg(row_hover_bg)))
                            .child(
                                Button::new(SharedString::from(format!("switcher-session-{slug}")))
                                    .custom(row_button)
                                    .focus_ring(false)
                                    .h_full()
                                    .flex_1()
                                    .min_w_0()
                                    .w_auto()
                                    .pl_2()
                                    .pr_1()
                                    .rounded(px(8.))
                                    .disabled(!can_select)
                                    .when(can_select, |b| b.cursor_pointer())
                                    .child(
                                        row()
                                            .w_full()
                                            .min_w_0()
                                            .gap_2()
                                            .text_color(if selected {
                                                theme.foreground
                                            } else if meta.is_legacy_closed {
                                                surfaces.sub
                                            } else {
                                                surfaces.soft
                                            })
                                            .child(
                                                row()
                                                    .size(px(15.))
                                                    .flex_shrink_0()
                                                    .justify_center()
                                                    .child(icon),
                                            )
                                            .child(label)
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
                                    .on_click(move |_, w, cx| {
                                        let _ = pop_click.update(cx, |st, cx| st.dismiss(w, cx));
                                        let _ = weak_click.update(cx, |s, cx| {
                                            s.click(
                                                Click::Run(Command::SelectSession(
                                                    click_slug.clone(),
                                                )),
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .child(
                                div()
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(20.))
                                    .flex_shrink_0()
                                    .when(is_pinned, |slot| {
                                        slot.child(
                                            div()
                                                .when(can_archive, |d| {
                                                    d.group_hover(grp_id.clone(), |s| s.opacity(0.))
                                                })
                                                .child(
                                                    Icon::new(Asset::StarFill)
                                                        .with_size(px(11.))
                                                        .text_color(surfaces.warning.opacity(0.85)),
                                                ),
                                        )
                                    })
                                    .when(can_archive, |slot| {
                                        slot.child(
                                            div()
                                                .absolute()
                                                .inset_0()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .opacity(0.)
                                                .group_hover(grp_id, |s| s.opacity(1.))
                                                .child(
                                                    Button::new(SharedString::from(format!(
                                                        "switcher-archive-{arch_slug}"
                                                    )))
                                                    .ghost()
                                                    .focus_ring(false)
                                                    .xsmall()
                                                    .size(px(20.))
                                                    .rounded(px(5.))
                                                    .icon(
                                                        Icon::new(Asset::Archive)
                                                            .with_size(px(12.))
                                                            .text_color(surfaces.sub),
                                                    )
                                                    .tooltip(t("Archive session", "归档会话"))
                                                    .accessibility_label(t(
                                                        "Archive session",
                                                        "归档会话",
                                                    ))
                                                    .on_click(move |_, w, cx| {
                                                        cx.stop_propagation();
                                                        let _ = weak_arch.update(cx, |s, cx| {
                                                            s.click(
                                                                Click::Run(Command::Archive(
                                                                    arch_slug.clone(),
                                                                    true,
                                                                )),
                                                                w,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                                ),
                                        )
                                    }),
                            )
                            .into_any_element(),
                    );
                }
            }
        }

        let body = if rows.is_empty() {
            div().px_3().py_4().child(hint(
                t(
                    "No active sessions in this workspace",
                    "当前工作区暂无活跃会话",
                ),
                cx,
            ))
        } else {
            col().p_1p5().gap_0p5().children(rows)
        };

        col()
            .w_full()
            .child(header)
            .child(div().h(px(1.)).bg(surfaces.line))
            .child(
                scroll_edges::VerticalScroll::new(
                    col().id("focus-thread-switcher-scroll").child(body),
                )
                .max_h(px(max_body_h))
                .scrollbar(),
            )
    }

    pub(super) fn center_header(
        &self,
        center_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let focus_mode = !self.left_sidebar_open;
        let connected = self.connection.is_some();
        let writable = self.can_write();
        let busy = self.is_processing() || self.form.is_some() || self.connected_chat_busy(cx);
        let active_session = acp_chat::task(&self.view);
        let in_scheduled = self.view.library.selected_scheduled().is_some();
        let project_ws = (!in_scheduled && active_session.is_none_or(|s| !s.is_scheduled()))
            .then(|| {
                self.view.library.project().and_then(|p| {
                    let p_idx = self.view.library.selected?;
                    let ws_idx = p.selected?;
                    let ws = p.workspaces.get(ws_idx)?;
                    Some((p_idx, ws_idx, p.scratch, ws))
                })
            })
            .flatten();
        let can_switch_in_focus = focus_mode && project_ws.is_some();
        let active_group = self
            .view
            .library
            .active_group()
            .and_then(|id| self.view.library.group(id))
            .map(|(_, g)| g);
        let status_dot = |group_status: WorkspaceStatusGroup| {
            let color = match group_status {
                WorkspaceStatusGroup::Pending => surfaces.warning,
                WorkspaceStatusGroup::Running => cx.theme().ring,
                WorkspaceStatusGroup::Unread => surfaces.positive_badge_fg,
            };
            div().size(px(7.)).flex_shrink_0().rounded_full().bg(color)
        };

        let container = row()
            .h(STRIP_HEIGHT)
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px_3p5()
            .gap_2()
            .border_b_1()
            .border_color(surfaces.line);

        if let Some(group) = active_group {
            let gid = group.id;
            let running = group
                .members
                .iter()
                .any(|m| self.groups.pending(gid, &m.slug).is_some());
            let host = group
                .members
                .iter()
                .find(|m| Some(&m.slug) == group.host.as_ref());
            let mode = host.map_or_else(
                || t("All members", "默认全员").to_owned(),
                |m| tf!("Host · {}", "主持人 · {}", m.name),
            );
            let bot_ids: Vec<Uuid> = group
                .members
                .iter()
                .filter_map(|m| {
                    self.view
                        .library
                        .sessions()
                        .find(|s| s.slug == m.slug)
                        .and_then(|s| s.bot_id)
                })
                .collect();
            let g_status =
                project_ws.and_then(|(_, _, _, ws)| self.group_sidebar_status(ws, group, true));
            let g_icon: AnyElement = if let Some(st) = g_status {
                status_icon(st, px(15.), cx)
            } else {
                group_chat_icon()
                    .with_size(px(15.))
                    .text_color(surfaces.info)
                    .flex_shrink_0()
                    .into_any_element()
            };
            let title_tip = group.name.clone();
            let other_status = project_ws
                .and_then(|(_, _, _, ws)| self.other_workspace_thread_status(ws, None, Some(gid)));
            let title_btn = Button::new("group-header-title")
                .ghost()
                .focus_ring(false)
                .h(px(30.))
                .px_2()
                .min_w_0()
                .max_w_full()
                .flex_shrink(1.)
                .rounded(px(8.))
                .cursor_pointer()
                .tooltip(title_tip)
                .child(
                    row()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(surfaces.tab_active_fg)
                        .child(g_icon)
                        .child(div().min_w_0().truncate().child(group.name.clone()))
                        .when_some(other_status.filter(|_| can_switch_in_focus), |r, st| {
                            r.child(status_dot(st))
                        })
                        .when(can_switch_in_focus, |r| {
                            r.child(
                                Icon::new(IconName::ChevronDown)
                                    .with_size(px(13.))
                                    .text_color(surfaces.sub)
                                    .flex_shrink_0(),
                            )
                        }),
                );
            let title_el: AnyElement =
                if let Some((_, _, _, ws)) = project_ws.filter(|_| focus_mode) {
                    let ws_id = ws.id.clone();
                    div()
                        .min_w_0()
                        .flex_shrink(1.)
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |s, event, w, cx| {
                                s.show_group_menu(gid, event, w, cx);
                            }),
                        )
                        .child(self.focus_switcher_popover(title_btn, ws_id, &surfaces, cx))
                        .into_any_element()
                } else {
                    title_btn
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |s, event, w, cx| {
                                s.show_group_menu(gid, event, w, cx);
                            }),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(Click::Form(Form::GroupEditor(Some(gid))), w, cx);
                        }))
                        .into_any_element()
                };
            let mode_pill = (center_width >= 440.).then(|| {
                div()
                    .flex_shrink_0()
                    .h(px(22.))
                    .px_2()
                    .rounded_full()
                    .bg(surfaces.over.opacity(0.75))
                    .border_1()
                    .border_color(surfaces.line)
                    .flex()
                    .items_center()
                    .text_xs()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(surfaces.sub)
                    .child(mode)
            });
            return container
                .child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(title_el)
                        .children(mode_pill),
                )
                .child(
                    row()
                        .flex_shrink_0()
                        .gap_1()
                        .items_center()
                        .children(self.active_memory_pill(
                            "group-memory-pill",
                            bot_ids,
                            &surfaces,
                            cx,
                        ))
                        .when(running, |d| d.child(self.group_stop_button(gid, None, cx)))
                        .when_some(project_ws.filter(|_| focus_mode), |d, (p, w, _, ws)| {
                            d.child(
                                self.new_session_button(
                                    &ws.id,
                                    Click::NewSession(p, w),
                                    Button::new("new-session")
                                        .ghost()
                                        .small()
                                        .size(px(30.))
                                        .flex_shrink_0()
                                        .rounded(px(8.))
                                        .icon(Asset::Plus)
                                        .accessibility_label(t(
                                            "New session (Ctrl+N)",
                                            "新建会话（Ctrl+N）",
                                        ))
                                        .tooltip(t("New session (Ctrl+N)", "新建会话（Ctrl+N）")),
                                    cx,
                                ),
                            )
                        })
                        .when_some(
                            project_ws.filter(|(_, _, scratch, _)| !*scratch && !connected),
                            |d, (p, _, _, ws)| {
                                d.child(self.workspace_scripts_button(p, &ws.id, &surfaces, cx))
                            },
                        )
                        .child(
                            self.toolbar_button(
                                "edit-group",
                                t("Edit group", "编辑群聊"),
                                Asset::Settings,
                                Click::Form(Form::GroupEditor(Some(gid))),
                                cx,
                            )
                            .small()
                            .size(px(30.))
                            .rounded(px(8.)),
                        ),
                );
        }

        if let Some(session) = active_session {
            let slug = session.slug.clone();
            let menu_slug = slug.clone();
            let rename_slug = slug.clone();
            let rename_name = session.name.clone();
            let status = self.chats.session_status(session);
            let show_status = shows_session_status_icon(status);
            let session_bot = session
                .bot_id
                .and_then(|id| self.view.library.global_bot(id));
            let icon: AnyElement = if show_status {
                status_icon(status, px(15.), cx)
            } else if let Some(bot) = session_bot {
                super::bots::bot_pixel_avatar(bot.resolved_avatar(), px(16.), px(4.5))
                    .into_any_element()
            } else {
                agent_icon(session.agent, cx)
                    .with_size(px(15.))
                    .flex_shrink_0()
                    .into_any_element()
            };
            let landing = self.is_chat_landing(session);
            let regular_local = !connected && !session.is_scheduled() && !session.is_group_member();
            let can_rename = regular_local && writable && !self.is_processing();
            let title_tip = if !can_switch_in_focus && can_rename {
                tf!("{} · Click to rename", "{} · 点击重命名", session.name)
            } else {
                session.name.clone()
            };
            let other_status = project_ws.and_then(|(_, _, _, ws)| {
                self.other_workspace_thread_status(ws, Some(&slug), None)
            });
            let title_inner = row()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(surfaces.tab_active_fg)
                .child(icon)
                .child(div().min_w_0().truncate().child(session.name.clone()))
                .when_some(other_status.filter(|_| can_switch_in_focus), |r, st| {
                    r.child(status_dot(st))
                })
                .when(can_switch_in_focus, |r| {
                    r.child(
                        Icon::new(IconName::ChevronDown)
                            .with_size(px(13.))
                            .text_color(surfaces.sub)
                            .flex_shrink_0(),
                    )
                });
            let title_el: AnyElement =
                if let Some((_, _, _, ws)) = project_ws.filter(|_| focus_mode) {
                    let ws_id = ws.id.clone();
                    let trigger = Button::new("standalone-session-title")
                        .ghost()
                        .focus_ring(false)
                        .h(px(30.))
                        .px_2()
                        .min_w_0()
                        .max_w_full()
                        .flex_shrink(1.)
                        .rounded(px(8.))
                        .cursor_pointer()
                        .tooltip(title_tip)
                        .child(title_inner);
                    div()
                        .min_w_0()
                        .flex_shrink(1.)
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |s, event, w, cx| {
                                s.show_session_menu(&menu_slug, event, w, cx);
                            }),
                        )
                        .child(self.focus_switcher_popover(trigger, ws_id, &surfaces, cx))
                        .into_any_element()
                } else if can_rename {
                    Button::new("standalone-session-title")
                        .ghost()
                        .focus_ring(false)
                        .h(px(30.))
                        .px_2()
                        .min_w_0()
                        .max_w_full()
                        .flex_shrink(1.)
                        .rounded(px(8.))
                        .cursor_pointer()
                        .tooltip(title_tip)
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |s, event, w, cx| {
                                s.show_session_menu(&menu_slug, event, w, cx);
                            }),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(
                                Click::Form(Form::RenameSession(
                                    rename_slug.clone(),
                                    rename_name.clone(),
                                )),
                                w,
                                cx,
                            );
                        }))
                        .child(title_inner)
                        .into_any_element()
                } else {
                    div()
                        .id("standalone-session-title")
                        .min_w_0()
                        .flex_shrink(1.)
                        .px_1()
                        .tooltip(move |w, cx| Tooltip::new(title_tip.clone()).build(w, cx))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |s, event, w, cx| {
                                s.show_session_menu(&menu_slug, event, w, cx);
                            }),
                        )
                        .child(title_inner)
                        .into_any_element()
                };

            let show_meta = !landing && regular_local;
            let active_bot = session
                .bot_id
                .and_then(|id| self.view.library.global_bot(id));
            let mut bot_ids = Vec::new();
            if let Some(bot) = active_bot {
                bot_ids.push(bot.id);
            }
            let side_count = if show_meta {
                self.view.library.workspace().map_or(0, |ws| {
                    ws.sessions
                        .iter()
                        .filter(|s| {
                            !s.archived
                                && s.side_chat
                                && s.helper_for.as_deref() == Some(session.slug.as_str())
                        })
                        .count()
                })
            } else {
                0
            };
            let slug_upgrade = session.slug.clone();
            let _ = window;
            return container
                .child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(title_el)
                        .when_some(
                            active_bot.filter(|_| show_meta && center_width >= 460.),
                            |r, bot| {
                                r.child(
                                    row()
                                        .flex_shrink_0()
                                        .h(px(24.))
                                        .px_2()
                                        .gap_1p5()
                                        .items_center()
                                        .rounded_full()
                                        .bg(surfaces.over.opacity(0.6))
                                        .border_1()
                                        .border_color(surfaces.line)
                                        .text_xs()
                                        .text_color(surfaces.soft)
                                        .child(super::bots::bot_pixel_avatar(
                                            bot.resolved_avatar(),
                                            px(14.),
                                            px(4.),
                                        ))
                                        .child(bot.name.clone()),
                                )
                            },
                        )
                        .when(show_meta && center_width >= 360., |r| {
                            r.child(
                                Button::new("chat-invite-members")
                                    .ghost()
                                    .xsmall()
                                    .flex_shrink_0()
                                    .h(px(24.))
                                    .px_2()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(surfaces.accent_edge.opacity(0.75))
                                    .bg(surfaces.tint.opacity(0.65))
                                    .icon(
                                        Icon::new(Asset::UserPlus)
                                            .with_size(px(12.))
                                            .text_color(cx.theme().ring),
                                    )
                                    .label(t("Invite", "拉入成员"))
                                    .tooltip(t(
                                        "Invite Bots or agents and carry recent context into a group chat",
                                        "拉入 Bot 或原生智能体，保留上下文升级为多人协作",
                                    ))
                                    .disabled(busy)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.begin_upgrade_session_to_group(
                                            &slug_upgrade,
                                            None,
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .when(show_meta && side_count > 0 && center_width >= 520., |r| {
                            r.child(
                                Button::new("chat-open-consult-traces")
                                    .ghost()
                                    .xsmall()
                                    .flex_shrink_0()
                                    .h(px(24.))
                                    .px_2()
                                    .rounded_full()
                                    .icon(
                                        Icon::new(Asset::Network)
                                            .with_size(px(12.))
                                            .text_color(surfaces.sub),
                                    )
                                    .label(tf!("{side_count} traces", "{side_count} 条协作"))
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.open_collaboration(
                                            side_chat::CollaborationView::Current,
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        }),
                )
                .child(
                    row()
                        .flex_shrink_0()
                        .gap_1()
                        .items_center()
                        .when(show_meta, |d| {
                            d.children(self.active_memory_pill(
                                "chat-memory-pill",
                                bot_ids,
                                &surfaces,
                                cx,
                            ))
                        })
                        .when_some(project_ws.filter(|_| focus_mode), |d, (p, w, _, ws)| {
                            d.child(self.new_session_button(
                                &ws.id,
                                Click::NewSession(p, w),
                                Button::new("new-session")
                                    .ghost()
                                    .small()
                                    .size(px(30.))
                                    .flex_shrink_0()
                                    .rounded(px(8.))
                                    .icon(Asset::Plus)
                                    .accessibility_label(t(
                                        "New session (Ctrl+N)",
                                        "新建会话（Ctrl+N）",
                                    ))
                                    .tooltip(t("New session (Ctrl+N)", "新建会话（Ctrl+N）")),
                                cx,
                            ))
                        })
                        .when_some(
                            project_ws.filter(|(_, _, scratch, _)| !*scratch && !connected),
                            |d, (p, _, _, ws)| {
                                d.child(self.workspace_scripts_button(p, &ws.id, &surfaces, cx))
                            },
                        )
                        .child(self.session_info_button(session, cx)),
                );
        }

        // State C: Empty project workspace.
        let Some((p_idx, ws_idx, _, ws)) = project_ws else {
            return container;
        };
        let has_threads = (self.connection.is_none() && !ws.groups.is_empty())
            || ws.sessions.iter().any(|s| !s.archived && s.is_regular());
        let ws_icon = if ws.worktree.is_some() {
            Asset::GitBranch
        } else {
            Asset::Layers
        };
        let other_status = self.other_workspace_thread_status(ws, None, None);
        let ws_title_inner = row()
            .min_w_0()
            .gap_1p5()
            .items_center()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .text_color(surfaces.soft)
            .child(
                Icon::new(ws_icon)
                    .with_size(px(15.))
                    .text_color(surfaces.sub),
            )
            .child(div().min_w_0().truncate().child(ws.name.clone()))
            .when_some(other_status.filter(|_| focus_mode), |r, st| {
                r.child(status_dot(st))
            })
            .when(focus_mode && has_threads, |r| {
                r.child(
                    Icon::new(IconName::ChevronDown)
                        .with_size(px(13.))
                        .text_color(surfaces.sub)
                        .flex_shrink_0(),
                )
            });
        let ws_title_el: AnyElement = if focus_mode && has_threads {
            let trigger = Button::new("empty-ws-switcher-trigger")
                .ghost()
                .focus_ring(false)
                .h(px(30.))
                .px_2()
                .min_w_0()
                .max_w_full()
                .flex_shrink(1.)
                .rounded(px(8.))
                .cursor_pointer()
                .child(ws_title_inner);
            self.focus_switcher_popover(trigger, ws.id.clone(), &surfaces, cx)
                .into_any_element()
        } else {
            ws_title_inner.into_any_element()
        };
        container
            .child(row().flex_1().min_w_0().items_center().child(ws_title_el))
            .child(
                row()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .child(
                        self.new_session_button(
                            &ws.id,
                            Click::NewSession(p_idx, ws_idx),
                            Button::new("new-session")
                                .ghost()
                                .small()
                                .size(px(30.))
                                .flex_shrink_0()
                                .rounded(px(8.))
                                .icon(Asset::Plus)
                                .accessibility_label(t(
                                    "New session (Ctrl+N)",
                                    "新建会话（Ctrl+N）",
                                ))
                                .tooltip(t("New session (Ctrl+N)", "新建会话（Ctrl+N）")),
                            cx,
                        ),
                    )
                    .when(!connected, |d| {
                        d.child(self.workspace_scripts_button(p_idx, &ws.id, &surfaces, cx))
                    }),
            )
    }

    pub(super) fn confirm_delete_sessions(
        &mut self,
        slugs: Vec<String>,
        title: String,
        detail: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if slugs.is_empty() || self.is_processing() || !self.can_write() {
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(&detail),
            &[t("Cancel", "取消"), t("Delete", "确认删除")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update_in(cx, |s, w, cx| {
                    let delete = if slugs.len() == 1 {
                        Command::Delete(slugs[0].clone())
                    } else {
                        Command::DeleteSessions(slugs)
                    };
                    s.click(Click::Run(delete), w, cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn show_session_menu(
        &mut self,
        slug: &str,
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
        let connected = self.connection.is_some();
        let session_id = if connected {
            Some(session.slug.clone())
        } else {
            self.chats.session_id(session)
        };
        let writable = self.can_write();
        let is_pinned = self.ui_state.pinned_sessions.contains(slug);
        cx.stop_propagation();
        let weak = cx.weak_entity();
        let session = session.clone();
        self.show_menu_at(event.position, window, cx, move |menu| {
            build_session_menu_items(
                menu, weak, session, session_id, connected, writable, is_pinned,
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
                                        .disabled(busy || !self.can_write())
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
                                    .disabled(busy || !self.can_write())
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
        if self.connection.is_none()
            && project.is_git()
            && existing.is_none_or(|workspace| workspace.sessions.is_empty())
        {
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
            .when(self.connection.is_none() && project.is_git(), |d| {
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
    session: Conversation,
    session_id: Option<String>,
    connected: bool,
    writable: bool,
    is_pinned: bool,
) -> PopupMenu {
    let is_regular = session.is_regular();
    let can_promote = !connected
        && (session.side_chat || session.helper_for.is_some())
        && !session.is_group_member();
    let slug_owned = session.slug;
    let name = session.name;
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
    menu.when(is_regular, |menu| {
        menu.item(item(
            if is_pinned {
                t("Unpin session", "取消置顶")
            } else {
                t("Pin session", "置顶会话")
            },
            if is_pinned {
                Asset::StarFill
            } else {
                Asset::Star
            },
            Click::TogglePinSession(slug_owned.clone()),
        ))
        .separator()
    })
    .when(can_promote, |menu| {
        menu.item(item(
            t("Promote to regular session", "转为常规会话"),
            Asset::ArrowUpRight,
            Click::Run(Command::PromoteSideChat(slug_owned.clone())),
        ))
        .separator()
    })
    .when(!connected, |menu| {
        menu.item(item(
            t("Rename session", "重命名会话"),
            Asset::Pencil,
            Click::Form(Form::RenameSession(slug_owned.clone(), name.clone())),
        ))
    })
    .item(session_view::menu_item(weak.clone(), slug_owned.clone()))
    .when(!connected, |menu| {
        menu.item(item(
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
    })
    .when_some(session_id, |menu, id| {
        menu.item(
            PopupMenuItem::new(t("Copy session ID", "复制会话 ID"))
                .icon(Asset::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
                }),
        )
    })
    .when(writable, |menu| {
        menu.separator()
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
    })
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
        SessionStatus, WORKSPACE_THREADS_DEFAULT_LIMIT, WorkspaceStatusGroup, WorkspaceThreadMeta,
        is_idle_session_status, plan_workspace_threads, projects_nav_status,
        shows_session_status_icon, status_group, strip_bot_run_prefix, thread_attention_rank,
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
    fn plan_workspace_threads_sorts_pins_running_and_caps_with_active() {
        use chrono::{Local, TimeZone};
        let ts = |min: u32| Local.with_ymd_and_hms(2027, 1, 1, 10, min, 0).single();
        let meta =
            |is_pinned, is_legacy_closed, status, min: Option<u32>, order_rank, is_active| {
                WorkspaceThreadMeta {
                    is_pinned,
                    is_legacy_closed,
                    attention_rank: thread_attention_rank(status),
                    activity: min.and_then(ts),
                    order_rank,
                    is_active,
                }
            };
        let items = vec![
            // 0: oldest idle
            meta(false, false, Some(SessionStatus::Ready), Some(1), 0, false),
            // 1: active idle (should survive cap even though older than 6th)
            meta(false, false, Some(SessionStatus::Ready), Some(2), 1, true),
            // 2: legacy closed (must sink to bottom even if pinned/running)
            meta(
                true,
                true,
                Some(SessionStatus::Running),
                Some(59),
                99,
                false,
            ),
            // 3: newest idle
            meta(false, false, Some(SessionStatus::Ready), Some(30), 3, false),
            // 4: unread with newer timestamp than idle 3 (ranks via timestamp, not boosted above)
            meta(
                false,
                false,
                Some(SessionStatus::Unread),
                Some(35),
                4,
                false,
            ),
            // 5: idle newer than 4 (tests unread doesn't jump ahead of newer idle)
            meta(false, false, Some(SessionStatus::Ready), Some(40), 5, false),
            // 6: running (beats normal timestamps)
            meta(
                false,
                false,
                Some(SessionStatus::Running),
                Some(5),
                6,
                false,
            ),
            // 7: pinned idle (beats unpinned running)
            meta(true, false, Some(SessionStatus::Ready), Some(3), 7, false),
            // 8: approval (highest attention among unpinned)
            meta(
                false,
                false,
                Some(SessionStatus::Approval),
                Some(4),
                8,
                false,
            ),
        ];

        // Full expanded ordering: pinned -> approval -> running -> timestamps (40,35,30,2,1) -> legacy closed.
        let (all, hidden) =
            plan_workspace_threads(&items, true, false, WORKSPACE_THREADS_DEFAULT_LIMIT);
        assert_eq!(hidden, 0);
        assert_eq!(all, vec![7, 8, 6, 5, 4, 3, 1, 0, 2]);

        // Default capped view (limit = 6): first 5 + active item (1) preserved at slot 6.
        let (capped, hidden) =
            plan_workspace_threads(&items, false, false, WORKSPACE_THREADS_DEFAULT_LIMIT);
        assert_eq!(hidden, 3);
        assert_eq!(capped, vec![7, 8, 6, 5, 4, 1]);

        // Searching bypasses the cap.
        let (search_res, hidden) =
            plan_workspace_threads(&items, false, true, WORKSPACE_THREADS_DEFAULT_LIMIT);
        assert_eq!(hidden, 0);
        assert_eq!(search_res, vec![7, 8, 6, 5, 4, 3, 1, 0, 2]);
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
            session_config: Default::default(),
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

    #[test]
    fn allocate_sidebar_section_heights_enforces_equal_caps_and_redistributes_surplus() {
        use super::{SidebarSectionSpec, allocate_sidebar_section_heights};

        let sec = |collapsed: bool, natural_height: f32| SidebarSectionSpec {
            collapsed,
            header_height: 28.0,
            natural_height,
        };

        // All 3 expanded & overflowing: each capped at exact 1/3.
        assert_eq!(
            allocate_sidebar_section_heights(
                &[sec(false, 400.0), sec(false, 500.0), sec(false, 600.0)],
                750.0,
            ),
            vec![250.0, 250.0, 250.0]
        );

        // Bots under-full (78px < 250px): surplus (172px) splits equally across the other 2.
        assert_eq!(
            allocate_sidebar_section_heights(
                &[sec(false, 78.0), sec(false, 500.0), sec(false, 600.0)],
                750.0,
            ),
            vec![78.0, 336.0, 336.0]
        );

        // Cascading surplus: Bots takes 78px, 对话 takes 300px (< 336px), 项目 gets remainder 372px.
        assert_eq!(
            allocate_sidebar_section_heights(
                &[sec(false, 78.0), sec(false, 300.0), sec(false, 600.0)],
                750.0,
            ),
            vec![78.0, 300.0, 372.0]
        );

        // 1 collapsed (Bots = 28px): remaining 2 split 1/2 each (361px).
        assert_eq!(
            allocate_sidebar_section_heights(
                &[sec(true, 400.0), sec(false, 500.0), sec(false, 600.0)],
                750.0,
            ),
            vec![28.0, 361.0, 361.0]
        );

        // 2 collapsed: remaining 1 gets all remaining height (694px).
        assert_eq!(
            allocate_sidebar_section_heights(
                &[sec(true, 400.0), sec(true, 500.0), sec(false, 900.0)],
                750.0,
            ),
            vec![28.0, 28.0, 694.0]
        );

        // All 3 collapsed: each takes only its header height.
        assert_eq!(
            allocate_sidebar_section_heights(
                &[sec(true, 400.0), sec(true, 500.0), sec(true, 600.0)],
                750.0,
            ),
            vec![28.0, 28.0, 28.0]
        );
    }
}
