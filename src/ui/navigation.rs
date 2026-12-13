use super::acp_chat::SessionStatus;
use super::*;
use crate::store::{Conversation, WorkArea};
use gpui::{
    assets::IconName as Asset,
    base::{Tab as BaseTab, Tabs as BaseTabs},
    component::{popover::Popover, scroll::ScrollableMask, spinner::Spinner},
};

const SIDEBAR_INSET: Pixels = px(12.);
const ITEM_RADIUS: Pixels = px(10.);
const WORKSPACE_ROW_HEIGHT: Pixels = px(36.);
const CONVERSATION_ROW_HEIGHT: Pixels = px(36.);
const SESSION_ICON_SIZE: Pixels = px(15.);

fn menu_section(title: &'static str) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        row()
            .flex_auto()
            .gap_2()
            .pt_1()
            .block_mouse_except_scroll()
            .child(
                heading(title)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .flex_shrink_0(),
            )
            .child(div().flex_1().h(px(1.)).bg(cx.theme().border))
    })
    .disabled(true)
}

fn format_short_time(time: chrono::DateTime<chrono::Local>) -> String {
    let today = chrono::Local::now().date_naive();
    let date = time.date_naive();
    if date == today {
        time.format("%H:%M").to_string()
    } else if Some(date) == today.pred_opt() {
        "昨天".into()
    } else {
        time.format("%m-%d").to_string()
    }
}

