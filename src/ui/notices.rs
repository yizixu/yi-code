use super::*;
use gpui::{
    assets::IconName as Asset,
    component::popover::{Popover, PopoverState},
};
use std::collections::VecDeque;

const MAX_NOTICES: usize = 50;
const TOAST_DURATION: Duration = Duration::from_millis(3500);
const WARNING_TOAST_DURATION: Duration = Duration::from_millis(5500);
const TOAST_OPEN_SPRING: Spring = Spring::new(Duration::from_millis(300)).with_epsilon(0.001);
const TOAST_CLOSE_SPRING: Spring = Spring::new(Duration::from_millis(220)).with_epsilon(0.001);
const TOAST_SHADOW_BLEED: f32 = 16.;
const TOAST_MAX_WIDTH: f32 = 360.;
const TOAST_TEXT_MAX_WIDTH: f32 = 276.;
const TOAST_VISIBLE_EPSILON: f32 = 0.002;
const TOAST_SETTLED_THRESHOLD: f32 = 0.998;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToastPlacement {
    /// Docked directly to the left of the bottom-right notification bell.
    RightActivityBar,
    /// Floating inside the bottom-right corner of a standalone pane (e.g. Settings).
    BottomRightPane,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct MeasuredToast {
    id: u64,
    width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NoticeTarget {
    Session(String),
    Group(Uuid),
    Schedules,
    Updates,
}

#[derive(Default)]
pub(super) struct ActiveNoticeWorkspace(pub(super) Option<WeakEntity<Workspace>>);

impl Global for ActiveNoticeWorkspace {}

pub(super) fn push_global_notice(level: NoticeLevel, message: impl Into<String>, cx: &mut App) {
    let weak = cx
        .try_global::<ActiveNoticeWorkspace>()
        .and_then(|holder| holder.0.clone());
    if let Some(weak) = weak {
        let message = message.into();
        let _ = weak.update(cx, |workspace, cx| {
            workspace.push_notice(level, message, cx);
        });
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum NoticeFilter {
    #[default]
    Unread,
    All,
}

#[derive(Clone, Debug)]
pub(super) struct OperationNotice {
    pub(super) id: u64,
    pub(super) level: NoticeLevel,
    pub(super) title: Option<String>,
    pub(super) message: String,
    pub(super) target: Option<NoticeTarget>,
    pub(super) created_at: chrono::DateTime<chrono::Local>,
    pub(super) read: bool,
}

#[derive(Default)]
pub(super) struct NoticeCenter {
    next_id: u64,
    items: VecDeque<OperationNotice>,
    active_toast_id: Option<u64>,
    last_toast: Option<OperationNotice>,
    filter: NoticeFilter,
}

impl NoticeCenter {
    #[cfg(test)]
    pub(super) fn push(&mut self, level: NoticeLevel, message: impl Into<String>) -> Option<u64> {
        self.push_with(level, None, message, None)
    }

    #[cfg(test)]
    pub(super) fn push_with(
        &mut self,
        level: NoticeLevel,
        title: Option<String>,
        message: impl Into<String>,
        target: Option<NoticeTarget>,
    ) -> Option<u64> {
        self.push_with_read(level, title, message, target, false)
    }

    pub(super) fn push_with_read(
        &mut self,
        level: NoticeLevel,
        title: Option<String>,
        message: impl Into<String>,
        target: Option<NoticeTarget>,
        read: bool,
    ) -> Option<u64> {
        let message = message.into().trim().to_owned();
        if message.is_empty() {
            return None;
        }
        let title = title.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.items.push_front(OperationNotice {
            id,
            level,
            title,
            message,
            target,
            created_at: chrono::Local::now(),
            read,
        });
        while self.items.len() > MAX_NOTICES {
            self.items.pop_back();
        }
        if !read {
            self.active_toast_id = Some(id);
            self.last_toast = self.items.front().cloned();
        }
        Some(id)
    }

    pub(super) fn unread_count(&self) -> usize {
        self.items.iter().filter(|item| !item.read).count()
    }

    pub(super) fn has_unread_error(&self) -> bool {
        self.items
            .iter()
            .any(|item| !item.read && item.level == NoticeLevel::Error)
    }

    pub(super) fn has_unread_warning(&self) -> bool {
        self.items
            .iter()
            .any(|item| !item.read && item.level == NoticeLevel::Warning)
    }

    pub(super) fn mark_read(&mut self, id: u64) -> bool {
        let Some(item) = self.items.iter_mut().find(|item| item.id == id) else {
            return false;
        };
        if item.read {
            return false;
        }
        item.read = true;
        if self.active_toast_id == Some(id) {
            self.active_toast_id = None;
        }
        true
    }

    pub(super) fn mark_read_for_session(&mut self, slug: &str) -> bool {
        self.mark_read_matching(
            |item| matches!(&item.target, Some(NoticeTarget::Session(target)) if target == slug),
        )
    }

    pub(super) fn mark_read_matching(
        &mut self,
        mut predicate: impl FnMut(&OperationNotice) -> bool,
    ) -> bool {
        let mut changed = false;
        for item in &mut self.items {
            if predicate(item) {
                if !item.read {
                    item.read = true;
                    changed = true;
                }
                if self.active_toast_id == Some(item.id) {
                    self.active_toast_id = None;
                    changed = true;
                }
            }
        }
        changed
    }

    pub(super) fn mark_read_for_unavailable_sessions(
        &mut self,
        library: &crate::store::Library,
    ) -> bool {
        self.mark_read_matching(|item| {
            matches!(
                &item.target,
                Some(NoticeTarget::Session(slug)) if !session_is_navigable(library, slug)
            )
        })
    }

    pub(super) fn mark_all_read(&mut self) -> bool {
        let mut changed = false;
        for item in &mut self.items {
            if !item.read {
                item.read = true;
                changed = true;
            }
        }
        if self.active_toast_id.is_some() {
            self.active_toast_id = None;
            changed = true;
        }
        changed
    }

    pub(super) fn remove(&mut self, id: u64) -> bool {
        let Some(index) = self.items.iter().position(|item| item.id == id) else {
            return false;
        };
        self.items.remove(index);
        if self.active_toast_id == Some(id) {
            self.active_toast_id = None;
        }
        true
    }

    pub(super) fn clear(&mut self) -> bool {
        if self.items.is_empty() && self.active_toast_id.is_none() {
            return false;
        }
        self.items.clear();
        self.active_toast_id = None;
        true
    }

    pub(super) fn active_toast(&self) -> Option<&OperationNotice> {
        let id = self.active_toast_id?;
        self.items.iter().find(|item| item.id == id)
    }

    pub(super) fn display_toast(&self) -> Option<&OperationNotice> {
        self.active_toast().or(self.last_toast.as_ref())
    }

    pub(super) fn dismiss_toast(&mut self, expected_id: Option<u64>) -> bool {
        let should_clear = match (self.active_toast_id, expected_id) {
            (Some(current), Some(expected)) => current == expected,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if should_clear {
            self.active_toast_id = None;
        }
        should_clear
    }

    pub(super) fn set_filter(&mut self, filter: NoticeFilter) -> bool {
        if self.filter == filter {
            return false;
        }
        self.filter = filter;
        true
    }

    fn visible_items(&self) -> Vec<OperationNotice> {
        self.items
            .iter()
            .filter(|item| match self.filter {
                NoticeFilter::All => true,
                NoticeFilter::Unread => !item.read,
            })
            .cloned()
            .collect()
    }
}

fn format_notice_time(time: chrono::DateTime<chrono::Local>) -> String {
    let today = chrono::Local::now().date_naive();
    if time.date_naive() == today {
        time.format("%H:%M:%S").to_string()
    } else {
        time.format("%m-%d %H:%M").to_string()
    }
}

fn level_visual(level: NoticeLevel, surfaces: &Surfaces, cx: &App) -> (Asset, Hsla) {
    match level {
        NoticeLevel::Info => (Asset::Info, surfaces.info),
        NoticeLevel::Success => (Asset::CircleCheck, surfaces.positive_badge_fg),
        NoticeLevel::Warning => (Asset::TriangleAlert, surfaces.warning),
        NoticeLevel::Error => (Asset::CircleAlert, cx.theme().danger),
    }
}

pub(super) fn session_is_navigable(library: &crate::store::Library, slug: &str) -> bool {
    let Some((_, _, session)) = library.session_workspace(slug) else {
        return false;
    };
    if session.archived {
        return false;
    }
    if session.is_group_member() && library.member_group(slug).is_none() {
        return false;
    }
    true
}

fn target_available(
    target: Option<&NoticeTarget>,
    library: &crate::store::Library,
    overlay_open: bool,
) -> Option<NoticeTarget> {
    match target? {
        NoticeTarget::Session(slug) => {
            if !session_is_navigable(library, slug) {
                return None;
            }
            if !overlay_open {
                let already_viewing = if let Some(group) = library.member_group(slug) {
                    library.active_group() == Some(group.id)
                } else {
                    library
                        .session()
                        .is_some_and(|session| session.slug == *slug)
                };
                if already_viewing {
                    return None;
                }
            }
            Some(NoticeTarget::Session(slug.clone()))
        }
        NoticeTarget::Group(id) => library.group(*id).map(|_| NoticeTarget::Group(*id)),
        NoticeTarget::Schedules => Some(NoticeTarget::Schedules),
        NoticeTarget::Updates => Some(NoticeTarget::Updates),
    }
}

fn target_hint(target: &NoticeTarget) -> (&'static str, &'static str) {
    match target {
        NoticeTarget::Session(_) => (
            t("Go to Session", "前往会话"),
            t("Click to jump to this session", "点击跳转到对应会话"),
        ),
        NoticeTarget::Group(_) => (
            t("Open Group Chat", "打开群聊"),
            t("Click to jump to this group chat", "点击跳转到对应群聊"),
        ),
        NoticeTarget::Schedules => (
            t("Schedules", "定时任务"),
            t("Click to open the Schedules panel", "点击打开定时任务面板"),
        ),
        NoticeTarget::Updates => (
            t("View Updates", "查看更新"),
            t("Click to view available updates", "点击查看可用更新"),
        ),
    }
}

impl Workspace {
    pub(super) fn push_notice(
        &mut self,
        level: NoticeLevel,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.push_notice_with(level, None, message, None, cx);
    }

    pub(super) fn push_notice_titled(
        &mut self,
        level: NoticeLevel,
        title: impl Into<String>,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.push_notice_with(level, Some(title.into()), message, None, cx);
    }

    pub(super) fn push_notice_with(
        &mut self,
        level: NoticeLevel,
        title: Option<String>,
        message: impl Into<String>,
        target: Option<NoticeTarget>,
        cx: &mut Context<Self>,
    ) {
        let start_read = matches!(
            &target,
            Some(NoticeTarget::Session(slug)) if !session_is_navigable(&self.view.library, slug)
        );
        let Some(id) = self
            .notices
            .push_with_read(level, title, message, target, start_read)
        else {
            return;
        };
        if !start_read {
            let duration = if level == NoticeLevel::Warning {
                WARNING_TOAST_DURATION
            } else {
                TOAST_DURATION
            };
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(duration).await;
                let _ = this.update(cx, |s, cx| {
                    if s.notices.dismiss_toast(Some(id)) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn mark_inactive_session_notices_read(&mut self) -> bool {
        self.notices
            .mark_read_for_unavailable_sessions(&self.view.library)
    }

    fn active_notice_target(&self, target: Option<&NoticeTarget>) -> Option<NoticeTarget> {
        let overlay_open = self.settings.open
            || self.form.is_some()
            || self.form_backdrop.is_some()
            || self.diff_modal_open
            || self.image_preview.is_some();
        let available = target_available(target, &self.view.library, overlay_open)?;
        if !overlay_open
            && let NoticeTarget::Session(slug) = &available
            && self.is_side_chat_visible(slug)
        {
            return None;
        }
        Some(available)
    }

    pub(super) fn mark_visible_session_notices_read(&mut self, window: &Window) -> bool {
        if self.settings.open || self.form.is_some() || !window.is_window_active() {
            return false;
        }
        let mut changed = false;
        if self.panels.open
            && self.active_side_tab() == Some(SideTab::SideChat)
            && let Some(side_task) = self.active_side_chat_session()
        {
            let slug = side_task.slug.clone();
            changed |= self.chats.mark_error_read(&slug);
            if self.notices.mark_read_for_session(&slug) {
                crate::notify::clear_session_toasts(&slug);
                changed = true;
            }
        }
        if let Some(group_id) = self.view.library.active_group()
            && let Some((_, group)) = self.view.library.group(group_id)
        {
            let slugs: Vec<String> = group.members.iter().map(|m| m.slug.clone()).collect();
            for slug in slugs {
                changed |= self.chats.mark_error_read(&slug);
                if self.notices.mark_read_for_session(&slug) {
                    crate::notify::clear_session_toasts(&slug);
                    changed = true;
                }
            }
            return changed;
        }
        if let Some(task) = acp_chat::task(&self.view) {
            let slug = task.slug.clone();
            changed |= self.chats.mark_error_read(&slug);
            if self.notices.mark_read_for_session(&slug) {
                crate::notify::clear_session_toasts(&slug);
                changed = true;
            }
        }
        changed
    }

    fn activate_notice(
        &mut self,
        id: u64,
        target: Option<NoticeTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut changed = self.notices.mark_read(id) | self.notices.dismiss_toast(Some(id));
        match target {
            Some(NoticeTarget::Session(slug)) => {
                changed |= self.notices.mark_read_for_session(&slug);
                self.open_notification_session(slug, window, cx);
                if changed {
                    cx.notify();
                }
            }
            Some(NoticeTarget::Group(group_id)) => {
                self.form = None;
                self.form_backdrop = None;
                self.settings.open = false;
                self.panels.expanded = false;
                self.run(Command::SelectGroup(Some(group_id)), cx);
                if changed {
                    cx.notify();
                }
            }
            Some(NoticeTarget::Schedules) => {
                self.settings.open = false;
                self.ui_state.active_nav = NavSection::Schedules;
                self.left_sidebar_open = true;
                self.schedule_ui_state_save(cx);
                self.click(Click::Form(Form::Schedules), window, cx);
            }
            Some(NoticeTarget::Updates) => {
                self.open_about_settings(window, cx);
            }
            None => {
                if changed {
                    cx.notify();
                }
            }
        }
    }

    #[cfg(windows)]
    pub(super) fn init_desktop_notification_watcher(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(hwnd) = browser_pane::owner_hwnd_raw(window) else {
            return;
        };
        crate::notify::register_main_window(hwnd);
        let (tx, rx) = async_channel::unbounded::<crate::notify::ToastActivation>();
        crate::notify::set_activation_sender(tx);
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(activation) = rx.recv().await {
                let updated = this.update_in(cx, |s, w, cx| {
                    s.restore_from_tray(w, cx);
                    if let Some(slug) = activation.session_slug {
                        let _ = s.notices.mark_read_for_session(&slug);
                        s.open_notification_session(slug, w, cx);
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn toast_animation_progress(
        &self,
        id: &'static str,
        window: &mut Window,
        cx: &mut App,
    ) -> f32 {
        let open = self.notices.active_toast().is_some();
        let policy = if open {
            TOAST_OPEN_SPRING
        } else {
            TOAST_CLOSE_SPRING
        };
        spring(id, if open { 1.0_f32 } else { 0.0_f32 }, policy, window, cx).clamp(0.0_f32, 1.0_f32)
    }

    pub(super) fn activity_notices_button(
        &self,
        surfaces: &Surfaces,
        toast_progress: f32,
        cx: &Context<Self>,
    ) -> Div {
        let unread = self.notices.unread_count();
        let has_unread = unread > 0;
        let dot_color = if self.notices.has_unread_error() {
            cx.theme().danger
        } else if self.notices.has_unread_warning() {
            surfaces.warning
        } else {
            cx.theme().ring
        };
        let theme = cx.theme();
        let popover_bg = theme.popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let weak_open = cx.weak_entity();
        let weak_content = cx.weak_entity();
        let toast_progress = toast_progress.clamp(0.0, 1.0);
        let linked_accent = (toast_progress > TOAST_VISIBLE_EPSILON)
            .then(|| self.notices.display_toast())
            .flatten()
            .map(|toast| level_visual(toast.level, surfaces, cx).1);
        let icon_color = match linked_accent {
            Some(accent) => surfaces.soft.blend(accent.opacity(toast_progress)),
            None => surfaces.soft,
        };
        let bell_icon: AnyElement = if let Some(toast) = self.notices.display_toast().filter(|_| {
            self.notices.active_toast().is_some() || toast_progress > TOAST_VISIBLE_EPSILON
        }) {
            let toast_id = toast.id;
            Icon::new(Asset::Bell)
                .with_size(px(17.))
                .text_color(icon_color)
                .with_animation(
                    ("notices-bell-ring", toast_id),
                    Animation::new(Duration::from_millis(520)),
                    |icon, t| {
                        let angle_rad = (t * std::f32::consts::TAU * 2.0).sin()
                            * (1.0 - t).powi(2)
                            * (16.0_f32.to_radians());
                        icon.rotate(radians(angle_rad))
                    },
                )
                .into_any_element()
        } else {
            Icon::new(Asset::Bell)
                .with_size(px(17.))
                .text_color(icon_color)
                .into_any_element()
        };

        let bell_label = if has_unread {
            tf!(
                "Notifications ({unread} unread)",
                "通知中心（{unread} 条未读）"
            )
        } else {
            t("Notifications", "通知中心").into()
        };
        let trigger = Button::new("operation-notices-trigger")
            .ghost()
            .size(px(34.))
            .px_0()
            .rounded(px(10.))
            .cursor_pointer()
            .border_1()
            .border_color(match linked_accent {
                Some(accent) => accent.opacity(0.45 * toast_progress),
                None => transparent_black(),
            })
            .when_some(linked_accent, |b, accent| {
                b.bg(accent.opacity(0.14 * toast_progress))
            })
            .accessibility_label(bell_label.clone())
            .tooltip(bell_label)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(bell_icon),
            );

        let popover = Popover::new("operation-notices-popover")
            .anchor(Anchor::RightCenter)
            .offset(px(10.))
            .p_0()
            .w(px(364.))
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow)
            .on_open_change(move |open, window, cx| {
                let open = *open;
                let _ = weak_open.update(cx, |s, cx| {
                    s.set_browser_overlay_open("operation-notices", open, window, cx);
                    if open && s.notices.dismiss_toast(None) {
                        cx.notify();
                    }
                });
            })
            .trigger(trigger)
            .content(move |_, window, cx| {
                let popover = cx.weak_entity();
                if let Some(workspace) = weak_content.upgrade() {
                    let max_body_h =
                        (f32::from(window.viewport_size().height) - 180.).clamp(160., 380.);
                    workspace.read(cx).notices_popover_panel(
                        weak_content.clone(),
                        popover,
                        max_body_h,
                        cx,
                    )
                } else {
                    div()
                }
            });

        let beacon_opacity = if linked_accent.is_some() {
            (1.0 - toast_progress).clamp(0.0, 1.0)
        } else {
            1.0
        };
        div()
            .debug_selector(|| "activity-notices-slot".into())
            .relative()
            .flex_shrink_0()
            .child(popover)
            .when(has_unread && beacon_opacity > 0.01, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(5.))
                        .right(px(5.))
                        .opacity(beacon_opacity)
                        .child(effects::pulse_beacon("right-notices-beacon", dot_color, 6.)),
                )
            })
    }

    pub(super) fn notification_toast(
        &self,
        surfaces: &Surfaces,
        placement: ToastPlacement,
        progress: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let progress = progress.clamp(0.0, 1.0);
        let toast_open = self.notices.active_toast().is_some();
        if !toast_open && progress <= TOAST_VISIBLE_EPSILON {
            return None;
        }
        let measure_key = match placement {
            ToastPlacement::RightActivityBar => "operation-notice-toast-measure-workspace",
            ToastPlacement::BottomRightPane => "operation-notice-toast-measure-settings",
        };
        let measured_state =
            window.use_keyed_state(measure_key, cx, |_, _| MeasuredToast::default());
        let measured = *measured_state.read(cx);
        let item = self.notices.display_toast()?;
        let fg = cx.theme().foreground;
        let danger = cx.theme().danger;
        let (icon, icon_color) = level_visual(item.level, surfaces, cx);
        let border = match item.level {
            NoticeLevel::Error => danger.opacity(0.45),
            NoticeLevel::Warning => surfaces.warning.opacity(0.50),
            NoticeLevel::Info => surfaces.info.opacity(0.42),
            NoticeLevel::Success => surfaces.accent_edge,
        };
        let toast_id = item.id;
        let title = item.title.clone();
        let message = item.message.clone();
        let target = toast_open
            .then(|| self.active_notice_target(item.target.as_ref()))
            .flatten();
        let has_target = target.is_some();
        let display_text = match &title {
            Some(title) => format!("{title} · {message}"),
            None => message.clone(),
        };
        let tip = match &target {
            Some(target) => format!("{display_text}\n{}", target_hint(target).1),
            None => display_text.clone(),
        };

        let has_measured = measured.id == toast_id && measured.width > 1.0;
        let settled_open = toast_open && progress >= TOAST_SETTLED_THRESHOLD;

        let (bottom_px, right_px) = match placement {
            ToastPlacement::RightActivityBar => {
                // Align vertically with the 34px notification bell at the bottom of the right
                // activity bar (PANEL_GAP + 4px py_1). Emerge from the bell's left edge
                // (PANEL_GAP + 5px px + 34px width = 49px) and settle 10px to its left (59px),
                // matching the notification popover's right edge.
                let bell_left_from_right = PANEL_GAP + 5. + 34.;
                (PANEL_GAP + 4., bell_left_from_right + 10. * progress)
            }
            ToastPlacement::BottomRightPane => (14., 6. + 8. * progress),
        };

        let content_opacity = if settled_open {
            1.0
        } else if has_measured {
            ((progress - 0.14) / 0.86).clamp(0.0, 1.0)
        } else if !toast_open {
            progress
        } else {
            1.0
        };

        let mut pill = row()
            .id(("operation-notice-toast", toast_id))
            .role(Role::Group)
            .aria_label(display_text.clone())
            .flex_shrink_0()
            .max_w(px(TOAST_MAX_WIDTH))
            .h(px(34.))
            .px_2p5()
            .gap_2()
            .rounded(px(10.))
            .bg(surfaces.floating)
            .border_1()
            .border_color(border)
            .shadow(Surfaces::pane_shadow(cx))
            .when(has_measured && !settled_open, |r| r.w(px(measured.width)))
            .when(toast_open, |r| {
                let target = target.clone();
                let tip = tip.clone();
                r.cursor_pointer()
                    .tooltip(move |w, cx| wrapped_tooltip(tip.clone(), w, cx))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.activate_notice(toast_id, target.clone(), w, cx);
                    }))
            })
            .child(
                Icon::new(icon)
                    .with_size(px(14.))
                    .text_color(icon_color)
                    .flex_shrink_0()
                    .opacity(content_opacity),
            )
            .child(
                div()
                    .max_w(px(TOAST_TEXT_MAX_WIDTH))
                    .min_w_0()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .whitespace_nowrap()
                    .truncate()
                    .opacity(content_opacity)
                    .child(display_text),
            )
            .when(has_target, |r| {
                r.child(
                    Icon::new(Asset::ChevronRight)
                        .with_size(px(12.))
                        .text_color(surfaces.sub)
                        .flex_shrink_0()
                        .opacity(content_opacity),
                )
            })
            .child(
                Button::new(("dismiss-notice-toast", toast_id))
                    .ghost()
                    .xsmall()
                    .size(px(18.))
                    .p_0()
                    .rounded(px(5.))
                    .flex_shrink_0()
                    .opacity(content_opacity)
                    .icon(
                        Icon::new(Asset::Close)
                            .with_size(px(11.))
                            .text_color(surfaces.sub),
                    )
                    .accessibility_label(t("Dismiss notification", "关闭提示"))
                    .when(toast_open, |b| {
                        b.on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            if s.notices.dismiss_toast(Some(toast_id)) {
                                cx.notify();
                            }
                        }))
                    }),
            );

        if settled_open {
            pill = pill.occlude();
        }

        let bleed = TOAST_SHADOW_BLEED;
        let measuring_initial = !has_measured && toast_open && progress < 0.08;
        let shell_opacity = if settled_open {
            1.0
        } else if measuring_initial {
            // Frame 0 of a freshly arrived toast: measure exact width imperceptibly before
            // starting the clipped horizontal reveal on Frame 1.
            0.001
        } else {
            (progress * 1.45).clamp(0.0, 1.0)
        };

        let clip_width = (!settled_open && has_measured)
            .then(|| px((measured.width * progress).max(0.0) + bleed));

        let measured_for_cb = measured_state.clone();
        let wrapper = div()
            .debug_selector(|| "operation-notice-toast-shell".into())
            .absolute()
            .bottom(px(bottom_px - bleed))
            .right(px(right_px))
            .flex()
            .flex_row()
            .justify_start()
            .py(px(bleed))
            .pl(px(bleed))
            .opacity(shell_opacity)
            .when_some(clip_width, |d, w| d.w(w).overflow_hidden())
            .on_children_prepainted(move |bounds, window, cx| {
                if let Some(first) = bounds.first() {
                    let w = f32::from(first.size.width).ceil();
                    let cur = *measured_for_cb.read(cx);
                    if w > 1.0 && (cur.id != toast_id || (cur.width - w).abs() > 0.5) {
                        measured_for_cb.update(cx, |m, _| {
                            *m = MeasuredToast {
                                id: toast_id,
                                width: w,
                            };
                        });
                        window.request_animation_frame();
                    }
                }
            })
            .child(pill);

        Some(wrapper.into_any_element())
    }

    fn notices_popover_panel(
        &self,
        weak: WeakEntity<Self>,
        popover: WeakEntity<PopoverState>,
        max_body_h: f32,
        cx: &App,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let theme = cx.theme();
        let total = self.notices.items.len();
        let unread = self.notices.unread_count();
        let filter = self.notices.filter;
        let visible = self.notices.visible_items();

        let weak_mark_all = weak.clone();
        let weak_clear = weak.clone();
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
                        Icon::new(Asset::Bell)
                            .with_size(px(14.))
                            .text_color(theme.ring)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(t("Notifications", "通知中心")),
                    )
                    .when(unread > 0, |r| {
                        r.child(
                            div()
                                .px_1p5()
                                .py(px(1.))
                                .rounded_full()
                                .bg(surfaces.tint)
                                .border_1()
                                .border_color(surfaces.accent_edge)
                                .text_size(px(10.))
                                .line_height(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.ring)
                                .child(tf!("{unread} unread", "{unread} 未读")),
                        )
                    }),
            )
            .child(
                row()
                    .gap_1()
                    .flex_shrink_0()
                    .when(unread > 0, |r| {
                        r.child(
                            Button::new("notices-mark-all-read")
                                .ghost()
                                .xsmall()
                                .rounded(px(7.))
                                .label(t("Mark All Read", "全部已读"))
                                .accessibility_label(t(
                                    "Mark all notifications as read",
                                    "全部标记为已读",
                                ))
                                .tooltip(t("Mark all notifications as read", "全部标记为已读"))
                                .on_click(move |_, _, cx| {
                                    let _ = weak_mark_all.update(cx, |s, cx| {
                                        if s.notices.mark_all_read() {
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                    })
                    .when(total > 0, |r| {
                        r.child(
                            Button::new("notices-clear-all")
                                .ghost()
                                .xsmall()
                                .rounded(px(7.))
                                .label(t("Clear", "清空"))
                                .accessibility_label(t("Clear all notifications", "清空全部通知"))
                                .tooltip(t("Clear all notifications", "清空全部通知"))
                                .on_click(move |_, _, cx| {
                                    let _ = weak_clear.update(cx, |s, cx| {
                                        if s.notices.clear() {
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                    }),
            );

        let filter_tab = |id: &'static str, label: String, target: NoticeFilter| {
            let active = filter == target;
            let weak_tab = weak.clone();
            Button::new(id)
                .ghost()
                .cursor_pointer()
                .xsmall()
                .h(px(24.))
                .px_2()
                .rounded(px(7.))
                .border_1()
                .border_color(if active {
                    surfaces.accent_edge
                } else {
                    transparent_black()
                })
                .when(active, |b| b.bg(surfaces.tint))
                .child(
                    div()
                        .debug_selector(move || id.into())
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
                        if s.notices.set_filter(target) {
                            cx.notify();
                        }
                    });
                })
        };

        let body = if visible.is_empty() {
            let (empty_icon, empty_text) = if total > 0 && filter == NoticeFilter::Unread {
                (
                    Asset::CircleCheck,
                    t("No unread notifications", "暂无未读通知"),
                )
            } else {
                (Asset::Bell, t("No notifications", "暂无通知"))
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
            col()
                .w_full()
                .p_2()
                .gap_1p5()
                .children(visible.into_iter().map(|item| {
                    let (icon, icon_color) = level_visual(item.level, &surfaces, cx);
                    let id = item.id;
                    let is_unread = !item.read;
                    let target = self.active_notice_target(item.target.as_ref());
                    let target_meta = target.as_ref().map(target_hint);
                    let clickable = is_unread || target.is_some();
                    let time_text = format_notice_time(item.created_at);
                    let weak_click = weak.clone();
                    let popover_click = popover.clone();
                    let weak_remove = weak.clone();
                    let card_bg = if is_unread {
                        match item.level {
                            NoticeLevel::Error => theme.danger.opacity(0.10),
                            NoticeLevel::Warning => surfaces.warning.opacity(0.12),
                            NoticeLevel::Info => surfaces.info.opacity(0.10),
                            NoticeLevel::Success => surfaces.tint,
                        }
                    } else {
                        surfaces.over.opacity(0.35)
                    };
                    let card_border = if is_unread {
                        match item.level {
                            NoticeLevel::Error => theme.danger.opacity(0.35),
                            NoticeLevel::Warning => surfaces.warning.opacity(0.38),
                            NoticeLevel::Info => surfaces.info.opacity(0.32),
                            NoticeLevel::Success => surfaces.accent_edge,
                        }
                    } else {
                        surfaces.line.opacity(0.65)
                    };
                    let hover_bg = if is_unread {
                        card_bg.blend(surfaces.over.opacity(0.35))
                    } else {
                        surfaces.over.opacity(0.55)
                    };
                    let unread_color = match item.level {
                        NoticeLevel::Error => theme.danger,
                        NoticeLevel::Warning => surfaces.warning,
                        NoticeLevel::Info => surfaces.info,
                        NoticeLevel::Success => theme.ring,
                    };
                    let click_tip = target_meta
                        .map(|(_, tip)| tip)
                        .unwrap_or_else(|| t("Click to mark as read", "点击标记已读"));
                    let aria = match &item.title {
                        Some(title) => format!("{title} · {}", item.message),
                        None => item.message.clone(),
                    };

                    row()
                        .id(("operation-notice-item", id))
                        .debug_selector(move || format!("operation-notice-item-{id}"))
                        .role(Role::Group)
                        .aria_label(aria)
                        .w_full()
                        .items_start()
                        .gap_2()
                        .px_2p5()
                        .py_2()
                        .rounded(px(10.))
                        .bg(card_bg)
                        .border_1()
                        .border_color(card_border)
                        .hover(move |s| s.bg(hover_bg))
                        .when(clickable, |r| {
                            let target = target.clone();
                            r.cursor_pointer()
                                .tooltip(move |w, cx| Tooltip::new(click_tip).build(w, cx))
                                .on_click(move |_, window, cx| {
                                    if target.is_some() {
                                        let _ = popover_click.update(cx, |state, cx| {
                                            state.dismiss(window, cx);
                                        });
                                    }
                                    let target = target.clone();
                                    let _ = weak_click.update(cx, |s, cx| {
                                        s.activate_notice(id, target, window, cx);
                                    });
                                })
                        })
                        .child(div().pt(px(2.)).flex_shrink_0().child(
                            Icon::new(icon).with_size(px(14.)).text_color(if is_unread {
                                icon_color
                            } else {
                                icon_color.opacity(0.6)
                            }),
                        ))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .when_some(item.title, |c, title| {
                                    c.child(
                                        div()
                                            .w_full()
                                            .text_xs()
                                            .line_height(px(16.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if is_unread {
                                                theme.foreground
                                            } else {
                                                surfaces.soft
                                            })
                                            .child(title),
                                    )
                                })
                                .child(
                                    div()
                                        .w_full()
                                        .text_xs()
                                        .line_height(px(17.))
                                        .whitespace_normal()
                                        .font_weight(if is_unread && target_meta.is_none() {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if is_unread {
                                            theme.foreground
                                        } else {
                                            surfaces.sub
                                        })
                                        .child(item.message),
                                )
                                .child(
                                    row()
                                        .gap_2()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            row()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .text_size(px(10.))
                                                        .font_weight(if is_unread {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::NORMAL
                                                        })
                                                        .text_color(if is_unread {
                                                            unread_color
                                                        } else {
                                                            surfaces.mut_fg
                                                        })
                                                        .child(if is_unread {
                                                            t("Unread", "未读")
                                                        } else {
                                                            t("Read", "已读")
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(10.))
                                                        .text_color(surfaces.mut_fg)
                                                        .child(time_text),
                                                ),
                                        )
                                        .when_some(target_meta, |r, (action_label, _)| {
                                            r.child(
                                                row()
                                                    .gap_0p5()
                                                    .items_center()
                                                    .text_size(px(10.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(if is_unread {
                                                        icon_color
                                                    } else {
                                                        surfaces.sub
                                                    })
                                                    .child(action_label)
                                                    .child(
                                                        Icon::new(Asset::ChevronRight)
                                                            .with_size(px(10.)),
                                                    ),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            Button::new(("remove-notice-item", id))
                                .ghost()
                                .xsmall()
                                .size(px(20.))
                                .p_0()
                                .rounded(px(6.))
                                .flex_shrink_0()
                                .icon(
                                    Icon::new(Asset::Close)
                                        .with_size(px(11.))
                                        .text_color(surfaces.mut_fg),
                                )
                                .accessibility_label(t("Delete notification", "删除此通知"))
                                .tooltip(t("Delete notification", "删除此通知"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = weak_remove.update(cx, |s, cx| {
                                        if s.notices.remove(id) {
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                }))
        };

        col()
            .w_full()
            .child(header)
            .when(total > 0, |c| {
                c.child(
                    row()
                        .w_full()
                        .px_3()
                        .pb_2()
                        .gap_1()
                        .child(filter_tab(
                            "notices-filter-unread",
                            tf!("Unread ({unread})", "未读 ({unread})"),
                            NoticeFilter::Unread,
                        ))
                        .child(filter_tab(
                            "notices-filter-all",
                            tf!("All ({total})", "全部 ({total})"),
                            NoticeFilter::All,
                        )),
                )
            })
            .child(div().h(px(1.)).bg(surfaces.line))
            .child(
                scroll_edges::VerticalScroll::new(body.id("operation-notices-scroll"))
                    .max_h(px(max_body_h))
                    .scrollbar(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_NOTICES, NoticeCenter, NoticeFilter, NoticeLevel, NoticeTarget, TOAST_SHADOW_BLEED,
        Workspace, session_is_navigable, target_available,
    };
    use gpui::px;

    #[::core::prelude::v1::test]
    fn notice_center_tracks_unread_read_and_cap() {
        let mut center = NoticeCenter::default();
        assert_eq!(center.push(NoticeLevel::Success, "   "), None);
        assert_eq!(center.unread_count(), 0);

        let first = center.push(NoticeLevel::Success, "会话已删除").unwrap();
        let second = center.push(NoticeLevel::Error, "推送失败").unwrap();
        assert_eq!(center.unread_count(), 2);
        assert_eq!(center.active_toast().map(|n| n.id), Some(second));

        assert!(center.mark_read(first));
        assert!(!center.mark_read(first));
        assert_eq!(center.unread_count(), 1);
        assert_eq!(center.active_toast().map(|n| n.id), Some(second));

        assert!(!center.dismiss_toast(Some(first)));
        assert!(center.dismiss_toast(Some(second)));
        assert!(center.active_toast().is_none());

        assert!(center.mark_all_read());
        assert_eq!(center.unread_count(), 0);

        for i in 0..(MAX_NOTICES + 10) {
            center.push(NoticeLevel::Success, format!("notice-{i}"));
        }
        assert_eq!(center.items.len(), MAX_NOTICES);
        assert_eq!(center.items.front().unwrap().message, "notice-59");

        assert!(center.clear());
        assert!(center.items.is_empty());
        assert_eq!(center.unread_count(), 0);
    }

    #[::core::prelude::v1::test]
    fn notice_center_filters_unread_items() {
        let mut center = NoticeCenter::default();
        assert_eq!(center.filter, NoticeFilter::Unread);

        let a = center.push(NoticeLevel::Success, "工作区已更新").unwrap();
        let b = center.push(NoticeLevel::Success, "已提交").unwrap();
        center.mark_read(a);

        let unread_only = center.visible_items();
        assert_eq!(unread_only.len(), 1);
        assert_eq!(unread_only[0].id, b);
        assert!(!center.set_filter(NoticeFilter::Unread));

        assert!(center.set_filter(NoticeFilter::All));
        assert_eq!(center.visible_items().len(), 2);
    }

    #[::core::prelude::v1::test]
    fn notice_center_marks_all_notices_for_session_read() {
        let mut center = NoticeCenter::default();
        let a1 = center
            .push_with(
                NoticeLevel::Warning,
                Some("需要审批".into()),
                "会话 A 审批 1",
                Some(NoticeTarget::Session("chat-a".into())),
            )
            .unwrap();
        let other = center
            .push_with(
                NoticeLevel::Info,
                Some("回复已完成".into()),
                "会话 B 完成",
                Some(NoticeTarget::Session("chat-b".into())),
            )
            .unwrap();
        let update = center
            .push_with(
                NoticeLevel::Info,
                Some("发现新版本".into()),
                "v0.2.0",
                Some(NoticeTarget::Updates),
            )
            .unwrap();
        let a2 = center
            .push_with(
                NoticeLevel::Warning,
                Some("需要审批".into()),
                "会话 A 审批 2",
                Some(NoticeTarget::Session("chat-a".into())),
            )
            .unwrap();

        assert_eq!(center.unread_count(), 4);
        assert_eq!(center.active_toast().map(|n| n.id), Some(a2));

        assert!(center.mark_read_for_session("chat-a"));
        assert!(!center.mark_read_for_session("chat-a"));
        assert!(center.active_toast().is_none());
        assert_eq!(center.unread_count(), 2);

        assert!(center.items.iter().find(|n| n.id == a1).unwrap().read);
        assert!(center.items.iter().find(|n| n.id == a2).unwrap().read);
        assert!(!center.items.iter().find(|n| n.id == other).unwrap().read);
        assert!(!center.items.iter().find(|n| n.id == update).unwrap().read);
    }

    #[::core::prelude::v1::test]
    fn archived_and_deleted_session_notices_are_read_and_hide_jump_target() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let project_dir = temp.path().join("demo");
        std::fs::create_dir(&project_dir)?;
        let mut store = crate::store::Store::open(temp.path().join("data"))?;
        store.add_with_name(&project_dir, None)?;
        let p = store.library.selected.unwrap();
        store.create_workspace(p, "界面".into(), crate::store::Checkout::Project)?;
        let ws = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws,
            "chat-current".into(),
            "当前会话".into(),
            crate::agent::Agent::CodexChat,
            crate::store::SessionLaunch::Active,
        )?;
        store.create_session(
            &ws,
            "chat-other".into(),
            "其他会话".into(),
            crate::agent::Agent::CodexChat,
            crate::store::SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws,
            "chat-closed".into(),
            "已关闭标签".into(),
            crate::agent::Agent::CodexChat,
            crate::store::SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws,
            "chat-archived".into(),
            "已归档会话".into(),
            crate::agent::Agent::CodexChat,
            crate::store::SessionLaunch::Regular { activate: false },
        )?;
        store.close_session("chat-closed")?;

        let mut center = NoticeCenter::default();
        let n_other = center
            .push_with(
                NoticeLevel::Info,
                Some("回复已完成".into()),
                "其他会话已完成",
                Some(NoticeTarget::Session("chat-other".into())),
            )
            .unwrap();
        let n_archived = center
            .push_with(
                NoticeLevel::Warning,
                Some("需要审批".into()),
                "已归档会话需要审批",
                Some(NoticeTarget::Session("chat-archived".into())),
            )
            .unwrap();
        let n_missing = center
            .push_with(
                NoticeLevel::Info,
                Some("回复已完成".into()),
                "已删除会话",
                Some(NoticeTarget::Session("chat-deleted".into())),
            )
            .unwrap();
        let n_update = center
            .push_with(
                NoticeLevel::Info,
                Some("发现新版本".into()),
                "v0.2.0",
                Some(NoticeTarget::Updates),
            )
            .unwrap();

        // Archive chat-archived and reconcile notice read states.
        store.archive("chat-archived", true)?;
        assert!(center.mark_read_for_unavailable_sessions(&store.library));
        assert!(!center.mark_read_for_unavailable_sessions(&store.library));

        assert!(!center.items.iter().find(|n| n.id == n_other).unwrap().read);
        assert!(
            center
                .items
                .iter()
                .find(|n| n.id == n_archived)
                .unwrap()
                .read
        );
        assert!(
            center
                .items
                .iter()
                .find(|n| n.id == n_missing)
                .unwrap()
                .read
        );
        assert!(!center.items.iter().find(|n| n.id == n_update).unwrap().read);
        assert_eq!(center.unread_count(), 2);

        // Session navigability checks.
        assert!(session_is_navigable(&store.library, "chat-current"));
        assert!(session_is_navigable(&store.library, "chat-other"));
        assert!(session_is_navigable(&store.library, "chat-closed"));
        assert!(!session_is_navigable(&store.library, "chat-archived"));
        assert!(!session_is_navigable(&store.library, "chat-deleted"));

        // Conditional visibility of the jump target ("前往会话").
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-archived".into())),
                &store.library,
                false,
            ),
            None
        );
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-archived".into())),
                &store.library,
                true,
            ),
            None
        );
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-deleted".into())),
                &store.library,
                false,
            ),
            None
        );
        // Currently active session hides "前往会话" when already visible, shows it behind overlays.
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-current".into())),
                &store.library,
                false,
            ),
            None
        );
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-current".into())),
                &store.library,
                true,
            ),
            Some(NoticeTarget::Session("chat-current".into()))
        );
        // Other active and closed (non-archived) sessions remain navigable.
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-other".into())),
                &store.library,
                false,
            ),
            Some(NoticeTarget::Session("chat-other".into()))
        );
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-closed".into())),
                &store.library,
                false,
            ),
            Some(NoticeTarget::Session("chat-closed".into()))
        );
        assert_eq!(
            target_available(Some(&NoticeTarget::Updates), &store.library, false),
            Some(NoticeTarget::Updates)
        );

        // Pushing a notice already marked read does not increment unread or trigger a toast.
        center.dismiss_toast(None);
        let pre_read = center
            .push_with_read(
                NoticeLevel::Info,
                Some("回复已完成".into()),
                "归档后事件",
                Some(NoticeTarget::Session("chat-archived".into())),
                true,
            )
            .unwrap();
        assert!(center.items.iter().find(|n| n.id == pre_read).unwrap().read);
        assert!(center.active_toast().is_none());
        assert_eq!(center.unread_count(), 2);

        // Restoring the archived session selects it (hidden while viewing it directly, shown
        // behind overlays or after switching away) without making the old notice unread.
        store.archive("chat-archived", false)?;
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-archived".into())),
                &store.library,
                false,
            ),
            None
        );
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-archived".into())),
                &store.library,
                true,
            ),
            Some(NoticeTarget::Session("chat-archived".into()))
        );
        store.select_session("chat-current")?;
        assert_eq!(
            target_available(
                Some(&NoticeTarget::Session("chat-archived".into())),
                &store.library,
                false,
            ),
            Some(NoticeTarget::Session("chat-archived".into()))
        );
        assert!(
            center
                .items
                .iter()
                .find(|n| n.id == n_archived)
                .unwrap()
                .read
        );
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn notice_center_keeps_last_toast_snapshot_for_collapse_animation() {
        let mut center = NoticeCenter::default();
        assert!(center.display_toast().is_none());

        let first = center.push(NoticeLevel::Success, "已保存").unwrap();
        assert_eq!(center.active_toast().map(|n| n.id), Some(first));
        assert_eq!(center.display_toast().map(|n| n.id), Some(first));

        // Dismissing clears active_toast immediately, but keeps the display snapshot
        // so the collapse animation can smoothly retract the pill into the bell icon.
        assert!(center.dismiss_toast(Some(first)));
        assert!(center.active_toast().is_none());
        assert_eq!(center.display_toast().map(|n| n.id), Some(first));

        // Even clearing all items preserves the snapshot until the collapse animation finishes.
        assert!(center.clear());
        assert!(center.active_toast().is_none());
        assert_eq!(center.display_toast().map(|n| n.id), Some(first));
    }

    #[gpui::test]
    fn bottom_right_activity_bar_and_linked_toast_geometry(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
            cx.set_reduce_motion(true);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.notices.clear();
            ws
        });
        cx.run_until_parked();

        // Quota and Notices buttons live at the bottom of the right activity bar,
        // opposite the left activity bar's Settings button, with Notices at the bottom.
        let settings_bounds = cx
            .debug_bounds("activity-settings-slot")
            .expect("settings button");
        let quota_bounds = cx
            .debug_bounds("activity-quota-slot")
            .expect("quota button");
        let notices_bounds = cx
            .debug_bounds("activity-notices-slot")
            .expect("notices button");

        assert!(
            quota_bounds.origin.x > settings_bounds.right() + px(200.),
            "quota should be in right activity bar: quota={quota_bounds:?} settings={settings_bounds:?}"
        );
        assert!(
            notices_bounds.origin.x > settings_bounds.right() + px(200.),
            "notices should be in right activity bar: notices={notices_bounds:?} settings={settings_bounds:?}"
        );
        assert!(
            (quota_bounds.origin.x - notices_bounds.origin.x).abs() < px(1.0),
            "quota and notices should align vertically in right activity bar"
        );
        assert!(
            notices_bounds.origin.y > quota_bounds.origin.y,
            "notices bell should sit at the bottom below quota"
        );
        assert!(
            (notices_bounds.bottom() - settings_bounds.bottom()).abs() < px(1.0),
            "bottom-right notices bell should share the same baseline as bottom-left settings"
        );
        assert!(cx.debug_bounds("operation-notice-toast-shell").is_none());

        // Pushing a notice mounts the toast aligned to the left of the bottom-right bell.
        workspace.update(cx, |ws, cx| {
            ws.push_notice(NoticeLevel::Success, "工作区已同步", cx);
        });
        cx.run_until_parked();

        let shell_bounds = cx
            .debug_bounds("operation-notice-toast-shell")
            .expect("toast shell should render");
        // Shell includes TOAST_SHADOW_BLEED padding on top/bottom/left.
        let toast_bottom = shell_bounds.bottom() - px(TOAST_SHADOW_BLEED);
        let toast_right = shell_bounds.right();
        let gap_to_bell = notices_bounds.origin.x - toast_right;

        assert!(
            (toast_bottom - notices_bounds.bottom()).abs() <= px(1.5),
            "toast bottom should align with bell bottom: toast_bottom={toast_bottom:?} bell={notices_bounds:?}"
        );
        assert!(
            (gap_to_bell - px(10.)).abs() <= px(1.5),
            "settled toast should sit 10px to the left of the bell: gap={gap_to_bell:?}"
        );

        // Dismissing the toast unmounts it cleanly once collapsed.
        workspace.update(cx, |ws, cx| {
            assert!(ws.notices.dismiss_toast(None));
            cx.notify();
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds("operation-notice-toast-shell").is_none());
    }

    #[gpui::test]
    fn linked_toast_animates_expand_and_collapse_smoothly(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
            cx.set_reduce_motion(false);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.notices.clear();
            ws
        });
        cx.run_until_parked();

        let notices_bounds = cx
            .debug_bounds("activity-notices-slot")
            .expect("notices button");

        workspace.update(cx, |ws, cx| {
            ws.push_notice(NoticeLevel::Info, "同步完成，所有更改已保存", cx);
        });
        // Frame 0 measures width, then advance partway through the open spring.
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(16));
        cx.update(|_, cx| cx.refresh_windows());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(64));
        cx.update(|_, cx| cx.refresh_windows());
        cx.run_until_parked();

        let mid_open = cx
            .debug_bounds("operation-notice-toast-shell")
            .expect("toast should be animating open");
        let mid_open_w = mid_open.size.width;
        let mid_open_right = mid_open.right();

        for _ in 0..8 {
            cx.background_executor
                .advance_clock(std::time::Duration::from_millis(120));
            cx.update(|_, cx| cx.refresh_windows());
            cx.run_until_parked();
        }

        let full_open = cx
            .debug_bounds("operation-notice-toast-shell")
            .expect("toast should be settled open");
        assert!(
            full_open.size.width > mid_open_w,
            "toast should expand horizontally: mid={mid_open_w:?} full={:?} mid_right={mid_open_right:?} full_right={:?} bell_left={:?}",
            full_open.size.width,
            full_open.right(),
            notices_bounds.origin.x
        );
        assert!(
            (notices_bounds.origin.x - full_open.right() - px(10.)).abs() <= px(1.5),
            "settled toast should rest 10px left of bell"
        );

        // Dismissing keeps the toast mounted while it retracts back toward the bell.
        workspace.update(cx, |ws, cx| {
            assert!(ws.notices.dismiss_toast(None));
            cx.notify();
        });
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(70));
        cx.update(|_, cx| cx.refresh_windows());
        cx.run_until_parked();

        let mid_close = cx
            .debug_bounds("operation-notice-toast-shell")
            .expect("toast should stay mounted mid-collapse");
        assert!(
            mid_close.size.width < full_open.size.width,
            "toast should retract horizontally during collapse: mid={:?} full={:?}",
            mid_close.size.width,
            full_open.size.width
        );
        assert!(
            mid_close.right() > full_open.right(),
            "collapsing toast should glide back rightward toward the bell: mid_right={:?} full_right={:?}",
            mid_close.right(),
            full_open.right()
        );

        // Once the close spring settles, the toast unmounts completely.
        for _ in 0..8 {
            cx.background_executor
                .advance_clock(std::time::Duration::from_millis(120));
            cx.update(|_, cx| cx.refresh_windows());
            cx.run_until_parked();
        }
        assert!(cx.debug_bounds("operation-notice-toast-shell").is_none());
    }

    #[gpui::test]
    fn notice_popover_defaults_to_unread_tab_ordered_before_all_tab(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
            cx.set_reduce_motion(true);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.notices.clear();
            ws
        });
        cx.run_until_parked();

        let (read_id, unread_id) = workspace.update(cx, |ws, cx| {
            let read_id = ws
                .notices
                .push(NoticeLevel::Info, "历史通知")
                .expect("read notice");
            ws.notices.mark_read(read_id);
            let unread_id = ws
                .notices
                .push(NoticeLevel::Success, "新未读通知")
                .expect("unread notice");
            ws.notices.dismiss_toast(None);
            cx.notify();
            (read_id, unread_id)
        });
        cx.run_until_parked();

        let bell_bounds = cx
            .debug_bounds("activity-notices-slot")
            .expect("notices bell button");
        cx.simulate_click(bell_bounds.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let unread_tab = cx
            .debug_bounds("notices-filter-unread")
            .expect("unread tab should render");
        let all_tab = cx
            .debug_bounds("notices-filter-all")
            .expect("all tab should render");
        assert!(
            unread_tab.right() <= all_tab.origin.x,
            "unread tab should appear before all tab: unread={unread_tab:?} all={all_tab:?}"
        );

        let read_selector: &'static str =
            Box::leak(format!("operation-notice-item-{read_id}").into_boxed_str());
        let unread_selector: &'static str =
            Box::leak(format!("operation-notice-item-{unread_id}").into_boxed_str());
        assert!(
            cx.debug_bounds(unread_selector).is_some(),
            "unread item should be visible by default"
        );
        assert!(
            cx.debug_bounds(read_selector).is_none(),
            "read item should be hidden on default unread tab"
        );

        cx.simulate_click(all_tab.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds(unread_selector).is_some() && cx.debug_bounds(read_selector).is_some(),
            "switching to all tab should reveal both unread and read notices"
        );
    }
}
