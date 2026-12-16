use super::*;
use gpui::{assets::IconName as Asset, component::text::TextView};

fn member_bubble(surfaces: &Surfaces, to_user: bool) -> Div {
    col()
        .min_w_0()
        .max_w_full()
        .gap_1p5()
        .px_4()
        .py_2p5()
        .rounded_b(px(16.))
        .rounded_tr(px(16.))
        .rounded_tl(px(5.))
        .border_1()
        .border_color(if to_user {
            surfaces.accent_edge
        } else {
            surfaces.line
        })
        .bg(if to_user {
            surfaces.tint
        } else {
            surfaces.card
        })
}

impl Workspace {
    pub(in crate::ui) fn group_sidebar(
        &self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let query = query.trim().to_lowercase();
        let groups: Vec<_> = self
            .view
            .library
            .ordered_groups()
            .into_iter()
            .filter(|(_, _, group)| group.name.to_lowercase().contains(&query))
            .collect();
        let can_create = self.view.library.workspace().is_some();
        if groups.is_empty() && (!query.is_empty() || !can_create) {
            return None;
        }
        let mut counts = HashMap::new();
        for (_, _, group) in &groups {
            *counts.entry(group.name.as_str()).or_insert(0) += 1;
        }
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let title = row()
            .group("sidebar-section-groups")
            .flex_shrink_0()
            .h(px(30.))
            .pl_2()
            .pr(px(7.))
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(surfaces.sub)
                    .child("群聊"),
            )
            .when(can_create, |title| {
                title.child(
                    div()
                        .flex_shrink_0()
                        .opacity(0.6)
                        .group_hover("sidebar-section-groups", |s| s.opacity(1.))
                        .child(
                            self.toolbar_button(
                                "new-group",
                                "新建群聊",
                                Asset::Plus,
                                Click::Form(Form::GroupEditor(None)),
                                cx,
                            )
                            .small()
                            .size(px(24.))
                            .rounded(px(7.)),
                        ),
                )
            });
        let row_font_size = window.rem_size() * 0.875;
        let can_reorder_groups = query.is_empty() && !self.is_processing() && groups.len() > 1;
        let group_ids: Vec<Uuid> = groups.iter().map(|(_, _, g)| g.id).collect();
        let frosted = self.settings.appearance.frosted_glass;
        let mut items = Vec::with_capacity(groups.len());
        for (group_index, (project, workspace, group)) in groups.into_iter().enumerate() {
            let group_id = group.id;
            let group_name = if counts[group.name.as_str()] > 1 {
                format!("{} · {} / {}", group.name, project.name(), workspace.name)
            } else {
                group.name.clone()
            };
            let selected = self.view.library.selected_group() == Some(group_id);
            let count = group
                .members
                .iter()
                .filter(|m| self.groups.pending(group_id, &m.slug).is_some())
                .count();
            let title_text = if count == 0 {
                group_name.clone()
            } else {
                format!("{group_name} · {count} 进行中")
            };
            let label_el = truncated_label(
                SharedString::from(format!("group-label-{group_id}")),
                title_text,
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
            let motion = drag_sort::slot_motion(
                &drag_sort::SortListId::Groups,
                group_index,
                window,
                cx,
            );
            let ghost = drag_sort::GhostSpec {
                label: SharedString::from(group_name.clone()),
                subtitle: None,
                icon: drag_sort::GhostIcon::Asset(Asset::MessageSquare),
                icon_color: Some(if selected {
                    cx.theme().ring
                } else {
                    surfaces.sub
                }),
                size: None,
                max_height: Some(px(36.)),
                radius: px(10.),
                compact: false,
                frosted,
            };
            let row_el = div()
                .id(SharedString::from(format!("sidebar-group-row-{group_id}")))
                .relative()
                .flex_shrink_0()
                .rounded(px(10.))
                .when(can_reorder_groups, |d| {
                    d.on_drag(
                        drag_sort::DragGroup {
                            slot: group_index,
                            spec: ghost,
                        },
                        |drag, _, _, cx| {
                            let mut spec = drag.spec.clone();
                            spec.size = drag_sort::begin_drag(
                                drag_sort::SortListId::Groups,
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
                        s.show_group_menu(group_id, event, w, cx);
                    }),
                )
                .child(
                    Button::new(SharedString::from(format!("group-{group_id}")))
                        .ghost()
                        .focus_ring(false)
                        .w_full()
                        .h(px(36.))
                        .px_2p5()
                        .rounded(px(10.))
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
                        .accessibility_label(format!("群聊 · {group_name}"))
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
                                    Icon::new(Asset::MessageSquare)
                                        .with_size(px(15.))
                                        .text_color(if selected {
                                            cx.theme().ring
                                        } else {
                                            surfaces.sub
                                        })
                                        .flex_shrink_0(),
                                )
                                .child(label_el)
                                .when(
                                    self.ui_state.unread_group_mentions.contains(&group_id),
                                    |d| {
                                        d.child(
                                            label("group-mention", "@我")
                                                .flex_shrink_0()
                                                .text_color(cx.theme().ring),
                                        )
                                    },
                                ),
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if cx.has_active_drag() {
                                return;
                            }
                            s.run(Command::SelectGroup(Some(group_id)), cx);
                        })),
                );
            items.push(drag_sort::wrap_animated_slot(row_el, motion, px(10.), cx));
        }
        let groups_col = col()
            .gap_1()
            .on_children_prepainted(|bounds, _, cx| {
                drag_sort::record_layout(
                    drag_sort::SortListId::Groups,
                    drag_sort::SortAxis::Vertical,
                    bounds,
                    cx,
                );
            })
            .when(can_reorder_groups, |c| {
                c.on_drag_move(cx.listener(
                    |_, event: &DragMoveEvent<drag_sort::DragGroup>, _, cx| {
                        if drag_sort::update_pointer(
                            &drag_sort::SortListId::Groups,
                            event.event.position,
                            None,
                            cx,
                        ) {
                            cx.notify();
                        }
                    },
                ))
                .can_drop(|drag, _, _| drag.downcast_ref::<drag_sort::DragGroup>().is_some())
                .on_drop(cx.listener(move |s, _: &drag_sort::DragGroup, w, cx| {
                    if let Some((from, to)) =
                        drag_sort::take_drop(&drag_sort::SortListId::Groups, cx)
                        && from != to
                        && let (Some(&from_id), Some(&to_id)) =
                            (group_ids.get(from), group_ids.get(to))
                    {
                        s.click(Click::Run(Command::ReorderGroup(from_id, to_id)), w, cx);
                    }
                }))
            })
            .children(items);
        Some(col().gap_1().child(title).child(groups_col))
    }

    fn show_group_menu(
        &mut self,
        group_id: Uuid,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_processing() {
            return;
        }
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
                "编辑群聊",
                Asset::Pencil,
                Form::GroupEditor(Some(group_id)),
            ))
            .separator()
            .item(item("删除群聊", Asset::Trash, Form::DeleteGroup(group_id)))
        });
    }

    pub(super) fn restore_group_input(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.chats.popup = PopupState::default();
        self.groups.visible = 40;
        if let Some(id) = self.view.library.active_group() {
            if self.ui_state.unread_group_mentions.remove(&id) {
                self.schedule_ui_state_save(cx);
            }
            self.form = None;
            self.form_backdrop = None;
            self.error = None;
            self.chats.search_open = false;
            if let Some((_, group)) = self.view.library.group(id) {
                for member in &group.members {
                    if let Some(chat) = self.chats.tasks.get_mut(&member.slug) {
                        chat.unread_completed_at = None;
                    }
                }
                let text = self
                    .ui_state
                    .group_drafts
                    .get(&id)
                    .map_or("", String::as_str);
                let draft = mentions::draft(group, text);
                self.groups.input.update(cx, |input, cx| {
                    input.set_value(draft.unwrap_or_else(|_| text.into()), w, cx);
                    input.set_selected_range(text.len()..text.len(), cx);
                    input.focus(w, cx);
                });
            }
            self.follow_group(id, true);
            self.archive_finished_helpers(cx);
        } else if self.form.is_none() && !self.settings.open {
            self.focus.focus(w, cx);
        }
        cx.notify();
    }

    pub(super) fn follow_group(&self, id: Uuid, force: bool) {
        let handle = &self.groups.scroll;
        if self.view.library.active_group() == Some(id)
            && (force || handle.max_offset().y + handle.offset().y < px(40.))
        {
            handle.scroll_to_bottom();
        }
    }

    pub(in crate::ui::acp_chat) fn send_group_input(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.view.library.active_group() else {
            return;
        };
        let text = self.groups.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        match self.group_send(id, None, text, Target::Auto, w, cx) {
            Ok(_) => {
                self.chats.popup.close();
                self.groups
                    .input
                    .update(cx, |input, cx| input.set_value("", w, cx));
                self.ui_state.group_drafts.remove(&id);
                self.save_ui_state_now();
            }
            Err(error) => self.push_notice(notices::NoticeLevel::Error, error.to_string(), cx),
        }
        self.groups.input.focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    fn group_stop_button(
        &self,
        id: Uuid,
        member: Option<&crate::store::GroupMember>,
        cx: &Context<Self>,
    ) -> Button {
        let slug = member.map(|m| m.slug.clone());
        let label = member.map_or_else(|| "全部停止".to_string(), |m| format!("停止 {}", m.name));
        Button::new(SharedString::from(format!(
            "stop-{}",
            slug.as_deref().unwrap_or("all")
        )))
        .label(if member.is_some() {
            "停止"
        } else {
            "全部停止"
        })
        .accessibility_label(label)
        .small()
        .ghost()
        .on_click(cx.listener(move |s, _, w, cx| {
            if let Err(error) = s.group_stop(id, slug.as_deref(), w, cx) {
                s.push_notice(notices::NoticeLevel::Error, error.to_string(), cx);
            }
        }))
    }

    fn group_header(&self, group: &Group, cx: &Context<Self>) -> Div {
        let id = group.id;
        let running = group
            .members
            .iter()
            .any(|m| self.groups.pending(id, &m.slug).is_some());
        let host = group
            .members
            .iter()
            .find(|m| Some(&m.slug) == group.host.as_ref());
        let mode = host.map_or_else(|| "默认全员".to_owned(), |m| format!("主持人 · {}", m.name));
        let title = row()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(group.name.clone()),
            )
            .child(hint(mode, cx))
            .when(running, |d| d.child(self.group_stop_button(id, None, cx)))
            .child(
                self.toolbar_button(
                    "edit-group",
                    "编辑群聊",
                    Asset::Settings,
                    Click::Form(Form::GroupEditor(Some(id))),
                    cx,
                )
                .small(),
            )
            .child(
                self.toolbar_button(
                    "close-group",
                    "关闭群聊",
                    Asset::X,
                    Click::Run(Command::SelectGroup(None)),
                    cx,
                )
                .small(),
            );
        let members = row()
            .gap_2()
            .flex_wrap()
            .children(group.members.iter().map(|m| {
                let active = self.groups.pending(id, &m.slug);
                let status = match self.chats.tasks.get(&m.slug) {
                    Some(chat) if !chat.permissions.is_empty() => " · 待审批",
                    Some(chat) if !chat.questions.is_empty() => " · 待回答",
                    _ => match active.map(|r| r.state) {
                        Some(State::Queued) => " · 排队中",
                        Some(State::Running) => " · 回复中",
                        _ => "",
                    },
                };
                row()
                    .gap_1()
                    .child(
                        self.button(
                            SharedString::from(format!("open-{}", m.slug)),
                            format!("{}{status}", m.name),
                            Click::Run(Command::SelectSession(m.slug.clone())),
                            self.is_processing(),
                            cx,
                        )
                        .small()
                        .tooltip(format!("打开 {} 的会话", m.name)),
                    )
                    .when(active.is_some(), |d| {
                        d.child(self.group_stop_button(id, Some(m), cx))
                    })
            }));
        col()
            .gap_2()
            .pb_3()
            .border_b_1()
            .border_color(Surfaces::new(cx).line)
            .child(title)
            .child(members)
    }

    fn group_reply(&self, reply: &Reply, surfaces: &Surfaces, cx: &Context<Self>) -> Stateful<Div> {
        let status = match reply.state {
            State::Queued => "排队中",
            State::Running => "回复中",
            State::Completed => "",
            State::Failed => "失败",
            State::Cancelled => "已停止",
            State::Interrupted => "已中断",
        };
        let text = if reply.state == State::Running {
            self.group_stream(&reply.slug)
        } else {
            reply.text.clone()
        };
        let member_session = self
            .view
            .library
            .sessions()
            .find(|session| session.slug == reply.slug);
        let avatar_icon: AnyElement = match member_session {
            Some(session) if session.bot_id.is_some() => Icon::new(Asset::Bot)
                .with_size(px(13.))
                .text_color(cx.theme().ring)
                .into_any_element(),
            Some(session) => agent_icon(session.agent, cx)
                .with_size(px(13.))
                .into_any_element(),
            None => Icon::new(Asset::Bot)
                .with_size(px(13.))
                .text_color(surfaces.sub)
                .into_any_element(),
        };
        let title = row()
            .px_1()
            .gap_1p5()
            .items_center()
            .child(avatar_icon)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(surfaces.soft)
                    .child(reply.name.clone()),
            )
            .when(!status.is_empty(), |d| d.child(hint(status, cx)));
        let bubble = member_bubble(surfaces, history::user_message(&text).is_some())
            .when(reply.error.is_some(), |d| {
                d.border_color(cx.theme().danger.opacity(0.35))
            })
            .when(!text.is_empty(), |d| {
                d.child(
                    div()
                        .id("reply-body")
                        .role(Role::Label)
                        .aria_label(text.clone())
                        .aria_value(text.clone())
                        .child(
                            crate::ui::appearance::markdown_accent(
                                TextView::markdown("group-reply", text.clone())
                                    .markdown_extensions(crate::ui::math::extensions())
                                    .style(
                                        gpui::component::text::TextViewStyle::default().table_head(
                                            crate::ui::appearance::markdown_table_head_style(cx),
                                        ),
                                    )
                                    .scrollable(false)
                                    .selectable(true),
                                cx,
                            ),
                        ),
                )
            })
            .when(
                text.is_empty() && reply.error.is_none() && !status.is_empty(),
                |d| d.child(hint(format!("{status}…"), cx)),
            )
            .when_some(reply.error.as_deref(), |d, error| {
                d.child(error_message("reply-error", error, cx))
            });
        col()
            .id(SharedString::from(reply.slug.clone()))
            .role(Role::Group)
            .aria_label(format!("{} 的回复", reply.name))
            .self_start()
            .max_w(relative(0.88))
            .gap_1p5()
            .min_w_0()
            .child(title)
            .child(bubble)
    }

    fn group_history(&self, id: Uuid, cx: &Context<Self>) -> scroll_edges::VerticalScroll {
        let mut body = chat_column().flex_shrink_0().py_4().gap_5();
        match self.groups.log(id) {
            Err(error) => body = body.child(error_message("group-error", &error.to_string(), cx)),
            Ok(log) => {
                let start = log.rounds.len().saturating_sub(self.groups.visible);
                if start > 0 {
                    body = body.child(
                        Button::new("earlier-rounds")
                            .label("加载更早的消息")
                            .ghost()
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.groups.visible += 40;
                                cx.notify();
                            })),
                    );
                }
                let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
                body = body.children(log.rounds[start..].iter().map(|round| {
                    col()
                        .id(SharedString::from(round.id.to_string()))
                        .gap_3()
                        .flex_shrink_0()
                        .when(round.via_reply.is_none(), |d| {
                            if round.delegated_by.is_some() && !round.summary {
                                return d.child(
                                    col()
                                        .self_start()
                                        .max_w(relative(0.88))
                                        .gap_1p5()
                                        .child(hint(round.sender.clone(), cx))
                                        .child(
                                            member_bubble(
                                                &surfaces,
                                                round.mentions.as_deref() == Some("@我"),
                                            )
                                            .child(label("group-message", round.message())),
                                        ),
                                );
                            }
                            d.child(
                                user_message_column(col().min_w_0()).child(
                                    user_message_bubble(&surfaces)
                                        .child(hint(round.sender.clone(), cx))
                                        .child(label("group-message", round.message())),
                                ),
                            )
                        })
                        .children(
                            round
                                .replies
                                .iter()
                                .map(|reply| self.group_reply(reply, &surfaces, cx)),
                        )
                }));
            }
        }
        scroll_edges::VerticalScroll::new(col().id("group-history").child(body))
            .track_scroll(&self.groups.scroll)
            .scrollbar()
            .flex_1()
    }

    fn group_composer(&self, cx: &Context<Self>) -> Div {
        let send = Button::new("send-group")
            .label("发送")
            .accessibility_label("发送群消息")
            .primary()
            .disabled(self.groups.input.read(cx).value().trim().is_empty())
            .on_click(cx.listener(|s, _, w, cx| s.send_group_input(w, cx)));
        let surfaces = Surfaces::new(cx);
        self.composer_input(cx)
            .flex()
            .items_end()
            .px_3p5()
            .py_3()
            .gap_2()
            .rounded(px(14.))
            .bg(surfaces.composer)
            .border_1()
            .border_color(surfaces.line)
            .capture_action(
                cx.listener(|s, _: &gpui::component::input::Backspace, w, cx| {
                    s.select_mention_for_delete(true, w, cx);
                }),
            )
            .capture_action(cx.listener(|s, _: &gpui::component::input::Delete, w, cx| {
                s.select_mention_for_delete(false, w, cx);
            }))
            .child(
                div().flex_1().min_w_0().child(
                    Textarea::new(&self.groups.input)
                        .appearance(false)
                        .aria_label("群聊消息"),
                ),
            )
            .child(send)
    }

    pub(in crate::ui) fn render_group(&self, group: &Group, cx: &Context<Self>) -> Div {
        col()
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(self.group_header(group, cx).px_4().pt_4())
            .child(self.group_history(group.id, cx))
            .child(
                chat_column()
                    .pb_3()
                    .gap_2()
                    .when_some(self.render_composer_popup(cx), |d, popup| d.child(popup))
                    .child(self.group_composer(cx)),
            )
    }
}
