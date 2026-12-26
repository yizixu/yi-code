use super::acp_chat::{ChatAction, ChatSurface, SessionStatus};
use super::*;
use crate::store::Conversation;
use gpui::{
    assets::IconName as Asset,
    component::menu::{DropdownMenu, PopupMenuItem},
};
use std::collections::HashMap;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum CollaborationView {
    #[default]
    Current,
    All,
    Archived,
}

fn workspace_sessions(library: &crate::store::Library) -> &[Conversation] {
    library
        .workspace()
        .map_or(&[], |workspace| workspace.sessions.as_slice())
}

fn status_accent_color(status: SessionStatus, surfaces: &Surfaces, cx: &App) -> Hsla {
    match status {
        SessionStatus::Approval | SessionStatus::Question => surfaces.warning,
        SessionStatus::Failed => surfaces.negative,
        SessionStatus::Running | SessionStatus::Connecting | SessionStatus::Queued => {
            cx.theme().ring
        }
        SessionStatus::Unread => surfaces.positive_badge_fg,
        SessionStatus::Ready | SessionStatus::Offline => surfaces.sub,
    }
}

fn status_short_label(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Approval => "待审批",
        SessionStatus::Question => "待回答",
        SessionStatus::Failed => "出错",
        SessionStatus::Running => "运行中",
        SessionStatus::Connecting => "连接中",
        SessionStatus::Queued => "排队中",
        SessionStatus::Unread => "有结果",
        SessionStatus::Ready => "空闲",
        SessionStatus::Offline => "未连接",
    }
}

