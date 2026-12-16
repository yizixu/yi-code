use super::*;
use crate::store::Conversation;
use gpui::assets::IconName as Asset;

impl Workspace {
    pub(super) fn side_chat_panel(&self, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let archived = self.panels.show_archived_chats;
        let library = &self.view.library;
        let current = library.workspace().map(|w| &w.id);
        let mut workspaces: Vec<_> = library.workspaces().collect();
        workspaces.sort_by_key(|(_, w)| Some(&w.id) != current);
        let mut list = col()
            .id(("side-chats", archived as usize))
            .role(Role::List)
            .aria_label("侧聊列表")
            .px_2p5()
            .pb_3()
            .gap_1();
        let mut count = 0;
        for (project, workspace) in workspaces {
            let sessions = workspace
                .sessions
                .iter()
                .rev()
                .filter(|s| s.side_chat && s.archived == archived);
            for (index, session) in sessions.enumerate() {
                if index == 0 {
                    let label = if project.scratch {
                        project.name()
                    } else {
                        format!("{} / {}", project.name(), workspace.name)
                    };
                    list = list.child(
                        div()
                            .flex_shrink_0()
                            .px_2()
                            .pt_2()
                            .pb_1()
                            .text_xs()
                            .text_color(surfaces.sub)
                            .truncate()
                            .child(label),
                    );
                }
                list = list.child(self.side_chat_row(session, &surfaces, cx));
                count += 1;
            }
        }
        let title = if archived { "已归档" } else { "侧聊" };
        let toggle = if archived {
            "返回侧聊"
        } else {
            "已归档"
        };
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                row()
                    .flex_shrink_0()
                    .justify_between()
                    .px_4()
                    .pt_3()
                    .pb_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{title} · {count}")),
                    )
                    .child(
                        Button::new("side-chat-archive-toggle")
                            .ghost()
                            .xsmall()
                            .icon(if archived {
                                Asset::ArrowLeft
                            } else {
                                Asset::Archive
                            })
                            .label(toggle)
                            .accessibility_label(if archived {
                                "返回侧聊"
                            } else {
                                "查看已归档侧聊"
                            })
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.panels.show_archived_chats = !archived;
                                cx.notify();
                            })),
                    ),
            )
            .when(count == 0, |d| {
                d.child(
                    col()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(
                            Icon::new(Asset::MessageSquare)
                                .with_size(px(22.))
                                .text_color(surfaces.mut_fg),
                        )
                        .child(hint(
                            if archived {
                                "暂无已归档侧聊"
                            } else {
                                "通过 CLI 新建的会话会显示在这里"
                            },
                            cx,
                        )),
                )
            })
            .when(count > 0, |d| {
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
        let preview = self
            .chats
            .side_chat_preview(&slug)
            .unwrap_or_else(|| session.agent.name().to_owned());
        let open = if archived {
            Command::Archive(slug.clone(), false)
        } else {
            Command::SelectSession(slug.clone())
        };
        let label = if archived {
            format!("恢复侧聊 · {}", session.name)
        } else {
            format!("侧聊 · {}", session.name)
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
            .tooltip(format!("{} · {}", session.name, session.agent.name()))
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
                            .child(preview),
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
                        .accessibility_label(format!("删除侧聊 · {name}"))
                        .tooltip("删除侧聊")
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.confirm_delete_sessions(
                                vec![slug.clone()],
                                format!("删除侧聊「{name}」？"),
                                "将永久删除会话记录和协助结果。".into(),
                                w,
                                cx,
                            );
                        })),
                )
            })
    }
}
