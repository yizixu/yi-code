use super::acp_chat::SessionStatus;
use super::*;
use crate::store::Conversation;
use gpui::assets::IconName as Asset;
use std::collections::HashMap;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum CollaborationView {
    #[default]
    Current,
    All,
    Archived,
}

impl Workspace {
    pub(super) fn collaboration_counts(&self) -> (usize, usize, bool) {
        let mut active = 0;
        let mut pending = 0;
        let mut unread = false;
        let targets = self.chats.collaboration_targets(None);
        for session in self
            .view
            .library
            .sessions()
            .filter(|s| !s.archived && (s.side_chat || targets.contains(s.slug.as_str())))
        {
            match self.chats.session_status(session) {
                SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
                    pending += 1
                }
                SessionStatus::Running | SessionStatus::Connecting | SessionStatus::Queued => {
                    active += 1
                }
                SessionStatus::Unread => unread = true,
                _ => {}
            }
        }
        (active + pending, pending, unread)
    }

    pub(super) fn open_collaboration(
        &mut self,
        view: CollaborationView,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panels.collaboration_view = view;
        self.click(Click::SideTab(SideTab::SideChat), w, cx);
    }

    pub(super) fn side_chat_panel(&self, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let library = &self.view.library;
        let selected = library.session();
        let current = selected.map(|s| s.slug.as_str());
        let view =
            if selected.is_none() && self.panels.collaboration_view == CollaborationView::Current {
                CollaborationView::All
            } else {
                self.panels.collaboration_view
            };
        let archived = view == CollaborationView::Archived;
        let targets = self
            .chats
            .collaboration_targets(if view == CollaborationView::Current {
                current
            } else {
                None
            });
        let mut groups: HashMap<Option<&str>, Vec<&Conversation>> = HashMap::new();
        let mut parents = HashMap::new();
        for session in library.sessions() {
            parents.insert(session.slug.as_str(), session);
            let target = targets.contains(session.slug.as_str());
            if session.archived != archived || !(session.side_chat || target) {
                continue;
            }
            let parent = session.helper_for.as_deref();
            if view == CollaborationView::Current
                && parent != current
                && !target
                && !selected.is_some_and(|s| parent.is_some() && parent == s.helper_for.as_deref())
            {
                continue;
            }
            let group = if target && view == CollaborationView::Current {
                current
            } else {
                parent
            };
            groups.entry(group).or_default().push(session);
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        for (_, items) in &mut groups {
            items.reverse();
            items.sort_by_key(|s| self.chats.session_status(s));
        }
        groups.sort_by_key(|(parent, items)| {
            let first = self.chats.session_status(items[0]);
            (
                first > SessionStatus::Question,
                *parent != current,
                parent.is_none(),
                first,
                *parent,
            )
        });
        let mut list = col()
            .id(("side-chats", view as usize))
            .role(Role::List)
            .aria_label("协作会话列表")
            .px_2p5()
            .pb_3()
            .gap_1();
        let empty = groups.is_empty();
        for (parent, items) in groups {
            let source = parent.and_then(|id| parents.get(id).copied());
            let title = match (source, parent) {
                (Some(s), _) => s.name.as_str(),
                (_, None) => "独立会话",
                _ => "发起会话已移除",
            };
            let header = row()
                .px_2()
                .min_w_0()
                .gap_1p5()
                .pt_2()
                .pb_1()
                .text_xs()
                .text_color(surfaces.sub)
                .child(
                    Icon::new(if parent.is_some() {
                        Asset::GitBranch
                    } else {
                        Asset::MessageSquare
                    })
                    .with_size(px(13.)),
                )
                .child(div().min_w_0().flex_1().truncate().child(title.to_owned()))
                .child(items.len().to_string());
            list = list.child(header.when_some(
                source.filter(|s| !s.archived && Some(s.slug.as_str()) != current),
                |d, s| {
                    let slug = s.slug.clone();
                    d.child(
                        Button::new(SharedString::from(format!("collab-origin-{slug}")))
                            .ghost()
                            .size(px(20.))
                            .icon(Asset::ArrowUpRight)
                            .accessibility_label(format!("打开发起会话 · {title}"))
                            .tooltip("打开发起会话")
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(Click::Run(Command::SelectSession(slug.clone())), w, cx)
                            })),
                    )
                },
            ));
            list = list.children(
                items
                    .into_iter()
                    .map(|session| self.side_chat_row(session, &surfaces, cx)),
            );
        }
        let tabs = [
            (CollaborationView::Current, "当前会话"),
            (CollaborationView::All, "全部"),
            (CollaborationView::Archived, "已归档"),
        ];
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                row()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .gap_1()
                    .flex_shrink_0()
                    .children(tabs.map(|(filter, title)| {
                        Button::new(("collab-filter", filter as usize))
                            .ghost()
                            .small()
                            .flex_1()
                            .px_1()
                            .label(title)
                            .accessibility_label(format!("协作 · {title}"))
                            .selected(view == filter)
                            .disabled(filter == CollaborationView::Current && current.is_none())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.panels.collaboration_view = filter;
                                cx.notify();
                            }))
                    })),
            )
            .when(empty, |d| {
                d.child(
                    col()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(
                            Icon::new(Asset::Network)
                                .with_size(px(22.))
                                .text_color(surfaces.mut_fg),
                        )
                        .child(hint(
                            match view {
                                CollaborationView::Current => "当前会话暂无协作任务",
                                CollaborationView::All => "暂无协作会话",
                                CollaborationView::Archived => "暂无已归档协作",
                            },
                            cx,
                        )),
                )
            })
            .when(!empty, |d| {
                d.child(scroll_edges::VerticalScroll::new(list).flex_1().scrollbar())
            })
    }

    fn side_chat_row(
        &self,
        session: &Conversation,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let slug = session.slug.clone();
        let archived = session.archived;
        let selected = self.view.library.session().is_some_and(|s| s.slug == slug);
        let status = self.chats.session_status(session);
        let identity = self.collaboration_identity(session);
        let preview = self.chats.side_chat_preview(&slug);
        let open = if archived {
            Command::Archive(slug.clone(), false)
        } else {
            Command::SelectSession(slug.clone())
        };
        let label = if archived {
            format!("恢复协作 · {}", session.name)
        } else {
            format!("协作会话 · {}", session.name)
        };
        let button = Button::new(SharedString::from(format!("side-chat-{slug}")))
            .ghost()
            .w_full()
            .h(px(58.))
            .px_2()
            .rounded(px(10.))
            .border_1()
            .border_color(if selected {
                surfaces.accent_edge
            } else {
                transparent_black()
            })
            .when(selected, |b| b.bg(surfaces.tint))
            .accessibility_label(label)
            .disabled(self.is_processing())
            .when(!self.is_processing(), |b| b.cursor_pointer())
            .tooltip(format!(
                "{} · {}",
                session.name,
                preview.as_deref().unwrap_or(&identity)
            ))
            .on_click(cx.listener(move |s, _, w, cx| s.click(Click::Run(open.clone()), w, cx)))
            .child(
                col()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .child(
                                agent_icon(session.agent, cx)
                                    .with_size(px(15.))
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(session.name.clone()),
                            )
                            .when(!archived, |r| {
                                r.child(
                                    row()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .child(navigation::status_icon(status, px(12.), cx))
                                        .child(hint(status.label(), cx)),
                                )
                            })
                            .when(archived, |r| {
                                r.child(
                                    Icon::new(Asset::RotateCcw)
                                        .with_size(px(13.))
                                        .text_color(surfaces.sub),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_xs()
                            .text_color(surfaces.sub)
                            .truncate()
                            .child(identity),
                    ),
            );
        row()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .gap_1()
            .when(!archived, |r| {
                r.on_mouse_down(
                    MouseButton::Right,
                    cx.listener({
                        let slug = slug.clone();
                        move |s, e, w, cx| s.show_session_menu(&slug, false, e, w, cx)
                    }),
                )
            })
            .child(div().flex_1().min_w_0().child(button))
            .when(archived, |r| {
                let name = session.name.clone();
                r.child(
                    Button::new(SharedString::from(format!("delete-side-chat-{slug}")))
                        .ghost()
                        .xsmall()
                        .icon(Asset::Trash)
                        .accessibility_label(format!("删除协作会话 · {name}"))
                        .tooltip("删除协作会话")
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.confirm_delete_sessions(
                                vec![slug.clone()],
                                format!("删除协作会话「{name}」？"),
                                "将永久删除会话记录和协助结果。".into(),
                                w,
                                cx,
                            );
                        })),
                )
            })
    }
}