pub(super) fn format_selection_quote(selected: &str) -> String {
    let trimmed = selected.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let quoted = trimmed
        .lines()
        .map(|line| {
            let line = line.trim_end();
            if line.is_empty() {
                ">".to_owned()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{quoted}\n\n")
}

pub(super) fn merge_selection_quote(existing: &str, selected: &str) -> String {
    let quote = format_selection_quote(selected);
    if quote.is_empty() {
        return existing.to_owned();
    }
    if existing.trim().is_empty() {
        quote
    } else {
        format!("{}\n\n{quote}", existing.trim_end())
    }
}

pub(super) fn selection_session_title(selected: &str) -> String {
    let first = selected
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let cleaned = first.trim_start_matches(['#', '-', '*', '>', ' ']);
    let compact: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = compact.trim();
    if trimmed.is_empty() {
        return "协作提问".to_owned();
    }
    if trimmed.chars().count() > 24 {
        format!("提问 · {}…", trimmed.chars().take(24).collect::<String>())
    } else {
        format!("提问 · {trimmed}")
    }
}

impl Workspace {
    pub(super) fn collaboration_counts(&self) -> (usize, usize, bool) {
        let mut active = 0;
        let mut pending = 0;
        let mut unread = false;
        let targets = self.chats.collaboration_targets(None);
        for session in workspace_sessions(&self.view.library)
            .iter()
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
        self.save_side_chat_draft(cx);
        self.panels.active_side_chat = None;
        self.chats
            .side_input
            .update(cx, |input, cx| input.set_value("", w, cx));
        self.chats.close_popup_for(ChatSurface::Side);
        self.panels.collaboration_view = view;
        self.click(Click::SideTab(SideTab::SideChat), w, cx);
    }

    pub(super) fn show_chat_selection_menu(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = gpui::base::TextSelection::selected_text(window, cx);
        if selected.trim().is_empty() {
            return;
        }
        cx.stop_propagation();
        let active_side = self
            .active_side_chat_session()
            .map(|s| (s.slug.clone(), s.name.clone()));
        let other_sides: Vec<(String, String)> = if active_side.is_none() {
            self.workspace_active_side_chats()
                .into_iter()
                .take(3)
                .map(|s| (s.slug.clone(), s.name.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let can_create = !self.is_processing() && self.view.library.workspace().is_some();
        let weak = cx.weak_entity();
        self.show_menu_at(event.position, window, cx, move |mut menu| {
            if let Some((active_slug, active_name)) = active_side.clone() {
                let ws = weak.clone();
                let sel = selected.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("带入当前协作提问 · {}", short(&active_name, 14)))
                        .icon(Asset::Network)
                        .on_click(move |_, w, cx| {
                            let _ = ws.update(cx, |s, cx| {
                                s.send_selection_to_side_chat(
                                    Some(active_slug.clone()),
                                    sel.clone(),
                                    w,
                                    cx,
                                );
                            });
                        }),
                );
                if can_create {
                    let ws = weak.clone();
                    let sel = selected.clone();
                    menu = menu.item(
                        PopupMenuItem::new("新建协作提问")
                            .icon(Asset::Plus)
                            .on_click(move |_, w, cx| {
                                let _ = ws.update(cx, |s, cx| {
                                    s.send_selection_to_side_chat(None, sel.clone(), w, cx);
                                });
                            }),
                    );
                }
            } else {
                if can_create {
                    let ws = weak.clone();
                    let sel = selected.clone();
                    let label = if other_sides.is_empty() {
                        "带入协作提问"
                    } else {
                        "新建协作提问"
                    };
                    menu = menu.item(PopupMenuItem::new(label).icon(Asset::Network).on_click(
                        move |_, w, cx| {
                            let _ = ws.update(cx, |s, cx| {
                                s.send_selection_to_side_chat(None, sel.clone(), w, cx);
                            });
                        },
                    ));
                }
                for (slug, name) in other_sides {
                    let ws = weak.clone();
                    let sel = selected.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("带入「{}」提问", short(&name, 14)))
                            .icon(Asset::MessageSquare)
                            .on_click(move |_, w, cx| {
                                let _ = ws.update(cx, |s, cx| {
                                    s.send_selection_to_side_chat(
                                        Some(slug.clone()),
                                        sel.clone(),
                                        w,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
            }
            let copy_text = selected.clone();
            menu.separator()
                .item(
                    PopupMenuItem::new("复制")
                        .icon(Asset::Copy)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        }),
                )
        });
    }

    pub(super) fn send_selection_to_side_chat(
        &mut self,
        target_slug: Option<String>,
        selected: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if selected.trim().is_empty() {
            return;
        }
        gpui::base::TextSelection::clear(w, cx);
        if let Some(slug) = target_slug {
            let exists = self
                .view
                .library
                .workspace()
                .and_then(|ws| ws.sessions.iter().find(|s| s.slug == slug))
                .is_some_and(|s| !s.archived && s.side_chat);
            if exists {
                self.open_side_chat_session(&slug, false, w, cx);
                let existing = self.chats.side_input.read(cx).value().to_string();
                let merged = merge_selection_quote(&existing, &selected);
                let focus = !self.settings.open && self.form.is_none();
                self.set_side_input_text(&merged, focus, w, cx);
                cx.notify();
                return;
            }
        }
        if self.pending_command.is_some() || self.tx.is_none() {
            return;
        }
        let Some(workspace_id) = self.view.library.workspace().map(|ws| ws.id.clone()) else {
            self.push_notice(
                notices::NoticeLevel::Error,
                "请先打开一个工作区再发起协作提问。",
                cx,
            );
            return;
        };
        let preferred_agent = self
            .view
            .library
            .session()
            .map(|s| s.agent)
            .unwrap_or(self.agent);
        let Some(agent) = std::iter::once(preferred_agent)
            .chain(std::iter::once(self.agent))
            .chain(Agent::ALL)
            .find(|agent| self.settings.can_use_provider(*agent))
        else {
            self.push_notice(
                notices::NoticeLevel::Error,
                "请在设置中启用可用的供应商。",
                cx,
            );
            return;
        };
        let slug = format!("chat-{}", Uuid::new_v4().simple());
        let title = selection_session_title(&selected);
        let draft = format_selection_quote(&selected);
        self.prefill_side_chat_draft(&slug, &draft, cx);
        self.panels.pending_focus_side_chat = Some(slug.clone());
        self.run(
            Command::CreateSession(
                workspace_id,
                slug.clone(),
                title,
                agent,
                SessionLaunch::CliActive,
            ),
            cx,
        );
        if self.pending_command.is_none() {
            self.panels.pending_focus_side_chat = None;
            self.clear_prefilled_side_chat_draft(&slug, cx);
        }
    }

    fn workspace_active_side_chats(&self) -> Vec<&Conversation> {
        let mut items: Vec<&Conversation> = workspace_sessions(&self.view.library)
            .iter()
            .filter(|session| !session.archived && session.side_chat)
            .collect();
        items.reverse();
        items.sort_by_key(|session| self.chats.session_status(session));
        items
    }

    fn view_session_count(&self, view: CollaborationView) -> usize {
        let library = &self.view.library;
        let selected = library.session();
        let current = selected.map(|s| s.slug.as_str());
        if view == CollaborationView::Current && current.is_none() {
            return 0;
        }
        let archived = view == CollaborationView::Archived;
        let targets = self
            .chats
            .collaboration_targets(if view == CollaborationView::Current {
                current
            } else {
                None
            });
        workspace_sessions(library)
            .iter()
            .filter(|session| {
                let target = targets.contains(session.slug.as_str());
                if session.archived != archived || !(session.side_chat || target) {
                    return false;
                }
                if view == CollaborationView::Current {
                    let parent = session.helper_for.as_deref();
                    parent == current
                        || target
                        || selected
                            .is_some_and(|s| parent.is_some() && parent == s.helper_for.as_deref())
                } else {
                    true
                }
            })
            .count()
    }

    pub(super) fn side_chat_panel(
        &self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Some(session) = self.active_side_chat_session() {
            self.side_chat_detail(session, width, window, cx)
        } else {
            self.side_chat_list(cx)
        }
    }

    fn side_chat_detail(
        &self,
        session: &Conversation,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let busy = self.is_processing();
        let slug = session.slug.clone();
        let name = session.name.clone();
        let status = self.chats.session_status(session);
        let status_color = status_accent_color(status, &surfaces, cx);
        let session_id = self.chats.session_id(session);
        let current_main = self.view.library.session().map(|s| s.slug.as_str());
        let origin = session
            .helper_for
            .as_deref()
            .and_then(|parent_slug| self.view.library.session_workspace(parent_slug))
            .map(|(_, _, parent)| parent);
        let origin_jump = origin
            .filter(|parent| !parent.archived && Some(parent.slug.as_str()) != current_main)
            .map(|parent| (parent.slug.clone(), parent.name.clone()));
        let title_max_w = (width - if origin_jump.is_some() { 284. } else { 254. }).max(64.);

        let siblings = self.workspace_active_side_chats();
        let mut other_pending = false;
        let mut other_unread = false;
        for other in &siblings {
            if other.slug == session.slug {
                continue;
            }
            match self.chats.session_status(other) {
                SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
                    other_pending = true;
                }
                SessionStatus::Unread => other_unread = true,
                _ => {}
            }
        }
        let back_dot = if other_pending {
            Some(surfaces.warning)
        } else if other_unread {
            Some(surfaces.positive_badge_fg)
        } else {
            None
        };

        let switcher_items: Vec<(String, String, &'static str, bool)> = siblings
            .iter()
            .map(|s| {
                let st = self.chats.session_status(s);
                (
                    s.slug.clone(),
                    s.name.clone(),
                    status_short_label(st),
                    s.slug == session.slug,
                )
            })
            .collect();
        let sibling_count = switcher_items.len();

        let switcher_tip = {
            let mut tip = name.clone();
            if let Some(parent) = origin {
                tip.push_str(&format!("\n来自 {}", parent.name));
            }
            if sibling_count > 1 {
                tip.push_str(&format!("\n点击切换其他协作会话（共 {sibling_count} 个）"));
            }
            tip
        };
        let weak_switch = cx.weak_entity();
        let switcher = Button::new(SharedString::from(format!("side-chat-switcher-{slug}")))
            .ghost()
            .small()
            .h(px(28.))
            .px_2()
            .rounded(px(8.))
            .disabled(busy)
            .tooltip(switcher_tip)
            .accessibility_label(format!("切换协作会话 · {name}"))
            .child(
                row()
                    .min_w_0()
                    .gap_1p5()
                    .items_center()
                    .child(
                        agent_icon(session.agent, cx)
                            .with_size(px(14.))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .max_w(px(title_max_w))
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .truncate()
                            .child(name.clone()),
                    )
                    .child(
                        Icon::new(Asset::ChevronDown)
                            .with_size(px(13.))
                            .text_color(surfaces.sub)
                            .flex_shrink_0(),
                    ),
            )
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(280.));
                for (item_slug, item_name, item_status, is_current) in
                    switcher_items.iter().cloned()
                {
                    let weak = weak_switch.clone();
                    let label = format!("{item_name}  ·  {item_status}");
                    menu = menu.item(PopupMenuItem::new(label).checked(is_current).on_click(
                        move |_, w, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.open_side_chat_session(&item_slug, false, w, cx);
                            });
                        },
                    ));
                }
                let weak_back = weak_switch.clone();
                menu.separator().item(
                    PopupMenuItem::new("返回协作列表")
                        .icon(Asset::ArrowLeft)
                        .on_click(move |_, w, cx| {
                            let _ = weak_back.update(cx, |s, cx| {
                                s.close_side_chat_session(w, cx);
                            });
                        }),
                )
            });

        let weak_more = cx.weak_entity();
        let more_slug = slug.clone();
        let more_name = name.clone();
        let more_origin = origin_jump.clone();
        let more_menu = Button::new(SharedString::from(format!("side-chat-more-{slug}")))
            .ghost()
            .size(px(26.))
            .rounded(px(7.))
            .icon(Asset::Ellipsis)
            .disabled(busy)
            .tooltip("更多操作")
            .accessibility_label("协作会话更多操作")
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let weak = weak_more.clone();
                let s_promote = more_slug.clone();
                menu = menu.item(
                    PopupMenuItem::new("转为常规会话（主区打开）")
                        .icon(Asset::ArrowUpRight)
                        .on_click(move |_, w, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.click(
                                    Click::Run(Command::PromoteSideChat(s_promote.clone())),
                                    w,
                                    cx,
                                );
                            });
                        }),
                );
                if let Some((origin_slug, origin_name)) = more_origin.clone() {
                    let weak = weak_more.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("切到发起会话 · {}", short(&origin_name, 16)))
                            .icon(Asset::GitBranch)
                            .on_click(move |_, w, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.click(
                                        Click::Run(Command::SelectSession(origin_slug.clone())),
                                        w,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                menu = menu.separator();
                let weak = weak_more.clone();
                let s_rename = more_slug.clone();
                let n_rename = more_name.clone();
                menu = menu.item(
                    PopupMenuItem::new("重命名会话")
                        .icon(Asset::Pencil)
                        .on_click(move |_, w, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.click(
                                    Click::Form(Form::RenameSession(
                                        s_rename.clone(),
                                        n_rename.clone(),
                                    )),
                                    w,
                                    cx,
                                );
                            });
                        }),
                );
                menu = menu.item(session_view::menu_item(
                    weak_more.clone(),
                    more_slug.clone(),
                ));
                let weak = weak_more.clone();
                let s_export = more_slug.clone();
                menu = menu.item(
                    PopupMenuItem::new("导出 Markdown")
                        .icon(Asset::FileText)
                        .on_click(move |_, w, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.click(
                                    Click::Chat(ChatAction::ExportMarkdown(s_export.clone())),
                                    w,
                                    cx,
                                );
                            });
                        }),
                );
                let weak = weak_more.clone();
                let s_details = more_slug.clone();
                menu = menu.item(
                    PopupMenuItem::new("复制会话详情")
                        .icon(Asset::Copy)
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.copy_session_details(&s_details, cx);
                            });
                        }),
                );
                if let Some(id) = session_id.clone() {
                    menu = menu.item(
                        PopupMenuItem::new("复制会话 ID")
                            .icon(Asset::Copy)
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
                            }),
                    );
                }
                menu = menu.separator();
                let weak = weak_more.clone();
                let s_archive = more_slug.clone();
                menu = menu.item(
                    PopupMenuItem::new("归档协作会话")
                        .icon(Asset::Archive)
                        .on_click(move |_, w, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.click(
                                    Click::Run(Command::Archive(s_archive.clone(), true)),
                                    w,
                                    cx,
                                );
                            });
                        }),
                );
                let weak = weak_more.clone();
                let s_delete = more_slug.clone();
                let n_delete = more_name.clone();
                menu.item(
                    PopupMenuItem::new("删除协作会话")
                        .icon(Asset::Trash)
                        .on_click(move |_, w, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.confirm_delete_sessions(
                                    vec![s_delete.clone()],
                                    format!("删除协作会话「{n_delete}」？"),
                                    "将永久删除会话记录和协助结果。".into(),
                                    w,
                                    cx,
                                );
                            });
                        }),
                )
            });

        let promote_slug = slug.clone();
        let status_pill = row()
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .px_1p5()
            .py(px(2.))
            .rounded_full()
            .bg(status_color.opacity(0.12))
            .child(navigation::status_icon(status, px(11.), cx))
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(status_color)
                    .child(status_short_label(status)),
            );
        let header = row()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .h(STRIP_HEIGHT)
            .border_b_1()
            .border_color(surfaces.line)
            .px_3()
            .gap_1p5()
            .items_center()
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(
                        Button::new("side-chat-back")
                            .ghost()
                            .size(px(26.))
                            .rounded(px(7.))
                            .icon(Asset::ArrowLeft)
                            .tooltip("返回协作列表")
                            .accessibility_label("返回协作列表")
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.close_side_chat_session(w, cx);
                            })),
                    )
                    .when_some(back_dot, |d, color| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(6.))
                                .rounded_full()
                                .bg(color),
                        )
                    }),
            )
            .child(switcher)
            .child(status_pill)
            .child(div().flex_1().min_w_0())
            .child(
                row()
                    .flex_shrink_0()
                    .gap_0p5()
                    .items_center()
                    .when_some(origin_jump, |r, (origin_slug, origin_name)| {
                        r.child(
                            Button::new(SharedString::from(format!(
                                "side-chat-jump-origin-{origin_slug}"
                            )))
                            .ghost()
                            .size(px(26.))
                            .rounded(px(7.))
                            .icon(Asset::GitBranch)
                            .disabled(busy)
                            .tooltip(format!("切到发起会话 · {origin_name}"))
                            .accessibility_label(format!("切到发起会话 · {origin_name}"))
                            .on_click(cx.listener(
                                move |s, _, w, cx| {
                                    s.click(
                                        Click::Run(Command::SelectSession(origin_slug.clone())),
                                        w,
                                        cx,
                                    );
                                },
                            )),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!(
                            "side-chat-promote-{promote_slug}"
                        )))
                        .ghost()
                        .size(px(26.))
                        .rounded(px(7.))
                        .icon(Asset::ExternalLink)
                        .disabled(busy)
                        .tooltip("转为常规会话（在主内容区打开）")
                        .accessibility_label("转为常规会话")
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(
                                Click::Run(Command::PromoteSideChat(promote_slug.clone())),
                                w,
                                cx,
                            );
                        })),
                    )
                    .child(more_menu)
                    .child(self.panel_expand_button(
                        "side-chat-detail-expand",
                        26.,
                        7.,
                        &surfaces,
                        cx,
                    )),
            );

        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(header)
            .child(self.render_chat_surface(
                session,
                ChatSurface::Side,
                width.max(240.),
                window,
                cx,
            ))
    }

    fn side_chat_list(&self, cx: &Context<Self>) -> Div {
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
        let parents: HashMap<&str, &Conversation> = library
            .sessions()
            .map(|session| (session.slug.as_str(), session))
            .collect();
        for session in workspace_sessions(library) {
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

        let current_count = self.view_session_count(CollaborationView::Current);
        let all_count = self.view_session_count(CollaborationView::All);
        let archived_count = self.view_session_count(CollaborationView::Archived);
        let (active_count, pending_count, _) = self.collaboration_counts();

        let mut list = col()
            .id(("side-chats", view as usize))
            .role(Role::List)
            .aria_label("协作会话列表")
            .px_2p5()
            .pb_3()
            .gap_1p5();
        let empty = groups.is_empty();
        for (parent, items) in groups {
            let source = parent.and_then(|id| parents.get(id).copied());
            let title = match (source, parent) {
                (Some(s), _) => s.name.as_str(),
                (_, None) => "独立协作",
                _ => "发起会话已移除",
            };
            let header = row()
                .px_1p5()
                .min_w_0()
                .gap_1p5()
                .pt_2()
                .pb_0p5()
                .items_center()
                .text_xs()
                .text_color(surfaces.sub)
                .child(
                    Icon::new(if parent.is_some() {
                        Asset::GitBranch
                    } else {
                        Asset::MessageSquare
                    })
                    .with_size(px(12.)),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .rounded_full()
                        .bg(surfaces.over)
                        .text_size(px(10.))
                        .text_color(surfaces.sub)
                        .child(items.len().to_string()),
                );
            list = list.child(header.when_some(
                source.filter(|s| !s.archived && Some(s.slug.as_str()) != current),
                |d, s| {
                    let slug = s.slug.clone();
                    d.child(
                        Button::new(SharedString::from(format!("collab-origin-{slug}")))
                            .ghost()
                            .size(px(20.))
                            .rounded(px(6.))
                            .icon(Asset::ArrowUpRight)
                            .accessibility_label(format!("打开发起会话 · {title}"))
                            .tooltip("在主区打开发起会话")
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.open_session_target(slug.clone(), w, cx);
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
            (CollaborationView::Current, "当前会话", current_count),
            (CollaborationView::All, "全部", all_count),
            (CollaborationView::Archived, "已归档", archived_count),
        ];

        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                col()
                    .flex_shrink_0()
                    .px_3()
                    .pt_3()
                    .pb_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(surfaces.line)
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                row()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        Icon::new(Asset::Network)
                                            .with_size(px(15.))
                                            .text_color(cx.theme().ring),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child("协作"),
                                    ),
                            )
                            .child(
                                row()
                                    .gap_1()
                                    .items_center()
                                    .when(active_count > 0, |r| {
                                        let running = active_count.saturating_sub(pending_count);
                                        r.when(pending_count > 0, |r| {
                                            r.child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded_full()
                                                    .bg(surfaces.warning.opacity(0.14))
                                                    .text_size(px(11.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(surfaces.warning)
                                                    .child(format!("{pending_count} 待处理")),
                                            )
                                        })
                                        .when(
                                            running > 0,
                                            |r| {
                                                r.child(
                                                    div()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .rounded_full()
                                                        .bg(cx.theme().ring.opacity(0.13))
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(cx.theme().ring)
                                                        .child(format!("{running} 运行中")),
                                                )
                                            },
                                        )
                                    })
                                    .child(self.panel_expand_button(
                                        "side-chat-list-expand",
                                        26.,
                                        7.,
                                        &surfaces,
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .p(px(3.))
                            .gap_1()
                            .rounded(px(10.))
                            .bg(surfaces.over.opacity(0.75))
                            .border_1()
                            .border_color(surfaces.line)
                            .children(tabs.map(|(filter, title, count)| {
                                let selected = view == filter;
                                let disabled =
                                    filter == CollaborationView::Current && current.is_none();
                                let label = if count > 0 {
                                    format!("{title} {count}")
                                } else {
                                    title.to_owned()
                                };
                                Button::new(("collab-filter", filter as usize))
                                    .ghost()
                                    .xsmall()
                                    .flex_1()
                                    .h(px(26.))
                                    .px_1p5()
                                    .rounded(px(7.))
                                    .when(selected, |b| {
                                        b.bg(surfaces.card)
                                            .border_1()
                                            .border_color(surfaces.line)
                                            .font_weight(FontWeight::MEDIUM)
                                    })
                                    .label(label)
                                    .accessibility_label(format!("协作 · {title}"))
                                    .selected(selected)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.panels.collaboration_view = filter;
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
            .when(empty, |d| {
                d.child(
                    col()
                        .flex_1()
                        .px_6()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(
                            div()
                                .size(px(38.))
                                .rounded_xl()
                                .bg(surfaces.card)
                                .border_1()
                                .border_color(surfaces.line)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(Asset::Network)
                                        .with_size(px(18.))
                                        .text_color(surfaces.mut_fg),
                                ),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(surfaces.soft)
                                .child(match view {
                                    CollaborationView::Current => "当前会话暂无协作任务",
                                    CollaborationView::All => "当前工作区暂无协作会话",
                                    CollaborationView::Archived => "当前工作区暂无已归档协作",
                                }),
                        )
                        .child(
                            hint(
                                match view {
                                    CollaborationView::Archived => {
                                        "已归档的协作会话可随时恢复并在此处查看"
                                    }
                                    _ => "分派给智能体或 Bot 的协作任务将在此处打开，不打断主对话",
                                },
                                cx,
                            )
                            .text_xs()
                            .text_center(),
                        ),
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
        let is_side = session.side_chat;
        let status = self.chats.session_status(session);
        let status_color = status_accent_color(status, surfaces, cx);
        let identity = self.collaboration_identity(session);
        let preview = (!archived)
            .then(|| self.chats.side_chat_preview(&slug))
            .flatten();
        let needs_attention = !archived
            && matches!(
                status,
                SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed
            );
        let card_border = if needs_attention {
            status_color.opacity(0.38)
        } else {
            surfaces.line
        };
        let card_bg = if needs_attention {
            status_color.opacity(0.06)
        } else {
            surfaces.card
        };
        let label = if archived {
            format!("恢复并在右侧打开 · {}", session.name)
        } else if is_side {
            format!("在右侧打开协作 · {}", session.name)
        } else {
            format!("在主区打开会话 · {}", session.name)
        };
        let tip = if let Some(preview) = &preview {
            format!("{}\n{}\n\n{}", session.name, identity, preview)
        } else {
            format!("{} · {}", session.name, identity)
        };
        let click_slug = slug.clone();
        let card = if archived {
            let restore_slug = slug.clone();
            let delete_slug = slug.clone();
            let delete_name = session.name.clone();
            row()
                .id(SharedString::from(format!("side-chat-{slug}")))
                .debug_selector(|| "archived-side-chat-card".into())
                .role(Role::Button)
                .aria_label(label)
                .w_full()
                .min_w_0()
                .px_2p5()
                .py_2()
                .gap_2()
                .items_center()
                .rounded(px(11.))
                .border_1()
                .border_color(card_border)
                .bg(card_bg)
                .when(!self.is_processing(), |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(surfaces.over).border_color(surfaces.accent_edge))
                })
                .tooltip(move |w, cx| wrapped_tooltip(tip.clone(), w, cx))
                .on_click(cx.listener(move |s, _, w, cx| {
                    if s.is_processing() {
                        return;
                    }
                    s.click(
                        Click::Run(Command::Archive(click_slug.clone(), false)),
                        w,
                        cx,
                    );
                }))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            row()
                                .w_full()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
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
                                        .text_color(cx.theme().foreground)
                                        .truncate()
                                        .child(session.name.clone()),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(surfaces.sub)
                                .truncate()
                                .child(identity),
                        ),
                )
                .child(
                    row()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            Button::new(SharedString::from(format!("restore-side-chat-{slug}")))
                                .ghost()
                                .xsmall()
                                .h(px(26.))
                                .px_2()
                                .rounded(px(7.))
                                .icon(Asset::RotateCcw)
                                .label("恢复")
                                .disabled(self.is_processing())
                                .accessibility_label(format!("恢复协作会话 · {}", session.name))
                                .tooltip("恢复并在右侧打开")
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    cx.stop_propagation();
                                    s.click(
                                        Click::Run(Command::Archive(restore_slug.clone(), false)),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("delete-side-chat-{slug}")))
                                .ghost()
                                .xsmall()
                                .size(px(26.))
                                .rounded(px(7.))
                                .icon(Asset::Trash)
                                .disabled(self.is_processing())
                                .accessibility_label(format!("删除协作会话 · {delete_name}"))
                                .tooltip("删除协作会话")
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    cx.stop_propagation();
                                    s.confirm_delete_sessions(
                                        vec![delete_slug.clone()],
                                        format!("删除协作会话「{delete_name}」？"),
                                        "将永久删除会话记录和协助结果。".into(),
                                        w,
                                        cx,
                                    );
                                })),
                        ),
                )
                .into_any_element()
        } else {
            col()
                .id(SharedString::from(format!("side-chat-{slug}")))
                .role(Role::Button)
                .aria_label(label)
                .w_full()
                .min_w_0()
                .px_2p5()
                .py_2()
                .gap_1()
                .rounded(px(11.))
                .border_1()
                .border_color(card_border)
                .bg(card_bg)
                .when(!self.is_processing(), |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(surfaces.over).border_color(surfaces.accent_edge))
                })
                .tooltip(move |w, cx| wrapped_tooltip(tip.clone(), w, cx))
                .on_click(cx.listener(move |s, _, w, cx| {
                    if s.is_processing() {
                        return;
                    }
                    s.open_session_target(click_slug.clone(), w, cx);
                }))
                .child(
                    row()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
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
                                .text_color(cx.theme().foreground)
                                .truncate()
                                .child(session.name.clone()),
                        )
                        .child(
                            row()
                                .gap_1()
                                .flex_shrink_0()
                                .items_center()
                                .px_1p5()
                                .py(px(1.))
                                .rounded_full()
                                .bg(status_color.opacity(0.12))
                                .child(navigation::status_icon(status, px(11.), cx))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(status_color)
                                        .child(status_short_label(status)),
                                ),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(surfaces.sub)
                                .truncate()
                                .child(identity),
                        )
                        .when(!is_side, |r| {
                            r.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .rounded(px(5.))
                                    .bg(surfaces.over)
                                    .text_size(px(10.))
                                    .text_color(surfaces.sub)
                                    .child("主区"),
                            )
                        }),
                )
                .when_some(preview, |c, text| {
                    c.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(surfaces.soft)
                            .truncate()
                            .child(text),
                    )
                })
                .into_any_element()
        };

        row()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .items_center()
            .when(!archived, |r| {
                r.on_mouse_down(
                    MouseButton::Right,
                    cx.listener({
                        let slug = slug.clone();
                        move |s, e, w, cx| s.show_session_menu(&slug, false, e, w, cx)
                    }),
                )
            })
            .child(div().flex_1().min_w_0().child(card))
    }
}

