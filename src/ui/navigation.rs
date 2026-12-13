use super::acp_chat::SessionStatus;
use super::*;
use crate::store::WorkArea;
use gpui::{
    assets::IconName as Asset,
    component::{
        spinner::Spinner,
        tab::{Tab, TabBar},
    },
};

const SIDEBAR_INSET: Pixels = px(6.);
const GROUP_RADIUS: Pixels = px(8.);
const GROUP_BORDER: Pixels = px(1.);
const ITEM_INSET: Pixels = px(2.);
const ITEM_RADIUS: Pixels = px(5.);
const WORKSPACE_INDENT: Pixels = px(8.);
const WORKSPACE_ROW_HEIGHT: Pixels = px(30.);
const CONVERSATION_ROW_HEIGHT: Pixels = px(28.);
const SESSION_STRIP_RADIUS: Pixels = px(4.);
const SESSION_STRIP_MARGIN: Pixels = px(4.);
const SESSION_STRIP_PADDING: Pixels = px(2.);
const SESSION_STRIP_BORDER: Pixels = px(1.);
const SESSION_ICON_SIZE: Pixels = px(14.);
const SESSION_GAP: Pixels = px(3.);
const SESSION_WIDTH: Pixels = px(38.);
const SESSION_MORE_WIDTH: Pixels = px(26.);
const SESSION_MORE_DIGIT_WIDTH: Pixels = px(9.);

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

fn group_surface(cx: &App) -> Hsla {
    let theme = cx.theme();
    if theme.is_dark() {
        theme.foreground.opacity(0.035)
    } else {
        gpui::white().opacity(0.28)
    }
}

fn selection_marker(row_height: Pixels, cx: &App) -> Div {
    div()
        .absolute()
        .top_0()
        .left(px(2.))
        .h(row_height)
        .flex()
        .items_center()
        .child(
            div()
                .w(px(2.))
                .h(px(14.))
                .rounded_full()
                .bg(cx.theme().ring),
        )
}

fn status_icon(status: SessionStatus, cx: &App) -> AnyElement {
    let surfaces = Surfaces::new(cx);
    let muted = cx.theme().muted_foreground;
    let (icon, color) = match status {
        SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
            (Asset::CircleAlert, surfaces.warning)
        }
        SessionStatus::Running | SessionStatus::Connecting => {
            return Spinner::new()
                .icon(Icon::new(Asset::LoaderCircle))
                .with_size(SESSION_ICON_SIZE)
                .color(cx.theme().foreground)
                .into_any_element();
        }
        SessionStatus::Queued => (Asset::Clock, muted),
        SessionStatus::Unread => (Asset::CircleCheck, surfaces.positive),
        SessionStatus::Ready => (Asset::CircleCheck, muted),
        SessionStatus::Offline => (Asset::CircleDashed, muted),
    };
    Icon::new(icon)
        .with_size(SESSION_ICON_SIZE)
        .text_color(color)
        .into_any_element()
}