fn status_group(status: SessionStatus) -> Option<WorkspaceStatusGroup> {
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

fn shows_session_status_icon(status: SessionStatus) -> bool {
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

fn next_unread_label_max_width(center_width: f32) -> f32 {
    if center_width >= 600.0 {
        180.0
    } else if center_width >= 440.0 {
        130.0
    } else {
        64.0
    }
}

pub(super) fn status_icon(status: SessionStatus, size: Pixels, cx: &App) -> AnyElement {
    let surfaces = Surfaces::new(cx);
    let muted = cx.theme().muted_foreground;
    let (icon, color) = match status {
        SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
            (Asset::CircleAlert, surfaces.warning)
        }
        SessionStatus::Running | SessionStatus::Connecting => {
            return Spinner::new()
                .icon(Icon::new(Asset::LoaderCircle))
                .with_size(size)
                .color(cx.theme().ring)
                .into_any_element();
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
        WorkspaceStatusGroup::Pending => {
            ("待处理", surfaces.warning, surfaces.warning.opacity(0.12))
        }
        WorkspaceStatusGroup::Running => {
            ("正在回复", cx.theme().ring, cx.theme().ring.opacity(0.12))
        }
        WorkspaceStatusGroup::Unread => (
            "已完成未读",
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
        WorkspaceStatusGroup::Running => Spinner::new()
            .icon(Icon::new(Asset::LoaderCircle))
            .with_size(px(14.))
            .color(color)
            .into_any_element(),
        WorkspaceStatusGroup::Unread => Icon::new(Asset::CircleCheck)
            .with_size(px(14.))
            .text_color(color)
            .into_any_element(),
    }
}

fn matches_query(haystack: &str, query: &str) -> bool {
    query.is_empty() || haystack.to_lowercase().contains(query)
}

impl Workspace {
    pub(super) fn sidebar(&self, width: f32, cx: &Context<Self>) -> Div {
        let library = &self.view.library;
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let raw_query = self.sidebar_search.read(cx).value().trim().to_lowercase();
        let searching = !raw_query.is_empty();
        let has_projects = library.projects.iter().any(|project| !project.scratch);
        let mut projects = col().gap_1();
        let mut matched_projects = 0usize;
        let mut conversations = None;
        for (index, project) in library.projects.iter().enumerate() {
            if project.scratch {
                conversations =
                    project
                        .workspace()
                        .zip(project.selected)
                        .map(|(workspace, slot)| {
                            self.sidebar_conversations(
                                index, slot, workspace, &raw_query, &surfaces, cx,
                            )
                        });
                continue;
            }
            if let Some(el) = self.sidebar_project(index, &raw_query, &surfaces, cx) {
                matched_projects += 1;
                projects = projects.child(el);
            }
        }
        let archived_total: usize = library
            .sessions()
            .filter(|session| session.archived)
            .count();
        let search_bar = row()
            .flex_shrink_0()
            .h(px(36.))
            .px_2p5()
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
                        .aria_label("搜索"),
                ),
            )
            .map(|bar| {
                if searching {
                    bar.child(
                        Button::new("clear-sidebar-search")
                            .ghost()
                            .xsmall()
                            .size(px(20.))
                            .rounded(px(5.))
                            .icon(IconName::Close)
                            .tooltip("清除搜索")
                            .accessibility_label("清除搜索")
                            .on_click(
                                cx.listener(|s, _, w, cx| s.click(Click::ClearSearch, w, cx)),
                            ),
                    )
                } else {
                    bar.child(
                        div()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(5.))
                            .bg(surfaces.over)
                            .border_1()
                            .border_color(surfaces.line)
                            .text_xs()
                            .text_color(surfaces.sub)
                            .child("Ctrl K"),
                    )
                }
            });

        let has_conversations = conversations.is_some();
        col()
            .w(px(width))
            .min_h_0()
            .flex_shrink_0()
            .rounded(PANE_RADIUS)
            .border_1()
            .border_color(surfaces.edge)
            .shadow(Surfaces::pane_shadow(cx))
            .overflow_hidden()
            .bg(surfaces.sidebar)
            .p(SIDEBAR_INSET)
            .child(search_bar)
            .child(
                scroll_edges::VerticalScroll::new(
                    col()
                        .id("sidebar-scroll")
                        .min_w_0()
                        .children(conversations)
                        .when(has_conversations, |d| {
                            d.child(div().h(px(1.)).mx_2().my_3().bg(surfaces.line))
                        })
                        .child(
                            col()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    row()
                                        .flex_shrink_0()
                                        .h(px(30.))
                                        .justify_between()
                                        .pl_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(surfaces.sub)
                                                .child("项目"),
                                        )
                                        .child(
                                            self.toolbar_button(
                                                "add",
                                                "添加项目（Ctrl+O）",
                                                Asset::FolderPlus,
                                                Click::Form(Form::Project),
                                                cx,
                                            )
                                            .small()
                                            .size(px(28.))
                                            .rounded(px(8.)),
                                        ),
                                )
                                .child(projects)
                                .when(!has_projects, |d| {
                                    d.child(div().px_2().py_1().child(hint("尚未添加项目", cx)))
                                })
                                .when(has_projects && searching && matched_projects == 0, |d| {
                                    d.child(
                                        div()
                                            .px_2()
                                            .py_1()
                                            .child(hint("没有匹配的项目或工作区", cx)),
                                    )
                                }),
                        ),
                )
                .track_scroll(&self.left_sidebar_scroll)
                .flex_1(),
            )
            .child(self.sidebar_footer(archived_total, &surfaces, cx))
    }

    fn sidebar_footer(
        &self,
        archived_total: usize,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let weak = cx.weak_entity();
        let weak_open = weak.clone();
        let weak_quota = weak.clone();
        let weak_shortcuts = weak;
        let quota_dot = self.quota_lowest_remaining().and_then(|remaining| {
            if remaining <= 10. {
                Some(surfaces.negative)
            } else if remaining <= 20. {
                Some(surfaces.warning)
            } else {
                None
            }
        });
        let footer_icon = |icon: Asset| {
            row()
                .w_full()
                .justify_center()
                .text_color(surfaces.soft)
                .child(Icon::new(icon).with_size(px(15.)))
        };
        let settings_btn = Button::new("settings-open")
            .ghost()
            .flex_1()
            .min_w_0()
            .h(px(34.))
            .rounded(ITEM_RADIUS)
            .disabled(self.tx.is_none())
            .accessibility_label("设置")
            .tooltip("设置（Ctrl+,）")
            .child(footer_icon(Asset::Settings))
            .on_click(cx.listener(|s, _, w, cx| s.open_settings_dialog(w, cx)));

        let quota_trigger = Button::new("sidebar-quota-trigger")
            .ghost()
            .w_full()
            .h(px(34.))
            .rounded(ITEM_RADIUS)
            .disabled(self.tx.is_none())
            .accessibility_label("额度查询")
            .tooltip("额度查询")
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(surfaces.soft)
                    .child(Icon::new(Asset::Gauge).with_size(px(15.)))
                    .when_some(quota_dot, |d, color| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(-2.))
                                .right(px(-4.))
                                .size(px(6.))
                                .rounded_full()
                                .bg(color),
                        )
                    }),
            );

        let popover_bg = cx.theme().popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let quota_popover = Popover::new("sidebar-quota")
            .anchor(Anchor::BottomLeft)
            .offset(px(6.))
            .p_0()
            .w(px(312.))
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow.clone())
            .trigger_style(StyleRefinement::default().flex_1().min_w_0())
            .on_open_change(move |open, _, cx| {
                if *open {
                    let _ = weak_open.update(cx, |s, cx| s.ensure_quota_fresh(cx));
                }
            })
            .trigger(quota_trigger)
            .content(move |_, _, cx| {
                let popover = cx.weak_entity();
                if let Some(workspace) = weak_quota.upgrade() {
                    workspace
                        .read(cx)
                        .quota_popover_panel(weak_quota.clone(), popover, cx)
                } else {
                    div()
                }
            });

        let archived_badge = if archived_total > 99 {
            "99+".to_owned()
        } else {
            archived_total.to_string()
        };
        let archived_btn = Button::new("sidebar-archived")
            .ghost()
            .flex_1()
            .min_w_0()
            .h(px(34.))
            .rounded(ITEM_RADIUS)
            .disabled(self.is_processing() || self.tx.is_none())
            .accessibility_label(if archived_total > 0 {
                format!("已归档（{archived_total}）")
            } else {
                "已归档".into()
            })
            .tooltip(if archived_total > 0 {
                format!("已归档会话（{archived_total}）")
            } else {
                "已归档会话".into()
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(surfaces.soft)
                    .child(Icon::new(Asset::Archive).with_size(px(15.)))
                    .when(archived_total > 0, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(-5.))
                                .right(px(-9.))
                                .px(px(3.5))
                                .rounded_full()
                                .bg(surfaces.tint)
                                .border_1()
                                .border_color(surfaces.accent_edge)
                                .text_size(px(9.))
                                .line_height(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().ring)
                                .child(archived_badge),
                        )
                    }),
            )
            .on_click(cx.listener(|s, _, w, cx| s.click(Click::Form(Form::AllArchives), w, cx)));

        let shortcuts_trigger = Button::new("sidebar-shortcuts-trigger")
            .ghost()
            .w_full()
            .h(px(34.))
            .rounded(ITEM_RADIUS)
            .accessibility_label("快捷键一览")
            .tooltip("快捷键一览")
            .child(footer_icon(Asset::Keyboard));

        let shortcuts_popover = Popover::new("sidebar-shortcuts")
            .anchor(Anchor::BottomLeft)
            .offset(px(6.))
            .p_0()
            .w(px(384.))
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow)
            .trigger_style(StyleRefinement::default().flex_1().min_w_0())
            .trigger(shortcuts_trigger)
            .content(move |_, _, cx| {
                if let Some(workspace) = weak_shortcuts.upgrade() {
                    workspace.read(cx).shortcuts_popover_panel(cx)
                } else {
                    div()
                }
            });

        col()
            .flex_shrink_0()
            .pt_2()
            .gap_1p5()
            .child(div().h(px(1.)).mx_2().bg(surfaces.line))
            .child(
                row()
                    .w_full()
                    .gap_1()
                    .child(settings_btn)
                    .child(quota_popover)
                    .child(archived_btn)
                    .child(shortcuts_popover),
            )
    }

    fn shortcuts_popover_panel(&self, cx: &App) -> Div {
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
                .font_family(MONO)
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
                        .text_xs()
                        .text_color(cx.theme().foreground)
                        .truncate()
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
            shortcut_row("发送消息", send_combos),
            shortcut_row("输入框换行", &[newline_keys]),
            shortcut_row("聚焦聊天输入框", &[&["Ctrl", "L"]]),
            shortcut_row("引用文件 / 上下文 / 命令", &[&["@"], &["#"], &["/"]]),
            shortcut_row("候选弹窗上下选择", &[&["↑"], &["↓"]]),
            shortcut_row("候选弹窗确认 / 关闭", &[&["Enter"], &["Tab"], &["Esc"]]),
            shortcut_row("粘贴图片或文件", &[&["Ctrl", "V"]]),
            shortcut_row("搜索当前会话消息", &[&["Ctrl", "F"]]),
            shortcut_row("搜索下一条 / 上一条", &[&["Enter"], &["Shift", "Enter"]]),
            shortcut_row(
                if self.settings.general.escape_stops_agent {
                    "停止智能体 / 关闭浮层"
                } else {
                    "关闭弹窗与浮层"
                },
                &[&["Esc"]],
            ),
        ];

        let nav_rows = vec![
            shortcut_row("新建会话", &[&["Ctrl", "N"]]),
            shortcut_row("搜索侧栏项目与会话", &[&["Ctrl", "K"]]),
            shortcut_row("添加本地项目", &[&["Ctrl", "O"]]),
            shortcut_row("展开 / 收起左侧栏", &[&["Ctrl", "B"]]),
            shortcut_row("打开 / 返回设置", &[&["Ctrl", ","]]),
            shortcut_row("刷新工作区与 Git 状态", &[&["F5"]]),
        ];

        let panel_rows = vec![
            shortcut_row("切换文件面板", &[&["Ctrl", "1"]]),
            shortcut_row("切换审查（Git 变更）面板", &[&["Ctrl", "2"]]),
            shortcut_row("切换终端面板", &[&["Ctrl", "3"]]),
            shortcut_row("打开并聚焦终端", &[&["F6"]]),
            shortcut_row("面板选择器单键切换", &[&["F"], &["D"], &["T"]]),
            shortcut_row("终端粘贴文本", &[&["Ctrl", "V"], &["Shift", "Ins"]]),
        ];

        col()
            .w_full()
            .p_3()
            .gap_2p5()
            .child(
                row()
                    .w_full()
                    .gap_2()
                    .child(
                        Icon::new(Asset::Keyboard)
                            .with_size(px(15.))
                            .text_color(cx.theme().ring),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child("快捷键一览"),
                    ),
            )
            .child(div().h(px(1.)).bg(surfaces.line))
            .child(
                scroll_edges::VerticalScroll::new(
                    col()
                        .id("shortcuts-popover-list")
                        .gap_2p5()
                        .child(section(Asset::MessageSquare, "会话与输入", chat_rows))
                        .child(section(Asset::Compass, "工作区与导航", nav_rows))
                        .child(section(Asset::PanelRight, "右侧面板与终端", panel_rows)),
                )
                .max_h(px(400.)),
            )
    }

    fn sidebar_row_feedback(
        &self,
        row: Stateful<Div>,
        target: SidebarRow,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme();
        let pressed = self.pressed_sidebar_row == Some(target);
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
        query: &str,
        surfaces: &Surfaces,
        cx: &Context<Self>,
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
                        .any(|s| !s.archived && matches_query(&s.name, query))
            })
            .map(|(idx, _)| idx)
            .collect();
        if !query.is_empty() && !project_matches && matching_workspaces.is_empty() {
            return None;
        }
        let expanded = !query.is_empty() || self.expanded_projects.contains(&index);
        let show_workspaces = expanded && !matching_workspaces.is_empty();
        let header_button = ButtonCustomVariant::new(cx);
        let header = self.sidebar_row_feedback(
            row()
                .id(("project-header", index))
                .group(SharedString::from(format!("project-row-{index}")))
                .rounded(ITEM_RADIUS)
                .pr_1(),
            SidebarRow::Project(index),
            cx,
        );
        Some(
            col()
                .min_w_0()
                .child(
                    header
                        .child(
                            self.sidebar_button(
                                ("project", index),
                                name.clone(),
                                Icon::new(if expanded {
                                    Asset::FolderOpen
                                } else {
                                    Asset::Folder
                                })
                                .with_size(px(17.))
                                .text_color(surfaces.soft),
                                Click::ToggleProject(index),
                                false,
                                cx,
                            )
                            .custom(header_button)
                            .small()
                            .h(px(38.))
                            .flex_1()
                            .min_w_0()
                            .w_auto()
                            .px_2()
                            .rounded(ITEM_RADIUS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .accessibility_label(format!("项目 · {name}"))
                            .tooltip(format!(
                                "{}{name}",
                                if expanded { "收起 " } else { "展开 " }
                            ))
                            .child(
                                Icon::new(if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .with_size(px(13.))
                                .text_color(surfaces.sub),
                            ),
                        )
                        .child(
                            self.toolbar_button(
                                ("new-workspace", index),
                                format!("在 {name} 新建工作区"),
                                IconName::Plus,
                                Click::Form(Form::WorkArea(index)),
                                cx,
                            )
                            .custom(header_button)
                            .small()
                            .size(px(26.))
                            .rounded(px(7.)),
                        ),
                )
                .when(show_workspaces, |group| {
                    let count = matching_workspaces.len();
                    group.child(
                        col()
                            .id(("project-workspaces", index))
                            .role(Role::Group)
                            .aria_label(format!("项目工作区 · {name}"))
                            .ml(px(16.))
                            .pl(px(11.))
                            .mt_0p5()
                            .mb_1p5()
                            .children(matching_workspaces.into_iter().enumerate().map(
                                |(slot, workspace)| {
                                    let is_last = slot + 1 == count;
                                    self.sidebar_workspace(index, workspace, is_last, surfaces, cx)
                                },
                            )),
                    )
                }),
        )
    }

    fn sidebar_conversations(
        &self,
        project: usize,
        slot: usize,
        workspace: &WorkArea,
        query: &str,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let active = self.view.library.session();
        let sessions: Vec<_> = workspace
            .sessions
            .iter()
            .rev()
            .filter(|session| !session.archived && matches_query(&session.name, query))
            .collect();
        let rows = sessions.into_iter().map(|session| {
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
                        .accessibility_label(self.chats.task_label(session))
                        .tooltip(format!(
                            "{} · {} · {}",
                            session.name,
                            session.agent.name(),
                            status.label()
                        ))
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
                                .child(div().flex_1().min_w_0().truncate().child(label))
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
        });
        col()
            .min_h_0()
            .gap_1()
            .child(
                row()
                    .flex_shrink_0()
                    .h(px(30.))
                    .pl_2()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(surfaces.sub)
                            .child("对话"),
                    )
                    .child(
                        self.toolbar_button(
                            "new-conversation",
                            "新建对话",
                            Asset::Plus,
                            Click::NewSession(project, slot),
                            cx,
                        )
                        .small()
                        .size(px(28.))
                        .rounded(px(8.)),
                    ),
            )
            .child(
                col()
                    .on_children_prepainted(cx.processor(|s, _, w, cx| {
                        if let Some(index) = s.reveal_conversation.take() {
                            s.conversation_scroll.scroll_to_item(index);
                            cx.defer_in(w, |_, _, cx| cx.notify());
                        }
                    }))
                    .id("conversation-list")
                    .role(Role::List)
                    .aria_label("对话列表")
                    .gap_0p5()
                    .children(rows),
            )
    }

    fn workspace_group_sessions<'a>(
        &self,
        workspace: &'a WorkArea,
        group: WorkspaceStatusGroup,
    ) -> Vec<(&'a Conversation, SessionStatus)> {
        let mut items: Vec<_> = workspace
            .sessions
            .iter()
            .filter(|session| !session.archived)
            .map(|session| (session, self.chats.session_status(session)))
            .filter(|(_, status)| status_group(*status) == Some(group))
            .collect();
        if group == WorkspaceStatusGroup::Unread {
            items.sort_by_key(|(session, _)| self.chats.unread_at(&session.slug));
        }
        items
    }

    fn sidebar_workspace(
        &self,
        project_index: usize,
        index: usize,
        is_last: bool,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let project = &self.view.library.projects[project_index];
        let workspace = &project.workspaces[index];
        let selected =
            self.view.library.selected == Some(project_index) && project.selected == Some(index);
        let icon = if workspace.worktree.is_some() {
            Asset::GitBranch
        } else {
            Asset::Layers
        };
        let last_name = workspace
            .session()
            .map(|session| session.name.as_str())
            .unwrap_or("工作区");
        let groups = [
            WorkspaceStatusGroup::Pending,
            WorkspaceStatusGroup::Running,
            WorkspaceStatusGroup::Unread,
        ];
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
        let title = Button::new(SharedString::from(workspace.id.clone()))
            .custom(row_button)
            .small()
            .h(WORKSPACE_ROW_HEIGHT)
            .flex_1()
            .min_w_0()
            .w_auto()
            .px_2()
            .rounded(ITEM_RADIUS)
            .disabled(self.is_processing())
            .accessibility_label(format!("工作区 · {}", workspace.name))
            .tooltip(format!(
                "{} · 回到 {}\n{}",
                workspace.name,
                last_name,
                dunce::simplified(workspace.directory(project)).display(),
            ))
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
                    .child(Icon::new(icon).with_size(px(14.)).text_color(if selected {
                        cx.theme().ring
                    } else {
                        surfaces.sub
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(workspace.name.clone()),
                    ),
            )
            .on_click(cx.listener(move |s, _, w, cx| {
                s.click(
                    Click::Run(Command::SelectWorkspace(project_index, index)),
                    w,
                    cx,
                );
            }));

        let can_select = !self.is_processing() && self.tx.is_some();
        let workspace_id = workspace.id.clone();
        let counters = grouped.iter().map(|(group, items)| {
            let count = items.len();
            let expanded = expanded_group == Some(*group);
            let (group_label, fg, bg) = group_meta(*group, surfaces, cx);
            let tip = if count == 1 {
                format!("{group_label} · {}", items[0].0.name)
            } else {
                format!(
                    "{} {} 条{}会话",
                    if expanded { "收起" } else { "展开" },
                    count,
                    group_label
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
        });

        let id = workspace.id.clone();
        let ws_name = workspace.name.clone();
        let weak = cx.weak_entity();
        let actions_button = grouped.is_empty().then(|| {
            let id = id.clone();
            let weak = weak.clone();
            Button::new(SharedString::from(format!("workspace-actions-{id}")))
                .custom(row_button)
                .small()
                .size(px(24.))
                .rounded(px(7.))
                .icon(Asset::Ellipsis)
                .accessibility_label(format!("工作区操作 · {ws_name}"))
                .tooltip("工作区操作")
                .disabled(self.pending_command.is_some() || self.tx.is_none())
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    let item = |label, icon, form: Form| {
                        let weak = weak.clone();
                        PopupMenuItem::new(label)
                            .icon(icon)
                            .on_click(move |_, window, cx| {
                                _ = weak.update(cx, |s, cx| {
                                    s.click(Click::Form(form.clone()), window, cx)
                                });
                            })
                    };
                    menu.item(item(
                        "编辑工作区",
                        Asset::Pencil,
                        Form::EditWorkspace(id.clone()),
                    ))
                    .separator()
                    .item(item(
                        "删除工作区",
                        Asset::Trash,
                        Form::DeleteWorkspace(id.clone()),
                    ))
                })
        });

        let status_list = expanded_group.and_then(|group| {
            let (_, items) = grouped.iter().find(|(g, _)| *g == group)?;
            if items.len() <= 1 {
                return None;
            }
            let list_rows = items.iter().map(|(session, status)| {
                let slug = session.slug.clone();
                let time = (group == WorkspaceStatusGroup::Unread)
                    .then(|| self.chats.unread_at(&slug).map(format_short_time))
                    .flatten();
                Button::new(SharedString::from(format!("status-item-{slug}")))
                    .ghost()
                    .w_full()
                    .h(px(32.))
                    .px_2()
                    .rounded(px(8.))
                    .disabled(!can_select)
                    .tooltip(format!("查看 {}", session.name))
                    .accessibility_label(format!("{} · {}", session.name, status.label()))
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .text_xs()
                            .text_color(surfaces.soft)
                            .child(status_icon(*status, px(14.), cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(session.name.clone()),
                            )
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
                    }))
            });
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

        let id_for_menu = workspace.id.clone();
        let branch_y = WORKSPACE_ROW_HEIGHT / 2.;
        col()
            .relative()
            .min_w_0()
            .when(!is_last, |d| d.pb_1())
            .child(
                div()
                    .absolute()
                    .left(px(-11.))
                    .top_0()
                    .w(px(1.))
                    .bg(surfaces.line)
                    .when(is_last, |d| d.h(branch_y + px(1.)))
                    .when(!is_last, |d| d.bottom_0()),
            )
            .child(
                div()
                    .absolute()
                    .left(px(-10.))
                    .top(branch_y)
                    .w(px(9.))
                    .h(px(1.))
                    .bg(surfaces.line),
            )
            .child(
                self.sidebar_row_feedback(
                    row()
                        .id(("workspace-header", project_index * 1000 + index))
                        .pr_1()
                        .gap(if dense { px(2.) } else { px(4.) })
                        .rounded(ITEM_RADIUS)
                        .border_1()
                        .border_color(if selected {
                            surfaces.accent_edge
                        } else {
                            transparent_black()
                        })
                        .when(selected, |r| r.bg(surfaces.tint))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |s, event, w, cx| {
                                s.show_workspace_menu(
                                    project_index,
                                    index,
                                    &id_for_menu,
                                    event,
                                    w,
                                    cx,
                                );
                            }),
                        ),
                    SidebarRow::Workspace(project_index, index),
                    cx,
                )
                .child(title)
                .children(counters)
                .children(actions_button),
            )
            .children(status_list)
    }

    fn show_workspace_menu(
        &mut self,
        project_index: usize,
        workspace_index: usize,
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
                "新建会话",
                Asset::Plus,
                Click::NewSession(project_index, workspace_index),
            ))
            .item(item(
                "工作区 Bot",
                Asset::Bot,
                Click::Form(Form::Bots(id.clone())),
            ))
            .separator()
            .item(item(
                "编辑工作区",
                Asset::Pencil,
                Click::Form(Form::EditWorkspace(id.clone())),
            ))
            .item(item(
                "删除工作区",
                Asset::Trash,
                Click::Form(Form::DeleteWorkspace(id)),
            ))
        });
    }

    fn next_unread_button(
        &self,
        center_width: f32,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Option<Button> {
        let target = self.chats.next_unread_target(&self.view.library)?;
        let label = if target.same_workspace {
            format!("下一条 · {}", target.session_name)
        } else {
            format!(
                "下一条 · {} / {}",
                target.workspace_name, target.session_name
            )
        };
        let slug = target.slug;
        let tip = if target.same_workspace {
            format!("打开未读会话 · {}", target.session_name)
        } else {
            format!(
                "打开跨工作区未读会话 · {} / {}",
                target.workspace_name, target.session_name
            )
        };
        let label_max_w = next_unread_label_max_width(center_width);
        Some(
            Button::new("next-unread-session")
                .ghost()
                .small()
                .h(px(30.))
                .px_2p5()
                .flex_shrink_0()
                .rounded(px(9.))
                .bg(surfaces.positive.opacity(0.11))
                .border_1()
                .border_color(surfaces.positive.opacity(0.24))
                .disabled(self.is_processing())
                .tooltip(tip)
                .accessibility_label(label.clone())
                .child(
                    row()
                        .gap_1p5()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(surfaces.positive_badge_fg)
                        .child(Icon::new(Asset::CircleCheck).with_size(px(14.)))
                        .child(div().max_w(px(label_max_w)).truncate().child(label))
                        .child(Icon::new(Asset::ChevronRight).with_size(px(12.))),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.click(Click::Run(Command::SelectSession(slug.clone())), w, cx);
                })),
        )
    }

    pub(super) fn standalone_session_strip(&self, center_width: f32, cx: &Context<Self>) -> Div {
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
                d.child(
                    row()
                        .gap_2()
                        .min_w_0()
                        .text_sm()
                        .text_color(surfaces.tab_active_fg)
                        .child(agent_icon(session.agent, cx).with_size(px(15.)))
                        .child(div().truncate().child(session.name.clone())),
                )
            })
            .child(div().flex_1())
            .children(self.next_unread_button(center_width, &surfaces, cx))
            .when_some(active, |d, session| {
                d.child(self.session_details_button(session, cx))
            })
    }

    pub(super) fn session_tabs(
        &self,
        workspace: &WorkArea,
        center_width: f32,
        cx: &Context<Self>,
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
        let session_items: Vec<_> = workspace
            .sessions
            .iter()
            .filter(|session| !session.archived)
            .map(|session| {
                (
                    session.slug.clone(),
                    self.chats.task_label(session),
                    session.closed,
                )
            })
            .collect();
        let archives = workspace.sessions.len() - session_items.len();
        let has_sessions = !workspace.sessions.is_empty();
        let workspace_id = workspace.id.clone();
        let selected_slug = active.map(|session| session.slug.clone());
        let pending = self.is_processing();
        let weak = cx.weak_entity();
        let session_list = Button::new("session-list")
            .ghost()
            .small()
            .size(px(30.))
            .flex_shrink_0()
            .rounded(px(8.))
            .icon(Asset::ListCollapse)
            .accessibility_label("会话列表")
            .tooltip("会话列表")
            .disabled(pending)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let item = |(slug, label, _): &(String, String, bool)| {
                    let checked = selected_slug.as_ref() == Some(slug);
                    let slug = slug.clone();
                    let weak = weak.clone();
                    PopupMenuItem::new(label.clone())
                        .checked(checked)
                        .on_click(move |_, w, cx| {
                            _ = weak.update(cx, |s, cx| {
                                s.click(Click::Run(Command::SelectSession(slug.clone())), w, cx);
                            });
                        })
                };
                menu = menu.scrollable(true).max_h(px(320.));
                for entry in session_items.iter().filter(|(_, _, closed)| !closed) {
                    menu = menu.item(item(entry));
                }
                let mut closed = session_items
                    .iter()
                    .filter(|(_, _, closed)| *closed)
                    .peekable();
                if closed.peek().is_some() {
                    menu = menu.item(menu_section("已关闭的标签"));
                    for entry in closed {
                        menu = menu.item(item(entry));
                    }
                }
                if archives > 0 {
                    if !session_items.is_empty() {
                        menu = menu.separator();
                    }
                    let weak = weak.clone();
                    let id = workspace_id.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("已归档 ({archives})"))
                            .icon(Asset::Inbox)
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |workspace, cx| {
                                    workspace.click(
                                        Click::Form(Form::Archives(id.clone())),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                menu
            });

        let next_unread = self.next_unread_button(center_width, &surfaces, cx);
        let open_sessions: Vec<_> = workspace.open_sessions().collect();
        let open_count = open_sessions.len();
        let active_index = active.and_then(|selected| {
            open_sessions
                .iter()
                .position(|session| session.slug == selected.slug)
        });
        let measured_strip_w = f32::from(self.session_tab_scroll.bounds().size.width);
        let reserved_right = 24.0
            + 34.0
            + if active.is_some() { 36.0 } else { 0.0 }
            + if has_sessions { 36.0 } else { 0.0 }
            + if next_unread.is_some() {
                next_unread_label_max_width(center_width) + 54.0
            } else {
                0.0
            };
        let estimated_strip_w = (center_width - reserved_right).max(80.0);
        let tab_max_w = compute_tab_max_width(if measured_strip_w > 1.0 {
            measured_strip_w
        } else {
            estimated_strip_w
        });

        let tab_strip = BaseTabs::new(SharedString::from(format!("session-tabs-{}", workspace.id)))
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&self.session_tab_scroll)
            .children(open_sessions.into_iter().enumerate().map(|(i, session)| {
                let slug = session.slug.clone();
                let selected = active.is_some_and(|s| s.slug == slug);
                let status = self.chats.session_status(session);
                let show_status = shows_session_status_icon(status);
                let icon: AnyElement = if show_status {
                    status_icon(status, px(14.), cx)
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
                let compact_tab = tab_max_w < 124.0;
                BaseTab::new(SharedString::from(format!("session-tab-{slug}")))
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
                            .xsmall()
                            .size(px(18.))
                            .flex_shrink_0()
                            .rounded(px(4.))
                            .icon(
                                Icon::new(IconName::Close)
                                    .with_size(px(11.))
                                    .text_color(surfaces.mut_fg),
                            )
                            .accessibility_label(format!("关闭标签 · {}", session.name))
                            .tooltip(format!("关闭标签 · {}", session.name))
                            .disabled(pending)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(Click::CloseSession(close_slug.clone()), w, cx);
                            })),
                    )
            }));

        let reveal_workspace = workspace.id.clone();
        let reveal_slug = active.map(|session| session.slug.clone());
        let reveal_open = open_count;
        let reveal_index = active_index;
        row()
            .h(STRIP_HEIGHT)
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px_3()
            .gap_1p5()
            .border_b_1()
            .border_color(surfaces.line)
            .on_children_prepainted(cx.processor(move |s, _, window, cx| {
                let viewport_px =
                    f32::from(s.session_tab_scroll.bounds().size.width).round() as i32;
                let current = SessionTabReveal {
                    workspace_id: reveal_workspace.clone(),
                    active_slug: reveal_slug.clone(),
                    open_count: reveal_open,
                    viewport_px,
                };
                if s.session_tab_reveal != current {
                    if s.session_tab_reveal.workspace_id != current.workspace_id {
                        s.session_tab_scroll.set_offset(point(px(0.), px(0.)));
                    }
                    s.session_tab_reveal = current;
                    if let Some(index) = reveal_index {
                        s.session_tab_scroll.scroll_to_item(index);
                    }
                    cx.defer_in(window, |_, _, cx| cx.notify());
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
                            .accessibility_label("新建会话（Ctrl+N）")
                            .tooltip("新建会话（Ctrl+N）")
                            .disabled(pending)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(Click::NewSession(project, workspace_index), w, cx);
                            })),
                    ),
            )
            .children(next_unread)
            .when_some(active, |r, session| {
                r.child(self.session_details_button(session, cx))
            })
            .when(has_sessions, |r| r.child(session_list))
    }

    fn show_session_menu(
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
        let session_id = self.chats.session_id(session);
        let tab_close_targets = if is_tab {
            self.view
                .library
                .session_workspace(slug)
                .map(|(_, workspace, _)| {
                    let open_tabs: Vec<&Conversation> =
                        workspace.sessions.iter().filter(|s| s.is_open()).collect();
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
        let slug_owned = slug.to_owned();
        let is_active = self
            .view
            .library
            .session()
            .is_some_and(|active| active.slug == slug);
        self.show_menu_at(event.position, window, cx, move |menu| {
            menu.item(item(
                "重命名会话",
                Asset::Pencil,
                Click::Form(Form::RenameSession(slug_owned.clone(), name.clone())),
            ))
            .when(is_active, |menu| {
                menu.item(item(
                    "搜索对话消息 (Ctrl+F)",
                    Asset::Search,
                    Click::Chat(ChatAction::ToggleSearch),
                ))
            })
            .item(item(
                "导出 Markdown",
                Asset::Download,
                Click::Chat(ChatAction::ExportMarkdown(slug_owned.clone())),
            ))
            .when_some(session_id, |menu, id| {
                menu.item(
                    PopupMenuItem::new("复制会话 ID")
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
                            "关闭当前",
                            Asset::X,
                            Click::CloseSession(slug_owned.clone()),
                        ))
                        .item(
                            item(
                                "关闭其他",
                                Asset::CopyX,
                                Click::CloseSessions(other_slugs, Some(slug_owned.clone())),
                            )
                            .disabled(!has_other),
                        )
                        .item(
                            item(
                                "关闭全部",
                                Asset::SquareX,
                                Click::CloseSessions(all_slugs, None),
                            )
                            .disabled(!has_all),
                        )
                        .item(
                            item(
                                "关闭空闲",
                                Asset::BrushCleaning,
                                Click::CloseSessions(idle_slugs, None),
                            )
                            .disabled(!has_idle),
                        )
                },
            )
            .separator()
            .item(item(
                "归档会话",
                Asset::Archive,
                Click::Run(Command::Archive(slug_owned.clone(), true)),
            ))
            .item(item(
                "删除会话",
                Asset::Trash,
                Click::Form(Form::Delete(slug_owned, name)),
            ))
        })
    }

    pub(super) fn archived_sessions(&self, workspace_id: Option<&str>, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let archived: Vec<(&crate::store::Project, &WorkArea, &Conversation)> = self
            .view
            .library
            .workspaces()
            .filter(|(_, ws)| workspace_id.is_none_or(|id| ws.id == id))
            .flat_map(|(project, ws)| {
                ws.sessions
                    .iter()
                    .filter(|s| s.archived)
                    .map(move |s| (project, ws, s))
            })
            .collect();
        col()
            .gap_3()
            .p_4()
            .rounded(px(14.))
            .bg(surfaces.card)
            .border_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .justify_between()
                    .child(heading("已归档会话"))
                    .child(self.button(
                        "close-archives",
                        "返回会话",
                        Click::Cancel,
                        self.is_processing(),
                        cx,
                    )),
            )
            .when(archived.is_empty(), |d| {
                d.child(hint("当前没有已归档的会话。", cx))
            })
            .children(archived.into_iter().map(|(project, ws, session)| {
                let scope_label = if workspace_id.is_some() {
                    session.name.clone()
                } else if project.scratch {
                    format!("对话 · {}", session.name)
                } else {
                    format!("{} / {} · {}", project.name(), ws.name, session.name)
                };
                row()
                    .gap_1()
                    .child(
                        div().flex_1().min_w_0().child(
                            self.sidebar_button(
                                SharedString::from(format!("restore-{}", session.slug)),
                                scope_label,
                                agent_icon(session.agent, cx),
                                Click::Run(Command::Archive(session.slug.clone(), false)),
                                false,
                                cx,
                            )
                            .accessibility_label(format!("重新打开 · {}", session.name)),
                        ),
                    )
                    .child(
                        self.toolbar_button(
                            SharedString::from(format!("delete-{}", session.slug)),
                            format!("删除 · {}", session.name),
                            gpui::assets::IconName::Trash,
                            Click::Form(Form::Delete(session.slug.clone(), session.name.clone())),
                            cx,
                        )
                        .small(),
                    )
            }))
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
                let result = load
                    .await
                    .map_err(|error| format!("无法读取已有工作树（{error:#}）"));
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
            ("编辑工作区", "edit-workspace", "保存修改")
        } else {
            ("新建工作区", "create-workspace", "创建工作区")
        };
        let label = match &self.checkout {
            Checkout::Project => "项目目录".to_owned(),
            Checkout::NewWorktree => "新建工作树".to_owned(),
            Checkout::ExistingWorktree(dir) => dir
                .file_name()
                .unwrap_or(dir.as_os_str())
                .to_string_lossy()
                .into_owned(),
        };
        let current = self.checkout.clone();
        let available = self.worktree_choices.clone();
        let weak = cx.weak_entity();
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
            .accessibility_label("选择工作区目录")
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
                    .item(item(PopupMenuItem::new("项目目录"), Checkout::Project))
                    .item(item(
                        PopupMenuItem::new("新建工作树（从当前 HEAD）"),
                        Checkout::NewWorktree,
                    ));
                match &available {
                    None => menu.separator().label("正在读取已有工作树…"),
                    Some(Err(error)) => menu.separator().label(error.clone()),
                    Some(Ok(worktrees)) if !worktrees.is_empty() => {
                        menu = menu.item(menu_section("已有工作树"));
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
                                            let full_label = full_label.clone();
                                            Tooltip::element(move |_, _| {
                                                div()
                                                    .w(px(400.))
                                                    .whitespace_normal()
                                                    .child(full_label.clone())
                                            })
                                            .build(window, cx)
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
            .rounded(px(14.))
            .bg(Surfaces::new(cx).card)
            .border_1()
            .border_color(cx.theme().border)
            .child(heading(title))
            .child(hint(project.name(), cx).truncate())
            .child(
                col().gap_1p5().child(hint("名称", cx)).child(
                    Input::new(&self.workspace_name)
                        .bg(field_fill)
                        .h(px(ACTION_HEIGHT))
                        .aria_label("工作区名称")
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
                        .child(hint("工作目录", cx))
                        .child(div().child(path.to_string()))
                        .child(hint("已有会话使用此工作目录。", cx))
                } else {
                    col()
                        .gap_1p5()
                        .child(hint("工作目录", cx))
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
                        "取消",
                        Click::Cancel,
                        self.is_processing(),
                        cx,
                    ))
                    .child(self.action(save_id, save_label, Click::Save, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SessionStatus, WorkspaceStatusGroup, compute_tab_max_width, is_idle_session_status,
        next_unread_label_max_width, shows_session_status_icon, status_group,
    };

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
    fn tab_and_next_unread_widths_adapt_to_narrow_viewports() {
        assert_eq!(compute_tab_max_width(400.0), 196.0);
        assert_eq!(compute_tab_max_width(120.0), 120.0);
        assert_eq!(compute_tab_max_width(40.0), 80.0);
        assert_eq!(compute_tab_max_width(0.0), 196.0);
        assert!(next_unread_label_max_width(360.0) < next_unread_label_max_width(500.0));
        assert!(next_unread_label_max_width(500.0) < next_unread_label_max_width(700.0));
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
}