#[cfg(test)]
mod tests {
    use super::workspace_sessions;
    use crate::{
        agent::Agent,
        store::{Checkout, SessionLaunch, Store},
    };
    use std::fs;

    #[test]
    fn collaboration_panel_only_reads_sessions_from_current_workspace() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().join("data");
        let proj = temp.path().join("proj");
        fs::create_dir(&proj)?;

        let mut store = Store::open(data)?;
        store.create_session(
            "scratch",
            "scratch-side".into(),
            "对话协助".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;

        store.add_with_name(&proj, Some("示例项目".into()))?;
        let p = store.library.selected.unwrap();
        store.create_workspace(p, "工作区A".into(), Checkout::Project)?;
        let ws_a = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws_a,
            "ws-a-side".into(),
            "A 协助".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;

        store.create_workspace(p, "工作区B".into(), Checkout::Project)?;
        let ws_b = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws_b,
            "ws-b-side".into(),
            "B 协助".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;

        let slugs_b: Vec<&str> = workspace_sessions(&store.library)
            .iter()
            .map(|s| s.slug.as_str())
            .collect();
        assert_eq!(slugs_b, vec!["ws-b-side"]);

        store.select_workspace(p, 0)?;
        let slugs_a: Vec<&str> = workspace_sessions(&store.library)
            .iter()
            .map(|s| s.slug.as_str())
            .collect();
        assert_eq!(slugs_a, vec!["ws-a-side"]);

        store.select_workspace(0, 0)?;
        let slugs_scratch: Vec<&str> = workspace_sessions(&store.library)
            .iter()
            .map(|s| s.slug.as_str())
            .collect();
        assert_eq!(slugs_scratch, vec!["scratch-side"]);
        Ok(())
    }