impl Workspace {
    pub(super) fn sidebar(&self, width: f32, cx: &Context<Self>) -> Div {
        let library = &self.view.library;
        let content_width = px(width) - SIDEBAR_INSET * 2.;
        let has_projects = library.projects.iter().any(|project| !project.scratch);
        let mut projects = col().gap_2();
        let mut conversations = None;
        for (index, project) in library.projects.iter().enumerate() {
            if project.scratch {
                conversations =
                    project
                        .workspace()
                        .zip(project.selected)
                        .map(|(workspace, slot)| {
                            self.sidebar_conversations(index, slot, workspace, cx)
                        });
                continue;
            }
            projects = projects.child(self.sidebar_project(index, content_width, cx));
        }
        let has_conversations = conversations.is_some();
        col()
            .w(px(width))
            .min_h_0()
            .flex_shrink_0()
            .rounded_md()
            .overflow_hidden()
            .bg(Surfaces::new(cx).sidebar)
            .pt_2()
            .child(
                col()
                    .flex_1()
                    .min_h_0()
                    .px(SIDEBAR_INSET)
                    .children(
                        conversations.map(|list| {
                            list.max_h(relative(if has_projects { 0.55 } else { 0.90 }))
                        }),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_h_0()
                            .when(has_conversations, |d| d.mt_3())
                            .gap_0p5()
                            .child(
                                row()
                                    .flex_shrink_0()
                                    .justify_between()
                                    .pl(NAV_ROW_INSET)
                                    .child(hint("项目", cx))
                                    .child(
                                        self.toolbar_button(
                                            "add",
                                            "添加项目（Ctrl+O）",
                                            Asset::FolderPlus,
                                            Click::Form(Form::Project),
                                            cx,
                                        )
                                        .small(),
                                    ),
                            )
                            .child(
                                scroll_edges::VerticalScroll::new(
                                    col().id("project-scroll").child(projects).when(
                                        !has_projects,
                                        |d| {
                                            d.child(
                                                div()
                                                    .pl(NAV_ROW_INSET)
                                                    .child(hint("尚未添加项目", cx)),
                                            )
                                        },
                                    ),
                                )
                                .track_scroll(&self.left_sidebar_scroll)
                                .flex_1(),
                            ),
                    ),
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

    fn sidebar_project(&self, index: usize, width: Pixels, cx: &Context<Self>) -> Div {
        let project = &self.view.library.projects[index];
        let name = project.name();
        let expanded = self.expanded_projects.contains(&index);
        let show_workspaces = expanded && !project.workspaces.is_empty();
        let theme = cx.theme();
        let border = theme.foreground.opacity(0.12);
        let header_button = ButtonCustomVariant::new(cx);
        let header = self.sidebar_row_feedback(
            row()
                .id(("project-header", index))
                .rounded(GROUP_RADIUS - GROUP_BORDER)
                .when(show_workspaces, |header| header.rounded_b(px(0.)))
                .pr_0p5(),
            SidebarRow::Project(index),
            cx,
        );
        col()
            .rounded(GROUP_RADIUS)
            .border(GROUP_BORDER)
            .border_color(border)
            .bg(group_surface(cx))
            .child(
                header
                    .child(
                        self.sidebar_button(
                            ("project", index),
                            name.clone(),
                            if expanded {
                                IconName::FolderOpen
                            } else {
                                IconName::Folder
                            },
                            Click::ToggleProject(index),
                            false,
                            cx,
                        )
                        .custom(header_button)
                        .small()
                        .h_8()
                        .flex_1()
                        .min_w_0()
                        .w_auto()
                        .pl(NAV_ROW_INSET - GROUP_BORDER)
                        .pr_1()
                        .rounded(GROUP_RADIUS - GROUP_BORDER)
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
                            .with_size(px(12.))
                            .text_color(theme.muted_foreground),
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
                        .small(),
                    ),
            )
            .when(show_workspaces, |group| {
                group.child(
                    col()
                        .id(("project-workspaces", index))
                        .role(Role::Group)
                        .aria_label(format!("项目工作区 · {name}"))
                        .border_t(GROUP_BORDER)
                        .border_color(border)
                        .gap_0p5()
                        .p(ITEM_INSET)
                        .children((0..project.workspaces.len()).map(|workspace| {
                            self.sidebar_workspace(
                                index,
                                workspace,
                                width - (GROUP_BORDER + ITEM_INSET) * 2.,
                                cx,
                            )
                        })),
                )
            })
    }

    fn sidebar_conversations(
        &self,
        project: usize,
        slot: usize,
        workspace: &WorkArea,
        cx: &Context<Self>,
    ) -> Div {
        let active = self.view.library.session();
        let theme = cx.theme();
        let surface = group_surface(cx);
        let archives = workspace
            .sessions
            .iter()
            .filter(|session| session.archived)
            .count();
        let sessions = workspace
            .sessions
            .iter()
            .rev()
            .filter(|session| !session.archived)
            .map(|session| {
                let selected = active.is_some_and(|active| active.slug == session.slug);
                let status = self.chats.session_status(session);
                let button = self
                    .sidebar_button(
                        SharedString::from(format!("conversation-{}", session.slug)),
                        session.name.clone(),
                        agent_icon(session.agent, cx).with_size(SESSION_ICON_SIZE),
                        Click::Run(Command::SelectSession(session.slug.clone())),
                        selected,
                        cx,
                    )
                    .small()
                    .h(CONVERSATION_ROW_HEIGHT)
                    .px(NAV_ROW_INSET - GROUP_BORDER - ITEM_INSET)
                    .rounded(ITEM_RADIUS)
                    .when(selected, |button| button.bg(theme.foreground.opacity(0.12)))
                    .accessibility_label(self.chats.task_label(session))
                    .tooltip(format!(
                        "{} · {} · {}",
                        session.name,
                        session.agent.name(),
                        status.label()
                    ))
                    .child(
                        div()
                            .size(SESSION_ICON_SIZE)
                            .flex_shrink_0()
                            .when(status.needs_attention(), |d| {
                                d.child(status_icon(status, cx))
                            }),
                    );
                div()
                    .relative()
                    .flex_shrink_0()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener({
                            let slug = session.slug.clone();
                            move |s, event, w, cx| s.show_session_menu(&slug, event, w, cx)
                        }),
                    )
                    .child(button)
                    .when(selected, |row| {
                        row.child(selection_marker(CONVERSATION_ROW_HEIGHT, cx))
                    })
            });
        col()
            .min_h_0()
            .gap_0p5()
            .child(
                row()
                    .flex_shrink_0()
                    .pl(NAV_ROW_INSET)
                    .gap_1()
                    .child(hint("对话", cx).flex_1())
                    .when(archives > 0, |d| {
                        d.child(
                            self.toolbar_button(
                                "conversation-archives",
                                format!("已归档对话（{archives}）"),
                                Asset::Archive,
                                Click::Form(Form::Archives(workspace.id.clone())),
                                cx,
                            )
                            .small(),
                        )
                    })
                    .child(
                        self.toolbar_button(
                            "new-conversation",
                            "新建对话",
                            Asset::Plus,
                            Click::NewSession(project, slot),
                            cx,
                        )
                        .small(),
                    ),
            )
            .when(archives < workspace.sessions.len(), |section| {
                section.child(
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
                            .aria_label("对话列表")
                            .gap_0p5()
                            .p(ITEM_INSET)
                            .children(sessions),
                    )
                    .track_scroll(&self.conversation_scroll)
                    .rounded(GROUP_RADIUS)
                    .border(GROUP_BORDER)
                    .border_color(theme.foreground.opacity(0.12))
                    .bg(surface),
                )
            })
    }

    fn sidebar_workspace(
        &self,
        project_index: usize,
        index: usize,
        width: Pixels,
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
        let row_button = ButtonCustomVariant::new(cx);
        let title = self
            .sidebar_button(
                SharedString::from(workspace.id.clone()),
                workspace.name.clone(),
                Icon::new(icon),
                Click::Run(Command::SelectWorkspace(project_index, index)),
                selected,
                cx,
            )
            .custom(row_button)
            .small()
            .h(WORKSPACE_ROW_HEIGHT)
            .flex_1()
            .min_w_0()
            .w_auto()
            .rounded(ITEM_RADIUS)
            .pl(NAV_ROW_INSET - GROUP_BORDER - ITEM_INSET + WORKSPACE_INDENT)
            .when(!selected, |button| {
                button.text_color(cx.theme().muted_foreground)
            })
            .accessibility_label(format!("工作区 · {}", workspace.name))
            .tooltip(format!(
                "{}\n{}",
                workspace.name,
                dunce::simplified(workspace.directory(project)).display(),
            ));
        let id = workspace.id.clone();
        let weak = cx.weak_entity();
        let actions = Button::new(SharedString::from(format!("workspace-actions-{id}")))
            .custom(row_button)
            .small()
            .size(px(24.))
            .icon(Asset::Ellipsis)
            .accessibility_label(format!("工作区操作 · {}", workspace.name))
            .tooltip("工作区操作")
            .disabled(self.pending_command.is_some() || self.tx.is_none())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let item = |label, icon, form: Form| {
                    let weak = weak.clone();
                    PopupMenuItem::new(label)
                        .icon(icon)
                        .on_click(move |_, window, cx| {
                            _ = weak
                                .update(cx, |s, cx| s.click(Click::Form(form.clone()), window, cx));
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
            });
        col()
            .relative()
            .min_w_0()
            .rounded(ITEM_RADIUS)
            .bg(cx
                .theme()
                .foreground
                .opacity(if selected { 0.12 } else { 0.045 }))
            .child(
                self.sidebar_row_feedback(
                    row()
                        .id(("workspace-header", index))
                        .pr_1()
                        .rounded(ITEM_RADIUS),
                    SidebarRow::Workspace(project_index, index),
                    cx,
                )
                .child(title)
                .child(actions),
            )
            .children(self.sidebar_sessions(workspace, selected, width, cx))
            .when(selected, |card| {
                card.child(selection_marker(WORKSPACE_ROW_HEIGHT, cx))
            })
    }

    fn sidebar_sessions(
        &self,
        workspace: &WorkArea,
        selected: bool,
        width: Pixels,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let mut sessions: Vec<_> = workspace
            .sessions
            .iter()
            .filter(|session| !session.archived)
            .map(|session| (session, self.chats.session_status(session)))
            .filter(|(_, status)| *status != SessionStatus::Connecting && status.needs_attention())
            .collect();
        if sessions.is_empty() {
            return None;
        }
        let available =
            width - (SESSION_STRIP_MARGIN + SESSION_STRIP_PADDING + SESSION_STRIP_BORDER) * 2.;
        let slot = SESSION_WIDTH + SESSION_GAP;
        let capacity = ((available + SESSION_GAP) / slot) as usize;
        let more_width =
            |count: usize| SESSION_MORE_WIDTH + SESSION_MORE_DIGIT_WIDTH * count.ilog10() as f32;
        let visible = if sessions.len() <= capacity {
            sessions.len()
        } else {
            sessions.sort_by_key(|(_, status)| *status);
            (0..=capacity)
                .rev()
                .find(|&count| {
                    slot * count as f32 + more_width(sessions.len() - count) <= available
                })
                .unwrap_or(0)
        };
        let active = workspace.session().filter(|_| selected);
        let can_select = !self.is_processing() && self.tx.is_some();
        let (shown, more) = sessions.split_at(visible);
        let button_radius = SESSION_STRIP_RADIUS - SESSION_STRIP_PADDING;
        let theme = cx.theme();
        let strip_fill = if theme.is_dark() {
            gpui::black().opacity(0.19)
        } else {
            theme.foreground.opacity(0.055)
        };
        let button_fill = theme.foreground.opacity(0.055);
        let strip = row()
            .id(SharedString::from(format!(
                "sidebar-sessions-{}",
                workspace.id
            )))
            .role(Role::Group)
            .aria_label(format!("{} · 会话列表", workspace.name))
            .mx(SESSION_STRIP_MARGIN)
            .mb_1()
            .p(SESSION_STRIP_PADDING)
            .gap(SESSION_GAP)
            .rounded(SESSION_STRIP_RADIUS)
            .border(SESSION_STRIP_BORDER)
            .border_color(
                theme
                    .foreground
                    .opacity(if theme.is_dark() { 0.20 } else { 0.18 }),
            )
            .bg(strip_fill)
            .children(shown.iter().map(|(session, status)| {
                let slug = session.slug.clone();
                let label = format!(
                    "{} · {} · {}",
                    session.name,
                    session.agent.name(),
                    status.label()
                );
                let current = active.is_some_and(|active| active.slug == slug);
                Button::new(SharedString::from(format!("sidebar-session-{slug}")))
                    .ghost()
                    .xsmall()
                    .h(px(24.))
                    .px_0()
                    .flex_1()
                    .min_w(SESSION_WIDTH)
                    .when(more.is_empty(), |button| button.max_w(px(52.)))
                    .rounded(button_radius)
                    .bg(button_fill)
                    .border_1()
                    .border_color(transparent_black())
                    .selected(current)
                    .when(current, |button| {
                        button
                            .bg(theme.foreground.opacity(0.14))
                            .border_color(theme.foreground.opacity(0.32))
                    })
                    .disabled(!can_select)
                    .tooltip(label.clone())
                    .accessibility_label(label)
                    .child(
                        row()
                            .gap(px(3.))
                            .child(status_icon(*status, cx))
                            .child(agent_icon(session.agent, cx).with_size(SESSION_ICON_SIZE)),
                    )
                    .on_click(cx.listener(move |workspace, _, window, cx| {
                        if !current || workspace.form.is_some() {
                            workspace.click(
                                Click::Run(Command::SelectSession(slug.clone())),
                                window,
                                cx,
                            );
                        }
                    }))
            }));
        if more.is_empty() {
            return Some(strip);
        }
        let label = format!("{} · 另外 {} 个会话", workspace.name, more.len());
        let items: Vec<_> = more
            .iter()
            .map(|(session, status)| {
                (
                    session.slug.clone(),
                    format!("{} · {}", session.name, status.label()),
                    session.agent,
                )
            })
            .collect();
        let weak = cx.weak_entity();
        Some(
            strip.child(
                Button::new(SharedString::from(format!("sidebar-more-{}", workspace.id)))
                    .ghost()
                    .xsmall()
                    .w(more_width(more.len()))
                    .h(px(24.))
                    .px_0()
                    .flex_shrink_0()
                    .rounded(button_radius)
                    .bg(button_fill)
                    .label(format!("+{}", more.len()))
                    .tooltip(label.clone())
                    .accessibility_label(label)
                    .disabled(!can_select)
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, cx| {
                        items.iter().fold(
                            menu.scrollable(true).max_h(px(320.)),
                            |menu, (slug, label, agent)| {
                                let slug = slug.clone();
                                let weak = weak.clone();
                                menu.item(
                                    PopupMenuItem::new(label.clone())
                                        .icon(agent_icon(*agent, cx))
                                        .on_click(move |_, window, cx| {
                                            let _ = weak.update(cx, |workspace, cx| {
                                                workspace.click(
                                                    Click::Run(Command::SelectSession(
                                                        slug.clone(),
                                                    )),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                            },
                        )
                    }),
            ),
        )
    }

    pub(super) fn session_tabs(&self, workspace: &WorkArea, cx: &Context<Self>) -> TabBar {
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
        let selected = active.map(|session| session.slug.clone());
        let pending = self.is_processing();
        let toolbar_button = |id, label, icon: Asset| {
            Button::new(id)
                .ghost()
                .small()
                .size(px(26.))
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
                .disabled(pending)
        };
        let weak = cx.weak_entity();
        let session_list = toolbar_button("session-list", "会话列表", Asset::ChevronDown)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let item = |(slug, label, _): &(String, String, bool)| {
                    let checked = selected.as_ref() == Some(slug);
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
        TabBar::new(SharedString::from(format!("session-tabs-{}", workspace.id)))
            .underline()
            .w_full()
            .min_w_0()
            .h(px(36.))
            .px_3()
            .flex_shrink_0()
            .max_width(px(186.))
            .track_scroll(&self.session_tab_scroll)
            .when_some(
                active.and_then(|selected| {
                    workspace
                        .open_sessions()
                        .position(|s| s.slug == selected.slug)
                }),
                |bar, index| bar.selected_index(index),
            )
            .children(workspace.open_sessions().map(|session| {
                let slug = session.slug.clone();
                let selected = active.is_some_and(|s| s.slug == slug);
                let status = self.chats.session_status(session);
                let show_status = matches!(
                    status,
                    SessionStatus::Running | SessionStatus::Approval | SessionStatus::Question
                );
                let icon = if show_status {
                    status_icon(status, cx)
                } else {
                    agent_icon(session.agent, cx)
                        .with_size(SESSION_ICON_SIZE)
                        .into_any_element()
                };
                Tab::new()
                    .prefix(
                        div().pr_1().child(
                            row()
                                .id(SharedString::from(format!("session-tab-icon-{slug}")))
                                .size(SESSION_ICON_SIZE)
                                .justify_center()
                                .when(show_status, |icon| {
                                    icon.tooltip(move |window, cx| {
                                        Tooltip::new(status.label()).build(window, cx)
                                    })
                                })
                                .child(icon),
                        ),
                    )
                    .label(session.name.clone())
                    .aria_label(self.chats.task_label(session))
                    .disabled(self.is_processing())
                    .when(selected, |t| t.font_weight(FontWeight::MEDIUM))
                    .suffix(
                        self.toolbar_button(
                            SharedString::from(format!("close-tab-{slug}")),
                            format!("关闭标签 · {}", session.name),
                            Icon::new(IconName::Close).text_color(cx.theme().muted_foreground),
                            Click::CloseSession(slug.clone()),
                            cx,
                        )
                        .xsmall(),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener({
                            let slug = slug.clone();
                            move |s, event, w, cx| s.show_session_menu(&slug, event, w, cx)
                        }),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if !selected || s.form.is_some() {
                            s.click(Click::Run(Command::SelectSession(slug.clone())), w, cx);
                        }
                    }))
            }))
            .suffix(
                row()
                    .gap(px(4.))
                    .child(
                        self.toolbar_button(
                            "workspace-bots",
                            "工作区 Bot",
                            Asset::Bot,
                            Click::Form(Form::Bots(workspace.id.clone())),
                            cx,
                        )
                        .label("Bot")
                        .small()
                        .h(px(26.)),
                    )
                    .when(has_sessions, |r| r.child(session_list))
                    .child(
                        toolbar_button("new-session", "新建会话（Ctrl+N）", Asset::Plus).on_click(
                            cx.listener(move |s, _, w, cx| {
                                s.click(Click::NewSession(project, workspace_index), w, cx);
                            }),
                        ),
                    ),
            )
    }

    fn show_session_menu(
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
        let name = session.name.clone();
        let session_id = self.chats.session_id(session);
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
        self.show_menu_at(event.position, window, cx, |menu| {
            menu.item(item(
                "归档会话",
                Asset::Archive,
                Click::Run(Command::Archive(slug.to_owned(), true)),
            ))
            .item(item(
                "删除会话",
                Asset::Trash,
                Click::Form(Form::Delete(slug.to_owned(), name)),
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
        })
    }

    pub(super) fn archived_sessions(&self, workspace_id: &str, cx: &Context<Self>) -> Div {
        col()
            .gap_3()
            .p_4()
            .rounded_lg()
            .bg(Surfaces::new(cx).card)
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
            .children(
                self.view
                    .library
                    .projects
                    .iter()
                    .flat_map(|project| &project.workspaces)
                    .find(|workspace| workspace.id == workspace_id)
                    .into_iter()
                    .flat_map(|w| &w.sessions)
                    .filter(|s| s.archived)
                    .map(|session| {
                        row()
                            .gap_1()
                            .child(
                                div().flex_1().min_w_0().child(
                                    self.sidebar_button(
                                        SharedString::from(format!("restore-{}", session.slug)),
                                        session.name.clone(),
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
                                    Click::Form(Form::Delete(
                                        session.slug.clone(),
                                        session.name.clone(),
                                    )),
                                    cx,
                                )
                                .small(),
                            )
                    }),
            )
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
            .rounded_lg()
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