    #[test]
    fn opening_restoring_and_selecting_side_chat_never_replaces_main_session() -> anyhow::Result<()>
    {
        let temp = tempfile::tempdir()?;
        let data = temp.path().join("data");
        let mut store = Store::open(data.clone())?;
        store.create_session(
            "scratch",
            "main-1".into(),
            "主会话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        store.create_session(
            "scratch",
            "collab-1".into(),
            "协作会话".into(),
            Agent::CodexChat,
            SessionLaunch::Helper {
                parent: "main-1".into(),
                allow_delegation: false,
                side_chat: true,
            },
        )?;
        store.select_session("collab-1")?;
        assert_eq!(
            store.library.session().map(|s| s.slug.as_str()),
            Some("main-1")
        );

        store.archive("collab-1", true)?;
        store.archive("collab-1", false)?;
        assert_eq!(
            store.library.session().map(|s| s.slug.as_str()),
            Some("main-1")
        );

        // Promoting moves the collaboration session into the main content area.
        store.promote_side_chat("collab-1")?;
        assert_eq!(
            store.library.session().map(|s| s.slug.as_str()),
            Some("collab-1")
        );
        Ok(())
    }

    #[gpui::test]
    fn side_chat_opens_in_right_sidebar_without_displacing_main_chat_or_drafts(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::*;
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let mut store = Store::open(data.clone()).unwrap();
        store
            .create_session(
                "scratch",
                "main-chat".into(),
                "主对话".into(),
                Agent::CodexChat,
                SessionLaunch::Active,
            )
            .unwrap();
        store
            .create_session(
                "scratch",
                "collab-a".into(),
                "协作 A".into(),
                Agent::CodexChat,
                SessionLaunch::Helper {
                    parent: "main-chat".into(),
                    allow_delegation: false,
                    side_chat: true,
                },
            )
            .unwrap();
        store
            .create_session(
                "scratch",
                "collab-b".into(),
                "协作 B".into(),
                Agent::CodexChat,
                SessionLaunch::Helper {
                    parent: "main-chat".into(),
                    allow_delegation: false,
                    side_chat: true,
                },
            )
            .unwrap();
        let library = store.library.clone();
        let unavailable_dir = temp.path().join("no-backend");
        fs::write(&unavailable_dir, []).unwrap();

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.view.library = library;
            // Exercise the drawer and drafts without launching a live session client.
            ws.view.work_dir = None;
            ws
        });

        workspace.update_in(cx, |ws, w, cx| {
            let surfaces = Surfaces::for_mode(ws.settings.appearance.frosted_glass, cx);
            ws.chats
                .input
                .update(cx, |input, cx| input.set_value("主区草稿", w, cx));
            // Open collaboration list view first and render a frame
            ws.panels.select(SideTab::SideChat);
            ws.set_right_open(true, w, cx);
            assert_eq!(ws.right_sidebar_bg(&surfaces), surfaces.sidebar);
        });
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));

        workspace.update_in(cx, |ws, w, cx| {
            let surfaces = Surfaces::for_mode(ws.settings.appearance.frosted_glass, cx);
            ws.open_side_chat_session("collab-a", false, w, cx);
            assert_eq!(
                ws.view.library.session().map(|s| s.slug.as_str()),
                Some("main-chat")
            );
            assert!(ws.panels.open);
            assert_eq!(ws.active_side_tab(), Some(SideTab::SideChat));
            assert_eq!(ws.panels.active_side_chat.as_deref(), Some("collab-a"));
            assert_eq!(ws.right_sidebar_bg(&surfaces), surfaces.content);
            assert_eq!(ws.chats.input.read(cx).value(), "主区草稿");

            ws.chats
                .side_input
                .update(cx, |input, cx| input.set_value("协作 A 草稿", w, cx));
        });
        // Render simultaneous main chat + right sidebar collaboration chat
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));

        workspace.update_in(cx, |ws, w, cx| {
            let surfaces = Surfaces::for_mode(ws.settings.appearance.frosted_glass, cx);
            ws.open_side_chat_session("collab-b", false, w, cx);
            assert_eq!(ws.panels.active_side_chat.as_deref(), Some("collab-b"));
            assert_eq!(ws.right_sidebar_bg(&surfaces), surfaces.content);
            assert_eq!(ws.chats.side_input.read(cx).value(), "");

            ws.open_side_chat_session("collab-a", false, w, cx);
            assert_eq!(ws.chats.side_input.read(cx).value(), "协作 A 草稿");
            assert_eq!(ws.chats.input.read(cx).value(), "主区草稿");

            ws.close_side_chat_session(w, cx);
            assert!(ws.panels.active_side_chat.is_none());
            assert_eq!(ws.right_sidebar_bg(&surfaces), surfaces.sidebar);
            assert_eq!(ws.chats.side_input.read(cx).value(), "");
            assert_eq!(ws.chats.input.read(cx).value(), "主区草稿");
        });
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));
    }

    #[test]
    fn selection_quote_formatting_and_title_generation() {
        use super::{format_selection_quote, merge_selection_quote, selection_session_title};

        assert_eq!(
            format_selection_quote("  first line\n\nsecond line  "),
            "> first line\n>\n> second line\n\n"
        );
        assert_eq!(
            merge_selection_quote("先看下这个：", "foo()"),
            "先看下这个：\n\n> foo()\n\n"
        );
        assert_eq!(merge_selection_quote("   ", "bar()"), "> bar()\n\n");
        assert_eq!(
            selection_session_title("## NavigationStarting 回调"),
            "提问 · NavigationStarting 回调"
        );
        assert_eq!(
            selection_session_title("abcdefghijklmnopqrstuvwxyz12345"),
            "提问 · abcdefghijklmnopqrstuvwx…"
        );
        assert_eq!(selection_session_title("   \n  "), "协作提问");
    }

    #[gpui::test]
    fn send_selection_to_side_chat_populates_existing_or_creates_new(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::*;
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let mut store = Store::open(data).unwrap();
        store
            .create_session(
                "scratch",
                "main-chat".into(),
                "主对话".into(),
                Agent::CodexChat,
                SessionLaunch::Active,
            )
            .unwrap();
        store
            .create_session(
                "scratch",
                "collab-a".into(),
                "协作 A".into(),
                Agent::CodexChat,
                SessionLaunch::Helper {
                    parent: "main-chat".into(),
                    allow_delegation: false,
                    side_chat: true,
                },
            )
            .unwrap();
        let library = store.library.clone();
        let unavailable_dir = temp.path().join("no-backend");
        fs::write(&unavailable_dir, []).unwrap();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Command>();

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.tx = Some(cmd_tx);
            ws.view.library = library;
            ws.view.work_dir = None;
            ws
        });

        workspace.update_in(cx, |ws, w, cx| {
            ws.chats
                .input
                .update(cx, |input, cx| input.set_value("主区草稿不变", w, cx));
            // 1. Send selection into existing side chat
            ws.send_selection_to_side_chat(
                Some("collab-a".into()),
                "SetCancel(true)".into(),
                w,
                cx,
            );
            assert!(ws.panels.open);
            assert_eq!(ws.active_side_tab(), Some(SideTab::SideChat));
            assert_eq!(ws.panels.active_side_chat.as_deref(), Some("collab-a"));
            assert_eq!(
                ws.chats.side_input.read(cx).value(),
                "> SetCancel(true)\n\n"
            );
            assert_eq!(ws.chats.input.read(cx).value(), "主区草稿不变");

            // 2. Send selection to a brand new collaboration session
            ws.send_selection_to_side_chat(None, "NavigationStarting 同步执行".into(), w, cx);
            let cmd = cmd_rx
                .try_recv()
                .expect("should emit CreateSession command");
            match cmd {
                Command::CreateSession(ws_id, slug, title, _, SessionLaunch::CliActive) => {
                    assert_eq!(ws_id, "scratch");
                    assert_eq!(title, "提问 · NavigationStarting 同步执行");
                    assert_eq!(
                        ws.panels.pending_focus_side_chat.as_deref(),
                        Some(slug.as_str())
                    );
                    assert_eq!(
                        ws.ui_state.drafts.get(&slug).map(String::as_str),
                        Some("> NavigationStarting 同步执行\n\n")
                    );
                }
                other => panic!("unexpected command: {other:?}"),
            }
        });
    }
}
