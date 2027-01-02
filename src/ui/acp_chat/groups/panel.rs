use super::*;
use gpui::{
    assets::IconName as Asset,
    component::{clipboard::Clipboard, text::TextView},
};

const GROUP_REPLY_FOOTER_HEIGHT: Pixels = px(24.);

#[derive(Clone, Copy, Debug)]
pub(super) struct GroupScrollFollow {
    active_group: Option<Uuid>,
    following: bool,
    last_max_y: Pixels,
    last_offset_y: Pixels,
}

impl Default for GroupScrollFollow {
    fn default() -> Self {
        Self {
            active_group: None,
            following: true,
            last_max_y: px(0.),
            last_offset_y: px(0.),
        }
    }
}

impl GroupScrollFollow {
    fn activate(&mut self, id: Uuid, handle: &ScrollHandle) {
        if self.active_group != Some(id) {
            self.active_group = Some(id);
            self.following = true;
            self.last_max_y = px(0.);
            self.last_offset_y = px(0.);
            handle.set_offset(point(px(0.), px(0.)));
        } else {
            self.jump_to_bottom(handle);
        }
    }

    fn jump_to_bottom(&mut self, handle: &ScrollHandle) {
        self.following = true;
        handle.scroll_to_bottom();
        self.last_max_y = handle.max_offset().y.max(px(0.));
        self.last_offset_y = handle.offset().y.clamp(-self.last_max_y, px(0.));
    }

    fn pause(&mut self) {
        self.following = false;
    }

    fn sync_after_prepaint(&mut self, handle: &ScrollHandle) -> bool {
        let max_y = handle.max_offset().y.max(px(0.));
        let offset = handle.offset();
        let offset_y = offset.y.clamp(-max_y, px(0.));
        let was_following = self.following;
        let distance_from_bottom = max_y + offset_y;
        let scrolled_up = offset_y > self.last_offset_y + px(1.);
        let scrolled_down = offset_y < self.last_offset_y - px(1.);

        if self.following {
            if scrolled_up && distance_from_bottom > px(8.) {
                self.following = false;
            }
        } else if max_y <= px(0.5) || (scrolled_down && distance_from_bottom <= px(12.)) {
            self.following = true;
        }

        let mut changed = self.following != was_following;
        let final_y = if self.following && (distance_from_bottom > px(0.5) || offset_y != offset.y)
        {
            handle.set_offset(point(offset.x, -max_y));
            changed = true;
            -max_y
        } else if offset_y != offset.y {
            handle.set_offset(point(offset.x, offset_y));
            changed = true;
            offset_y
        } else {
            offset_y
        };
        self.last_max_y = max_y;
        self.last_offset_y = final_y;
        changed
    }

    fn show_jump_button(&self, handle: &ScrollHandle) -> bool {
        !self.following && handle.max_offset().y + handle.offset().y > px(12.)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplyStatusDisplay {
    header_badge: Option<&'static str>,
    placeholder: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MemberLiveActivity {
    Idle,
    Connecting,
    WaitingApproval,
    WaitingQuestion,
    RunningTool,
    Thinking,
}

#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq)]
struct GroupSidebarStatus {
    icon: Option<SessionStatus>,
    badge: Option<String>,
}

#[allow(dead_code)]
fn summarize_group_sidebar_status(
    approval: bool,
    question: bool,
    failed: bool,
    running: usize,
    queued: usize,
    unread_completed: bool,
) -> GroupSidebarStatus {
    if approval {
        GroupSidebarStatus {
            icon: Some(SessionStatus::Approval),
            badge: Some(t("Approval", "待审批").to_owned()),
        }
    } else if question {
        GroupSidebarStatus {
            icon: Some(SessionStatus::Question),
            badge: Some(t("Question", "待回答").to_owned()),
        }
    } else if running > 0 {
        let label = if running + queued > 1 {
            tf!("{running} replying", "{running} 回复中")
        } else {
            t("Replying", "回复中").to_owned()
        };
        GroupSidebarStatus {
            icon: Some(SessionStatus::Running),
            badge: Some(label),
        }
    } else if queued > 0 {
        GroupSidebarStatus {
            icon: Some(SessionStatus::Queued),
            badge: Some(t("Queued", "排队中").to_owned()),
        }
    } else if failed {
        GroupSidebarStatus {
            icon: Some(SessionStatus::Failed),
            badge: Some(t("Error", "回复异常").to_owned()),
        }
    } else if unread_completed {
        GroupSidebarStatus {
            icon: Some(SessionStatus::Unread),
            badge: None,
        }
    } else {
        GroupSidebarStatus {
            icon: None,
            badge: None,
        }
    }
}

fn reply_status_display(
    state: State,
    sequential: bool,
    preceding_active_name: Option<&str>,
    activity: MemberLiveActivity,
    text_empty: bool,
    has_error: bool,
) -> ReplyStatusDisplay {
    let empty_body = text_empty && !has_error;
    match state {
        State::Completed => ReplyStatusDisplay {
            header_badge: None,
            placeholder: None,
        },
        State::Queued => {
            if empty_body {
                let placeholder = if sequential && let Some(prev) = preceding_active_name {
                    tf!("Waiting for {prev}…", "等待 {prev} 发言…")
                } else if activity == MemberLiveActivity::Connecting {
                    t("Connecting…", "连接中…").to_owned()
                } else {
                    t("Queued…", "排队中…").to_owned()
                };
                ReplyStatusDisplay {
                    header_badge: None,
                    placeholder: Some(placeholder),
                }
            } else {
                ReplyStatusDisplay {
                    header_badge: Some(t("Queued", "排队中")),
                    placeholder: None,
                }
            }
        }
        State::Running => {
            // Running replies always show a live loading footer in the fixed-height slot
            // below the bubble (with animated loading_bars + live activity + elapsed time),
            // so the bubble never jumps on completion and the header row never duplicates
            // the status text.
            let placeholder = match activity {
                MemberLiveActivity::WaitingApproval => t("Waiting for approval", "等待审批"),
                MemberLiveActivity::WaitingQuestion => t("Waiting for answer", "等待回答"),
                MemberLiveActivity::RunningTool => t("Running tool…", "正在处理工具调用…"),
                MemberLiveActivity::Thinking => t("Thinking", "思考中"),
                MemberLiveActivity::Connecting => t("Connecting…", "连接中…"),
                MemberLiveActivity::Idle if text_empty => t("Thinking", "思考中"),
                MemberLiveActivity::Idle => t("Replying…", "正在回复…"),
            };
            ReplyStatusDisplay {
                header_badge: None,
                placeholder: Some(placeholder.to_owned()),
            }
        }
        State::Failed | State::Cancelled | State::Interrupted => {
            let label = match state {
                State::Failed => t("Failed", "失败"),
                State::Cancelled => t("Stopped", "已停止"),
                State::Interrupted => t("Interrupted", "已中断"),
                _ => unreachable!(),
            };
            if empty_body {
                ReplyStatusDisplay {
                    header_badge: None,
                    placeholder: Some(label.to_owned()),
                }
            } else {
                ReplyStatusDisplay {
                    header_badge: Some(label),
                    placeholder: None,
                }
            }
        }
    }
}

fn member_bubble(surfaces: &Surfaces) -> Div {
    col()
        .min_w(px(48.))
        .max_w_full()
        .self_start()
        .gap_1p5()
        .p_3()
        .rounded_b(px(16.))
        .rounded_tr(px(16.))
        .rounded_tl(px(5.))
        .border_1()
        .border_color(surfaces.line)
        .bg(surfaces.card)
}

fn split_group_mentions(group: Option<&Group>, mentions: &str) -> Vec<String> {
    let mut badges = Vec::new();
    let mut rest = mentions.trim();
    while rest.starts_with('@') {
        if let Some(group) = group
            && let Some(name) = history::mention(group, rest)
        {
            badges.push(format!("@{name}"));
            rest = rest[1 + name.len()..].trim_start();
            continue;
        }
        if let Some(idx) = rest[1..].find(" @") {
            let split_at = 1 + idx;
            badges.push(rest[..split_at].trim().to_owned());
            rest = rest[split_at..].trim_start();
        } else {
            badges.push(rest.to_owned());
            break;
        }
    }
    badges
}

fn group_mention_pill(
    label_text: impl Into<SharedString>,
    highlight_user: bool,
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    let ring = cx.theme().ring;
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .h(px(18.))
        .px_1p5()
        .rounded(px(6.))
        .border_1()
        .border_color(if highlight_user {
            ring.opacity(0.35)
        } else {
            surfaces.accent_edge
        })
        .bg(if highlight_user {
            ring.opacity(0.12)
        } else {
            cx.theme().primary.opacity(0.10)
        })
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(if highlight_user {
            ring
        } else {
            cx.theme().foreground
        })
        .child(label_text.into())
}

impl Workspace {
    #[allow(dead_code)]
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
                    .child(t("Groups", "群聊")),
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
                                t("New group", "新建群聊"),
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
            let selected =
                !self.in_schedule_view() && self.view.library.selected_group() == Some(group_id);
            let mut approval = false;
            let mut question = false;
            let mut failed = false;
            let mut running = 0usize;
            let mut queued = 0usize;
            let mut unread_completed = false;
            for m in &group.members {
                if let Some(chat) = self.chats.tasks.get(&m.slug) {
                    if !chat.core.permissions().is_empty() {
                        approval = true;
                    }
                    if !chat.core.questions().is_empty() {
                        question = true;
                    }
                    if chat.has_unread_error() {
                        failed = true;
                    }
                    if !selected && chat.unread_completed_at.is_some() {
                        unread_completed = true;
                    }
                }
                match self.groups.pending(group_id, &m.slug).map(|r| r.state) {
                    Some(State::Running) => running += 1,
                    Some(State::Queued) => queued += 1,
                    _ => {}
                }
            }
            let sidebar_status = summarize_group_sidebar_status(
                approval,
                question,
                failed,
                running,
                queued,
                unread_completed,
            );
            let has_mention = self.ui_state.unread_group_mentions.contains(&group_id);
            let label_el = truncated_label(
                SharedString::from(format!("group-label-{group_id}")),
                group_name.clone(),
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
            let left_icon: AnyElement = if let Some(status) = sidebar_status.icon {
                crate::ui::navigation::status_icon(status, px(15.), cx)
            } else {
                Icon::new(Asset::MessageSquare)
                    .with_size(px(15.))
                    .text_color(if selected {
                        cx.theme().ring
                    } else {
                        surfaces.sub
                    })
                    .into_any_element()
            };
            let right_badge_color = match sidebar_status.icon {
                Some(SessionStatus::Approval | SessionStatus::Question) => surfaces.warning,
                Some(SessionStatus::Failed) => surfaces.negative,
                Some(SessionStatus::Running) => cx.theme().ring,
                _ => surfaces.sub,
            };
            let a11y_label = match &sidebar_status.badge {
                Some(badge) => tf!(
                    "Group · {group_name} · {badge}",
                    "群聊 · {group_name} · {badge}"
                ),
                None => tf!("Group · {group_name}", "群聊 · {group_name}"),
            };
            let motion =
                drag_sort::slot_motion(&drag_sort::SortListId::Groups, group_index, window, cx);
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
                        .accessibility_label(a11y_label)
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
                                .child(div().flex_shrink_0().flex().items_center().child(left_icon))
                                .child(label_el)
                                .when(has_mention, |d| {
                                    d.child(
                                        label("group-mention", t("@me", "@我"))
                                            .flex_shrink_0()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().ring),
                                    )
                                })
                                .when(!has_mention, |d| {
                                    d.when_some(sidebar_status.badge, |d, badge| {
                                        d.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(right_badge_color)
                                                .child(badge),
                                        )
                                    })
                                }),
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
                .on_drop(cx.listener(
                    move |s, _: &drag_sort::DragGroup, w, cx| {
                        if let Some((from, to)) =
                            drag_sort::take_drop(&drag_sort::SortListId::Groups, cx)
                            && from != to
                            && let (Some(&from_id), Some(&to_id)) =
                                (group_ids.get(from), group_ids.get(to))
                        {
                            s.click(Click::Run(Command::ReorderGroup(from_id, to_id)), w, cx);
                        }
                    },
                ))
            })
            .children(items);
        Some(col().gap_1().child(title).child(groups_col))
    }

    pub(in crate::ui) fn show_group_menu(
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
        let is_pinned = self.ui_state.pinned_groups.contains(&group_id);
        let pin_label = if is_pinned {
            t("Unpin group", "取消置顶")
        } else {
            t("Pin group", "置顶群聊")
        };
        let pin_icon = if is_pinned {
            Asset::StarFill
        } else {
            Asset::Star
        };
        let weak_pin = weak.clone();
        let item = |label, icon, form: Form| {
            let weak = weak.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |s, cx| s.click(Click::Form(form.clone()), window, cx));
                })
        };
        self.show_menu_at(event.position, window, cx, |menu| {
            menu.item(PopupMenuItem::new(pin_label).icon(pin_icon).on_click(
                move |_, window, cx| {
                    let _ = weak_pin.update(cx, |s, cx| {
                        s.click(Click::TogglePinGroup(group_id), window, cx);
                    });
                },
            ))
            .separator()
            .item(item(
                t("Edit group", "编辑群聊"),
                Asset::Pencil,
                Form::GroupEditor(Some(group_id)),
            ))
            .separator()
            .item(item(
                t("Delete group", "删除群聊"),
                Asset::Trash,
                Form::DeleteGroup(group_id),
            ))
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
            self.chats.reset_search();
            if let Some((_, group)) = self.view.library.group(id) {
                for member in &group.members {
                    if let Some(chat) = self.chats.tasks.get_mut(&member.slug) {
                        chat.mark_read();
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
            self.groups.scroll_follow.activate(id, &self.groups.scroll);
            self.archive_finished_helpers(cx);
        } else if self.form.is_none() && !self.settings.open {
            self.focus.focus(w, cx);
        }
        cx.notify();
    }

    pub(super) fn follow_group(&mut self, id: Uuid, force: bool, cx: &mut Context<Self>) {
        if self.view.library.active_group() != Some(id) {
            return;
        }
        if force {
            self.groups
                .scroll_follow
                .jump_to_bottom(&self.groups.scroll);
            cx.notify();
        } else if self.groups.scroll_follow.following {
            cx.notify();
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
        if self
            .groups
            .attachment_drafts
            .get(&id)
            .is_some_and(|d| d.importing.is_some())
        {
            return;
        }
        let text = self.groups.input.read(cx).value().to_string();
        let (attachments, has_attachments) = match self.groups.attachment_drafts.get(&id) {
            Some(draft) if !draft.items.is_empty() => (attachments::payload(&draft.items).0, true),
            _ => (Attachments::default(), false),
        };
        if text.trim().is_empty() && !has_attachments {
            return;
        }
        match self.group_send_with_attachments(id, None, text, attachments, Target::Auto, w, cx) {
            Ok(_) => {
                if let Some(draft) = self.groups.attachment_drafts.get_mut(&id) {
                    attachments::keep(std::mem::take(&mut draft.items));
                    draft.error = None;
                }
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

    fn trigger_group_mention(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.chats.popup.dismissed = None;
        self.groups.input.update(cx, |input, cx| {
            input.focus(w, cx);
            let current = input.value();
            let cursor = input.selected_range().start;
            let before = &current[..cursor];
            if !matches!(
                mentions::mention_trigger(input, w, cx),
                Some(t) if t.query.is_empty()
            ) {
                let trigger = if before.is_empty() || before.ends_with(char::is_whitespace) {
                    "@"
                } else {
                    " @"
                };
                input.replace_text_in_range(None, trigger, w, cx);
            }
        });
        cx.notify();
    }

    fn apply_group_broadcast_prefix(
        &mut self,
        keyword: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((id, group)) = self
            .view
            .library
            .active_group()
            .and_then(|id| self.view.library.group(id).map(|(_, g)| (id, g.clone())))
        else {
            return;
        };
        let current = self.groups.input.read(cx).value().to_string();
        let trimmed = current.trim_start();
        let stripped = ["全体", "所有人", "讨论", "all", "everyone", "discuss"]
            .into_iter()
            .find_map(|name| {
                let prefix = format!("@{name}");
                trimmed
                    .get(..prefix.len())
                    .filter(|head| head.eq_ignore_ascii_case(&prefix))
                    .and_then(|_| {
                        let rest = &trimmed[prefix.len()..];
                        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                            Some(rest.trim_start())
                        } else {
                            None
                        }
                    })
            })
            .unwrap_or(trimmed);
        let next = if stripped.is_empty() {
            format!("@{keyword} ")
        } else {
            format!("@{keyword} {stripped}")
        };
        let cursor = next.len();
        let content = mentions::draft(&group, &next);
        self.groups.input.update(cx, |input, cx| {
            input.set_value(content.unwrap_or_else(|_| next.clone().into()), w, cx);
            input.set_selected_range(cursor..cursor, cx);
            input.focus(w, cx);
        });
        self.ui_state.group_drafts.insert(id, next);
        self.schedule_ui_state_save(cx);
        self.chats.popup.close();
        cx.notify();
    }

    pub(in crate::ui) fn group_stop_button(
        &self,
        id: Uuid,
        member: Option<&crate::store::GroupMember>,
        cx: &Context<Self>,
    ) -> Button {
        let slug = member.map(|m| m.slug.clone());
        let label = member.map_or_else(
            || t("Stop all", "全部停止").to_string(),
            |m| tf!("Stop {}", "停止 {}", m.name),
        );
        let button = Button::new(SharedString::from(format!(
            "stop-{}",
            slug.as_deref().unwrap_or("all")
        )))
        .accessibility_label(label.clone())
        .tooltip(label)
        .ghost()
        .on_click(cx.listener(move |s, _, w, cx| {
            if let Err(error) = s.group_stop(id, slug.as_deref(), w, cx) {
                s.push_notice(notices::NoticeLevel::Error, error.to_string(), cx);
            }
        }));
        if member.is_some() {
            button.xsmall().icon(Asset::X).size(px(20.)).rounded_full()
        } else {
            button
                .small()
                .h(px(28.))
                .px_2()
                .rounded(px(8.))
                .icon(Asset::Pause)
                .label(t("Stop all", "全部停止"))
        }
    }

    fn group_header(&self, group: &Group, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let id = group.id;
        row()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px_3p5()
            .py_1p5()
            .gap_1p5()
            .flex_wrap()
            .items_center()
            .border_b_1()
            .border_color(surfaces.line)
            .children(group.members.iter().map(|m| {
                let active = self.groups.pending(id, &m.slug);
                let is_host = group.host.as_deref() == Some(m.slug.as_str());
                let (member_status, status_text) = match self.chats.tasks.get(&m.slug) {
                    Some(chat) if !chat.core.permissions().is_empty() => {
                        (Some(SessionStatus::Approval), Some(t("Approval", "待审批")))
                    }
                    Some(chat) if !chat.core.questions().is_empty() => {
                        (Some(SessionStatus::Question), Some(t("Question", "待回答")))
                    }
                    _ => match active.map(|r| r.state) {
                        Some(State::Queued) => {
                            (Some(SessionStatus::Queued), Some(t("Queued", "排队中")))
                        }
                        Some(State::Running) => {
                            (Some(SessionStatus::Running), Some(t("Replying", "回复中")))
                        }
                        _ => (None, None),
                    },
                };
                let session = self
                    .view
                    .library
                    .sessions()
                    .find(|session| session.slug == m.slug);
                let icon: AnyElement = if let Some(status) = member_status {
                    crate::ui::navigation::status_icon(status, px(13.), cx)
                } else if let Some(session) = session {
                    if let Some(bot) = session
                        .bot_id
                        .and_then(|id| self.view.library.global_bot(id))
                    {
                        crate::ui::bots::bot_pixel_avatar(bot.resolved_avatar(), px(14.), px(4.))
                            .into_any_element()
                    } else if session.bot_id.is_some() {
                        Icon::new(Asset::Bot)
                            .with_size(px(13.))
                            .text_color(cx.theme().ring)
                            .into_any_element()
                    } else {
                        agent_icon(session.agent, cx)
                            .with_size(px(13.))
                            .into_any_element()
                    }
                } else {
                    Icon::new(Asset::Bot)
                        .with_size(px(13.))
                        .text_color(surfaces.sub)
                        .into_any_element()
                };
                let is_warning = matches!(
                    member_status,
                    Some(SessionStatus::Approval | SessionStatus::Question)
                );
                let is_running = matches!(member_status, Some(SessionStatus::Running));
                let slug = m.slug.clone();
                let name = m.name.clone();
                let disabled = self.is_processing();
                let tip = tf!(
                    "Open {}'s trace & private steer in right panel",
                    "在右侧面板查看 {} 的执行轨迹与耳语微调",
                    m.name
                );
                row()
                    .items_center()
                    .gap_0p5()
                    .h(px(26.))
                    .pl_2p5()
                    .pr(if active.is_some() { px(4.) } else { px(10.) })
                    .rounded_full()
                    .border_1()
                    .border_color(if is_warning {
                        surfaces.warning.opacity(0.35)
                    } else if is_running {
                        surfaces.accent_edge
                    } else {
                        surfaces.line
                    })
                    .bg(if is_warning {
                        surfaces.warning.opacity(0.10)
                    } else if is_running {
                        surfaces.tint
                    } else {
                        transparent_black()
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("open-{}", m.slug)))
                            .role(Role::Button)
                            .aria_label(tip.clone())
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .text_color(if is_warning {
                                surfaces.warning
                            } else if is_running {
                                cx.theme().foreground
                            } else {
                                surfaces.soft
                            })
                            .when(is_running, |d| d.font_weight(FontWeight::MEDIUM))
                            .when(!disabled, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.text_color(cx.theme().foreground))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.open_side_chat_session(&slug, false, w, cx);
                                    }))
                            })
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            .child(icon)
                            .child(name)
                            .when(is_host && status_text.is_none(), |d| {
                                d.child(
                                    div()
                                        .text_color(surfaces.sub)
                                        .font_weight(FontWeight::NORMAL)
                                        .child(t("· Host", "· 主持")),
                                )
                            })
                            .when_some(status_text, |d, status| {
                                d.child(
                                    div()
                                        .text_color(if is_warning {
                                            surfaces.warning
                                        } else if is_running {
                                            cx.theme().ring
                                        } else {
                                            surfaces.sub
                                        })
                                        .font_weight(FontWeight::NORMAL)
                                        .child(format!("· {status}")),
                                )
                            }),
                    )
                    .when(active.is_some(), |d| {
                        d.child(self.group_stop_button(id, Some(m), cx))
                    })
            }))
            .child(
                Button::new("group-invite-member")
                    .ghost()
                    .xsmall()
                    .h(px(26.))
                    .px_2()
                    .rounded_full()
                    .border_1()
                    .border_color(surfaces.accent_edge.opacity(0.75))
                    .bg(surfaces.tint.opacity(0.6))
                    .icon(
                        Icon::new(Asset::UserPlus)
                            .with_size(px(12.))
                            .text_color(cx.theme().ring),
                    )
                    .label(t("Invite", "拉入成员"))
                    .tooltip(t("Manage or invite group members", "管理或拉入群成员"))
                    .disabled(self.is_processing())
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.click(Click::Form(Form::GroupEditor(Some(id))), w, cx);
                    })),
            )
    }

    fn member_live_activity(&self, slug: &str) -> MemberLiveActivity {
        let Some(chat) = self.chats.tasks.get(slug) else {
            return MemberLiveActivity::Idle;
        };
        if !chat.core.permissions().is_empty() {
            return MemberLiveActivity::WaitingApproval;
        }
        if !chat.core.questions().is_empty() {
            return MemberLiveActivity::WaitingQuestion;
        }
        if chat.core.phase == Phase::Connecting {
            return MemberLiveActivity::Connecting;
        }
        if let Some(turn) = &chat.active_turn {
            for entry in chat.entries[turn.first_entry..].iter().rev() {
                match entry {
                    Entry::Tools { ids }
                        if ids.iter().any(|id| {
                            chat.tools.get(id).is_some_and(|tool| {
                                tool.interrupted.is_none()
                                    && matches!(
                                        tool.status,
                                        ToolCallStatus::Pending | ToolCallStatus::InProgress
                                    )
                            })
                        }) =>
                    {
                        return MemberLiveActivity::RunningTool;
                    }
                    Entry::Thought { .. } => return MemberLiveActivity::Thinking,
                    Entry::Message(_, _, text, _) if !text.trim().is_empty() => {
                        return MemberLiveActivity::Idle;
                    }
                    _ => {}
                }
            }
        }
        MemberLiveActivity::Idle
    }

    fn group_reply(
        &self,
        round: &history::Round,
        reply_index: usize,
        reply: &Reply,
        is_latest_round: bool,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let text = if reply.state == State::Running {
            self.group_stream(&reply.slug)
        } else {
            reply.text.clone()
        };
        let activity = self.member_live_activity(&reply.slug);
        let preceding_active_name = round
            .sequential
            .then(|| {
                round.replies[..reply_index]
                    .iter()
                    .find(|prev| prev.state.active())
                    .map(|prev| prev.name.as_str())
            })
            .flatten();
        let display = reply_status_display(
            reply.state,
            round.sequential,
            preceding_active_name,
            activity,
            text.is_empty(),
            reply.error.is_some(),
        );
        let live_chat = self.chats.tasks.get(&reply.slug);
        let live_turn = (reply.state == State::Running)
            .then(|| live_chat.and_then(|chat| chat.active_turn.as_ref()))
            .flatten();
        let live_elapsed = live_turn
            .map(|turn| transcript::compact_elapsed_label(turn.started_at.elapsed()))
            .or_else(|| {
                (reply.state == State::Running)
                    .then(|| {
                        let start = reply.started_at_ms?;
                        let elapsed_ms = u64::try_from(
                            chrono::Utc::now().timestamp_millis().saturating_sub(start),
                        )
                        .ok()?;
                        Some(transcript::compact_elapsed_label(
                            std::time::Duration::from_millis(elapsed_ms),
                        ))
                    })
                    .flatten()
            });
        let live_status_text = if reply.state == State::Running {
            live_chat
                .zip(live_turn)
                .map(|(chat, turn)| chat.turn_status(turn).to_owned())
                .or(display.placeholder.clone())
        } else {
            None
        };
        let member_session = self
            .view
            .library
            .sessions()
            .find(|session| session.slug == reply.slug);
        let avatar_icon: AnyElement = match member_session {
            Some(session) if session.bot_id.is_some() => {
                if let Some(bot) = session
                    .bot_id
                    .and_then(|id| self.view.library.global_bot(id))
                {
                    crate::ui::bots::bot_pixel_avatar(bot.resolved_avatar(), px(16.), px(5.))
                        .into_any_element()
                } else {
                    Icon::new(Asset::Bot)
                        .with_size(px(13.))
                        .text_color(cx.theme().ring)
                        .into_any_element()
                }
            }
            Some(session) => agent_icon(session.agent, cx)
                .with_size(px(13.))
                .into_any_element(),
            None => Icon::new(Asset::Bot)
                .with_size(px(13.))
                .text_color(surfaces.sub)
                .into_any_element(),
        };
        let waiting_user = matches!(
            activity,
            MemberLiveActivity::WaitingApproval | MemberLiveActivity::WaitingQuestion
        );
        let to_user_body = history::user_message(&text).map(str::to_owned);
        let mentions_user = to_user_body.is_some();
        let display_text = to_user_body.as_deref().unwrap_or(text.as_str());
        let group_key = SharedString::from(format!("group-reply-item-{}-{}", round.id, reply.slug));
        let trace_slug = reply.slug.clone();
        let title = row()
            .self_start()
            .h(px(20.))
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
            .when(mentions_user, |d| {
                d.child(group_mention_pill(t("@me", "@我"), true, surfaces, cx))
            })
            .when(reply.state == State::Running, |d| {
                if waiting_user {
                    d.child(
                        Icon::new(Asset::CircleAlert)
                            .with_size(px(12.))
                            .text_color(surfaces.warning),
                    )
                } else {
                    d.child(effects::running_icon(px(12.), cx.theme().ring))
                }
            })
            .when_some(display.header_badge, |d, badge| d.child(hint(badge, cx)))
            .child(
                Button::new(SharedString::from(format!(
                    "reply-trace-{}-{}",
                    round.id, reply.slug
                )))
                .ghost()
                .xsmall()
                .h(px(20.))
                .px_1p5()
                .rounded(px(6.))
                .icon(
                    Icon::new(Asset::Network)
                        .with_size(px(11.))
                        .text_color(surfaces.mut_fg),
                )
                .label(t("Trace", "轨迹"))
                .tooltip(t(
                    "Open member trace & private steer in right panel",
                    "在右侧面板查看工具调用轨迹并单独补充耳语",
                ))
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.open_side_chat_session(&trace_slug, false, w, cx);
                })),
            );
        let has_bubble = !display_text.is_empty() || reply.error.is_some();
        let member_work_dir = self.session_work_dir(&reply.slug);
        let bubble = has_bubble.then(|| {
            member_bubble(surfaces)
                .when(reply.error.is_some(), |d| {
                    d.border_color(cx.theme().danger.opacity(0.35))
                })
                .when(!display_text.is_empty(), |d| {
                    let body_label = display_text.to_owned();
                    d.child(
                        div()
                            .id("reply-body")
                            .role(Role::Label)
                            .aria_label(body_label.clone())
                            .aria_value(body_label)
                            .child(crate::ui::appearance::markdown_accent(
                                crate::ui::markdown_image::attach_text_view(
                                    TextView::markdown(
                                        SharedString::from(format!(
                                            "group-reply-{}-{}",
                                            round.id, reply.slug
                                        )),
                                        transcript::format_chat_markdown(display_text).into_owned(),
                                    )
                                    .markdown_extensions(crate::ui::math::extensions())
                                    .style(
                                        gpui::component::text::TextViewStyle::default().table_head(
                                            crate::ui::appearance::markdown_table_head_style(cx),
                                        ),
                                    )
                                    .scrollable(false)
                                    .selectable(true)
                                    .on_link_click(
                                        Self::chat_link_handler_for(member_work_dir.clone(), cx),
                                    ),
                                    member_work_dir,
                                    Some(self.image_preview_callback(cx)),
                                ),
                                cx,
                            )),
                    )
                })
                .when_some(reply.error.as_deref(), |d, error| {
                    d.child(error_message("reply-error", error, cx))
                })
        });
        let footer_id =
            SharedString::from(format!("group-reply-footer-{}-{}", round.id, reply.slug));
        let footer = if let Some(status_text) = live_status_text {
            row()
                .id(footer_id)
                .h(GROUP_REPLY_FOOTER_HEIGHT)
                .flex_shrink_0()
                .self_start()
                .px_1()
                .items_center()
                .gap_2()
                .child(if waiting_user {
                    Icon::new(Asset::CircleAlert)
                        .with_size(px(13.))
                        .text_color(surfaces.warning)
                        .into_any_element()
                } else {
                    loading_bars(cx.theme().ring, 0.45).into_any_element()
                })
                .child(
                    row()
                        .items_center()
                        .gap_1p5()
                        .text_xs()
                        .child(if waiting_user {
                            div()
                                .text_color(surfaces.warning)
                                .child(status_text)
                                .into_any_element()
                        } else {
                            effects::breathe(
                                div().text_color(surfaces.sub).child(status_text),
                                SharedString::from(format!(
                                    "group-reply-breathe-{}-{}",
                                    round.id, reply.slug
                                )),
                                0.6,
                            )
                            .into_any_element()
                        })
                        .when_some(live_elapsed, |r, elapsed| {
                            r.child(div().text_color(surfaces.mut_fg.opacity(0.65)).child("·"))
                                .child(
                                    div()
                                        .text_color(surfaces.mut_fg.opacity(0.85))
                                        .child(elapsed),
                                )
                        }),
                )
        } else if let Some(placeholder) = display.placeholder {
            row()
                .id(footer_id)
                .h(GROUP_REPLY_FOOTER_HEIGHT)
                .flex_shrink_0()
                .self_start()
                .px_1()
                .items_center()
                .gap_1p5()
                .when(reply.state == State::Queued, |r| {
                    let queued_icon: AnyElement = if activity == MemberLiveActivity::Connecting {
                        effects::running_icon(px(12.), cx.theme().ring)
                    } else {
                        Icon::new(Asset::Clock)
                            .with_size(px(12.))
                            .text_color(surfaces.sub)
                            .into_any_element()
                    };
                    r.child(queued_icon)
                })
                .child(hint(placeholder, cx))
        } else {
            let copy_text = display_text.to_owned();
            let can_copy = !copy_text.trim().is_empty();
            let elapsed = reply.elapsed();
            let completed_at = reply.completed_at();
            let has_time_meta = elapsed.is_some() || completed_at.is_some();
            row()
                .id(footer_id)
                .role(Role::Group)
                .aria_label(t("Message actions", "消息操作"))
                .h(GROUP_REPLY_FOOTER_HEIGHT)
                .flex_shrink_0()
                .self_start()
                .when(!can_copy, |r| r.px_1())
                .items_center()
                .gap_1p5()
                .opacity(if is_latest_round { 0.78 } else { 0. })
                .group_hover(group_key.clone(), |style| style.opacity(1.))
                .hover(|style| style.opacity(1.))
                .when(can_copy, |r| {
                    r.child(
                        Clipboard::new(SharedString::from(format!(
                            "copy-group-reply-{}-{}",
                            round.id, reply.slug
                        )))
                        .value(copy_text)
                        .tooltip(t("Copy message", "复制消息"))
                        .accessibility_label(t("Copy message", "复制消息")),
                    )
                })
                .when(can_copy && has_time_meta, |r| {
                    r.child(div().w(px(1.)).h(px(12.)).mx_0p5().bg(surfaces.line))
                })
                .when(has_time_meta, |r| {
                    r.child(
                        Icon::new(Asset::Clock)
                            .with_size(px(12.))
                            .text_color(surfaces.sub),
                    )
                })
                .when_some(elapsed, |r, elapsed| {
                    r.child(hint(transcript::elapsed_label(elapsed), cx))
                })
                .when_some(completed_at, |r, ended_at| {
                    let prefix = match reply.state {
                        State::Interrupted => t("Interrupted at", "中断于"),
                        State::Cancelled => t("Stopped at", "停止于"),
                        State::Failed => t("Failed at", "失败于"),
                        _ => t("Completed at", "完成于"),
                    };
                    r.child(hint(
                        format!("{prefix} {}", ended_at.format("%H:%M:%S")),
                        cx,
                    ))
                })
        };
        col()
            .id(SharedString::from(reply.slug.clone()))
            .group(group_key)
            .role(Role::Group)
            .aria_label(tf!("{}'s reply", "{} 的回复", reply.name))
            .self_start()
            .max_w(relative(0.88))
            .gap_0p5()
            .min_w_0()
            .child(
                col()
                    .min_w_0()
                    .gap_1p5()
                    .child(title)
                    .when_some(bubble, |d, bubble| d.child(bubble)),
            )
            .child(footer)
    }

    fn group_round_attachments(
        &self,
        group_id: Uuid,
        round: &history::Round,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Option<Div> {
        if round.attachments.is_empty() {
            return None;
        }
        let round_id = round.id;
        let theme = cx.theme();
        let has_images = !round.attachments.images.is_empty();
        let has_files_or_ctx =
            !round.attachments.files.is_empty() || !round.attachments.contexts.is_empty();
        let mut container = col().min_w_0().gap_1p5();
        if has_images {
            let images_row = row().flex_wrap().gap_1p5().children(
                round
                    .attachments
                    .images
                    .iter()
                    .enumerate()
                    .filter_map(|(img_idx, image)| {
                        let render = self.groups.cached_round_image(round_id, img_idx, image)?;
                        let name = image.name.clone();
                        let tip = tf!(
                            "{name} ({}×{}) · Click to view full size",
                            "{name}（{}×{}）· 点击查看大图",
                            image.width,
                            image.height
                        );
                        Some(
                            div()
                                .id(SharedString::from(format!(
                                    "group-round-img-{round_id}-{img_idx}"
                                )))
                                .cursor_pointer()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(surfaces.accent_edge)
                                .bg(surfaces.card)
                                .overflow_hidden()
                                .hover(|s| s.border_color(theme.ring))
                                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    let Some(log) = s.groups.log(group_id).ok() else {
                                        return;
                                    };
                                    let Some(target_round) =
                                        log.rounds.iter().find(|r| r.id == round_id)
                                    else {
                                        return;
                                    };
                                    let mut items = Vec::new();
                                    let mut active_index = 0usize;
                                    for (i, meta) in
                                        target_round.attachments.images.iter().enumerate()
                                    {
                                        if let Some(rendered) =
                                            s.groups.cached_round_image(round_id, i, meta)
                                        {
                                            if i == img_idx {
                                                active_index = items.len();
                                            }
                                            let save_source = composer::decode_base64(&meta.data)
                                                .map(|bytes| {
                                                    let ext = if meta.mime_type.contains("jpeg")
                                                        || meta.mime_type.contains("jpg")
                                                    {
                                                        "jpg"
                                                    } else if meta.mime_type.contains("webp") {
                                                        "webp"
                                                    } else if meta.mime_type.contains("gif") {
                                                        "gif"
                                                    } else {
                                                        "png"
                                                    };
                                                    ImageSaveSource::Raw {
                                                        bytes: Arc::from(bytes),
                                                        extension: ext.to_owned(),
                                                    }
                                                })
                                                .unwrap_or_else(|| {
                                                    ImageSaveSource::Render(rendered.clone())
                                                });
                                            items.push(
                                                ImagePreviewItem::new(
                                                    rendered,
                                                    meta.name.clone(),
                                                    Some((meta.width, meta.height)),
                                                )
                                                .with_save_source(save_source),
                                            );
                                        }
                                    }
                                    if !items.is_empty() {
                                        s.click(
                                            Click::OpenImagePreview(ImagePreview::new(
                                                items,
                                                active_index,
                                            )),
                                            w,
                                            cx,
                                        );
                                    }
                                }))
                                .child(
                                    img(render)
                                        .max_w(px(180.))
                                        .max_h(px(136.))
                                        .rounded(px(9.))
                                        .object_fit(ObjectFit::Contain),
                                ),
                        )
                    }),
            );
            container = container.child(images_row);
        }
        if has_files_or_ctx {
            let mut chips = row().flex_wrap().gap_1p5();
            for (file_idx, file) in round.attachments.files.iter().enumerate() {
                let name = file.name.clone();
                let parsed_path = url::Url::parse(&file.uri)
                    .ok()
                    .and_then(|u| u.to_file_path().ok())
                    .map(Arc::<std::path::Path>::from);
                chips = chips.child(
                    div()
                        .id(SharedString::from(format!(
                            "group-round-file-{round_id}-{file_idx}"
                        )))
                        .flex()
                        .items_center()
                        .h(px(26.))
                        .px_2()
                        .gap_1p5()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(surfaces.accent_edge)
                        .bg(surfaces.card.opacity(0.85))
                        .text_xs()
                        .text_color(theme.foreground)
                        .when_some(parsed_path, |d, file_path| {
                            d.cursor_pointer()
                                .hover(|s| s.border_color(theme.ring))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(Click::SideTab(SideTab::Files), w, cx);
                                    if let Some(tree) = &s.panels.files {
                                        tree.update(cx, |tree, cx| {
                                            tree.open_preview(file_path.clone(), None, cx);
                                        });
                                    }
                                }))
                        })
                        .child(
                            Icon::new(Asset::FileText)
                                .with_size(px(12.))
                                .text_color(theme.primary),
                        )
                        .child(name),
                );
            }
            for (ctx_idx, ctx) in round.attachments.contexts.iter().enumerate() {
                let tip = ctx.content.clone();
                chips = chips.child(
                    div()
                        .id(SharedString::from(format!(
                            "group-round-ctx-{round_id}-{ctx_idx}"
                        )))
                        .flex()
                        .items_center()
                        .h(px(26.))
                        .px_2()
                        .gap_1p5()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(surfaces.accent_edge)
                        .bg(surfaces.card.opacity(0.85))
                        .text_xs()
                        .text_color(theme.foreground)
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .child(
                            Icon::new(Asset::FileText)
                                .with_size(px(12.))
                                .text_color(theme.primary),
                        )
                        .child(ctx.label.clone()),
                );
            }
            container = container.child(chips);
        }
        Some(container)
    }

    fn group_round_message(
        &self,
        group_id: Uuid,
        group: Option<&Group>,
        round: &history::Round,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let is_delegated = round.delegated_by.is_some() && !round.summary;
        let badges = round
            .mentions
            .as_deref()
            .map(|m| split_group_mentions(group, m))
            .unwrap_or_default();
        let full_message = round.message();
        let msg_group_key = SharedString::from(format!("group-round-msg-{}", round.id));
        let markdown_el = (!round.text.is_empty()).then(|| {
            let a11y = full_message.clone();
            div()
                .id("group-message")
                .role(Role::Label)
                .aria_label(a11y.clone())
                .aria_value(a11y)
                .child(crate::ui::appearance::markdown_accent(
                    crate::ui::markdown_image::attach_text_view(
                        TextView::markdown(
                            SharedString::from(format!("group-round-md-{}", round.id)),
                            transcript::format_chat_markdown(&round.text).into_owned(),
                        )
                        .markdown_extensions(crate::ui::math::extensions())
                        .style(
                            gpui::component::text::TextViewStyle::default()
                                .table_head(crate::ui::appearance::markdown_table_head_style(cx)),
                        )
                        .scrollable(false)
                        .selectable(true)
                        .on_link_click(Self::chat_link_handler(cx)),
                        self.view.work_dir.clone(),
                        Some(self.image_preview_callback(cx)),
                    ),
                    cx,
                ))
        });
        let attachments_el = self.group_round_attachments(group_id, round, surfaces, cx);
        let can_copy = !full_message.trim().is_empty();
        let action_bar = can_copy.then(|| {
            row()
                .id(SharedString::from(format!(
                    "group-round-actions-{}",
                    round.id
                )))
                .h(px(20.))
                .items_center()
                .when(!is_delegated, |r| r.self_end())
                .when(is_delegated, |r| r.self_start())
                .opacity(0.)
                .group_hover(msg_group_key.clone(), |s| s.opacity(1.))
                .hover(|s| s.opacity(1.))
                .child(
                    Clipboard::new(SharedString::from(format!("copy-group-round-{}", round.id)))
                        .value(full_message)
                        .tooltip(t("Copy message", "复制消息"))
                        .accessibility_label(t("Copy message", "复制消息")),
                )
        });

        if is_delegated {
            let title = row()
                .self_start()
                .items_center()
                .gap_1p5()
                .px_1()
                .child(hint(round.sender.clone(), cx))
                .children(badges.into_iter().map(|badge| {
                    let is_user = matches!(badge.as_str(), "@我" | "@me");
                    group_mention_pill(badge, is_user, surfaces, cx)
                }));
            col()
                .id(msg_group_key.clone())
                .group(msg_group_key)
                .self_start()
                .max_w(relative(0.88))
                .min_w_0()
                .gap_0p5()
                .child(
                    col().min_w_0().gap_1p5().child(title).child(
                        member_bubble(surfaces)
                            .when_some(attachments_el, |d, el| d.child(el))
                            .when_some(markdown_el, |d, el| d.child(el)),
                    ),
                )
                .when_some(action_bar, |d, bar| d.child(bar))
        } else {
            let header = row()
                .items_center()
                .flex_wrap()
                .gap_1p5()
                .child(hint(round.sender.clone(), cx))
                .children(
                    badges
                        .into_iter()
                        .map(|badge| group_mention_pill(badge, false, surfaces, cx)),
                );
            user_message_column(col().min_w_0().gap_0p5())
                .id(msg_group_key.clone())
                .group(msg_group_key)
                .child(
                    user_message_bubble(surfaces)
                        .child(header)
                        .when_some(attachments_el, |d, el| d.child(el))
                        .when_some(markdown_el, |d, el| d.child(el)),
                )
                .when_some(action_bar, |d, bar| d.child(bar))
        }
    }

    fn group_history(&self, id: Uuid, cx: &Context<Self>) -> Div {
        let mut body = chat_column().flex_shrink_0().py_4().gap_4();
        let group = self.view.library.group(id).map(|(_, g)| g);
        match self.groups.log(id) {
            Err(error) => body = body.child(error_message("group-error", &error.to_string(), cx)),
            Ok(log) => {
                let start = log.rounds.len().saturating_sub(self.groups.visible);
                if start > 0 {
                    body = body.child(
                        Button::new("earlier-rounds")
                            .label(t("Load earlier messages", "加载更早的消息"))
                            .ghost()
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.groups.scroll_follow.pause();
                                s.groups.visible += 40;
                                cx.notify();
                            })),
                    );
                }
                let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
                let visible_rounds = &log.rounds[start..];
                let last_round_index = visible_rounds.len().saturating_sub(1);
                body = body.children(visible_rounds.iter().enumerate().map(
                    |(round_index, round)| {
                        let is_latest_round = round_index == last_round_index;
                        col()
                            .id(SharedString::from(round.id.to_string()))
                            .gap_2()
                            .flex_shrink_0()
                            .when(round.via_reply.is_none(), |d| {
                                d.child(self.group_round_message(id, group, round, &surfaces, cx))
                            })
                            .children(round.replies.iter().enumerate().map(|(index, reply)| {
                                self.group_reply(
                                    round,
                                    index,
                                    reply,
                                    is_latest_round,
                                    &surfaces,
                                    cx,
                                )
                            }))
                    },
                ));
            }
        }
        let scroller = scroll_edges::VerticalScroll::new(
            col()
                .id("group-history")
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|s, event, w, cx| s.show_chat_selection_menu(event, w, cx)),
                )
                .child(body),
        )
        .track_scroll(&self.groups.scroll)
        .scrollbar()
        .flex_1();
        let show_jump = self
            .groups
            .scroll_follow
            .show_jump_button(&self.groups.scroll);
        let surface = Surfaces::new(cx).floating;
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .on_children_prepainted(cx.processor(|s, _, window, cx| {
                if s.groups.scroll_follow.sync_after_prepaint(&s.groups.scroll) {
                    let view = cx.entity_id();
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            }))
            .child(scroller)
            .when(show_jump, |viewport| {
                viewport.child(
                    div()
                        .absolute()
                        .bottom(px(12.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            Button::new("group-scroll-to-bottom")
                                .custom(
                                    ButtonCustomVariant::new(cx)
                                        .color(surface)
                                        .hover(surface.blend(cx.theme().secondary_hover))
                                        .active(surface.blend(cx.theme().button_active)),
                                )
                                .icon(Icon::new(Asset::ArrowDown))
                                .size(px(30.))
                                .rounded(cx.theme().radius_full())
                                .bg(surface)
                                .border_1()
                                .border_color(cx.theme().border)
                                .accessibility_label(t("Scroll to bottom", "回到底部"))
                                .tooltip(t("Scroll to bottom", "回到底部"))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.groups.scroll_follow.jump_to_bottom(&s.groups.scroll);
                                    cx.notify();
                                })),
                        ),
                )
            })
    }

    fn group_composer(&self, group: &Group, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let id = group.id;
        let running = group
            .members
            .iter()
            .any(|m| self.groups.pending(id, &m.slug).is_some());
        let has_text = !self.groups.input.read(cx).value().trim().is_empty();
        let attachment_draft = self.groups.attachment_drafts.get(&id);
        let has_attachments = attachment_draft.is_some_and(|d| !d.items.is_empty());
        let importing_attachments = attachment_draft.is_some_and(|d| d.importing.is_some());
        let has_payload = (has_text || has_attachments) && !importing_attachments;
        let send_key = self.settings.general.send_key.label();
        let host_name = group
            .members
            .iter()
            .find(|m| Some(&m.slug) == group.host.as_ref())
            .map(|m| m.name.as_str());
        let route_hint = host_name.map_or_else(
            || {
                t(
                    "Unmentioned messages go to all members",
                    "未点名默认发给全员",
                )
                .to_owned()
            },
            |name| {
                tf!(
                    "Unmentioned messages go to host {name}",
                    "未点名默认发给主持人 {name}"
                )
            },
        );
        let action_buttons = if running && !has_payload {
            row().gap_1().child(
                Button::new("send-group")
                    .primary()
                    .icon(Asset::Pause)
                    .w(px(48.))
                    .h(px(34.))
                    .rounded(px(10.))
                    .accessibility_label(t("Stop all", "全部停止"))
                    .tooltip(t("Stop all replying members", "停止全部正在回复的成员"))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if let Err(error) = s.group_stop(id, None, w, cx) {
                            s.push_notice(notices::NoticeLevel::Error, error.to_string(), cx);
                        }
                    })),
            )
        } else {
            row()
                .gap_1()
                .when(running, |d| {
                    d.child(
                        Button::new("group-composer-stop")
                            .ghost()
                            .icon(Asset::Pause)
                            .size(px(32.))
                            .rounded(px(9.))
                            .accessibility_label(t("Stop all", "全部停止"))
                            .tooltip(t("Stop all replying members", "停止全部正在回复的成员"))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if let Err(error) = s.group_stop(id, None, w, cx) {
                                    s.push_notice(
                                        notices::NoticeLevel::Error,
                                        error.to_string(),
                                        cx,
                                    );
                                }
                            })),
                    )
                })
                .child(
                    Button::new("send-group")
                        .primary()
                        .icon(Asset::CornerDownLeft)
                        .w(px(48.))
                        .h(px(34.))
                        .rounded(px(10.))
                        .accessibility_label(t("Send group message", "发送群消息"))
                        .tooltip(tf!(
                            "Send group message ({send_key})",
                            "发送群消息（{send_key}）"
                        ))
                        .disabled(!has_payload)
                        .on_click(cx.listener(|s, _, w, cx| s.send_group_input(w, cx))),
                )
        };
        let group_dark = cx.theme().is_dark();
        let group_ring = cx.theme().ring;
        let group_focus = if self.groups.input.focus_handle(cx).is_focused(window) {
            1.0_f32
        } else {
            0.0_f32
        };
        let group_radius = px(18.);
        col()
            .id("group-composer")
            .relative()
            .flex_shrink_0()
            .px_3p5()
            .pt_3()
            .pb_2p5()
            .gap_2()
            .rounded(group_radius)
            .bg(effects::frosted_glass_fill(
                &surfaces, group_ring, group_dark, true,
            ))
            .border_1()
            .border_color(composer_glass_border(
                &surfaces,
                group_ring,
                group_focus,
                group_dark,
            ))
            .shadow(effects::composer_glass_shadows(
                effects::glass_card_shadow(group_dark),
                group_focus,
                group_dark,
            ))
            .on_drop(cx.listener(move |s, paths: &ExternalPaths, _, cx| {
                let sources = paths
                    .paths()
                    .iter()
                    .cloned()
                    .map(AttachmentSource::File)
                    .collect();
                s.import_group_attachments(id, std::future::ready(Ok(sources)), cx);
            }))
            .child(effects::glass_rim(
                group_ring,
                group_radius,
                group_focus,
                group_dark,
            ))
            .when_some(attachment_draft, |d, draft| {
                d.when(!draft.items.is_empty(), |d| {
                    d.child(
                        row()
                            .id("group-draft-attachments")
                            .role(Role::Group)
                            .aria_label(t("Pending attachments", "待发附件"))
                            .flex_wrap()
                            .items_end()
                            .gap_2()
                            .children(
                                draft
                                    .items
                                    .iter()
                                    .map(|item| self.group_draft_attachment(item, id, cx)),
                            ),
                    )
                })
                .when(draft.importing.is_some(), |d| {
                    d.child(hint(t("Adding attachments…", "正在添加附件…"), cx))
                })
                .when_some(draft.error.as_ref(), |d, error| {
                    d.child(error_message("group-attachment-error", error, cx))
                })
            })
            .child(
                self.composer_input(cx)
                    .capture_action(cx.listener(
                        move |s, _: &gpui::component::input::Paste, _, cx| {
                            if s.paste_group_attachments(id, cx) {
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .capture_action(cx.listener(
                        |s, _: &gpui::component::input::Backspace, w, cx| {
                            s.select_mention_for_delete(true, w, cx);
                        },
                    ))
                    .capture_action(cx.listener(|s, _: &gpui::component::input::Delete, w, cx| {
                        s.select_mention_for_delete(false, w, cx);
                    }))
                    .child(
                        Textarea::new(&self.groups.input)
                            .token(|token, _, _| {
                                let trailing_gap =
                                    if token.token().text().ends_with(char::is_whitespace) {
                                        px(8.)
                                    } else {
                                        px(0.)
                                    };
                                let max_pill_width =
                                    (token.available_width() - trailing_gap).max(px(1.));
                                div().pr(trailing_gap).child(
                                    gpui::component::input::InputToken::new(token)
                                        .px_2()
                                        .max_w(max_pill_width),
                                )
                            })
                            .appearance(false)
                            .aria_label(t("Group message", "群聊消息")),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .items_center()
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("group-add-attachments")
                                    .ghost()
                                    .icon(Asset::Paperclip)
                                    .size(px(30.))
                                    .rounded(px(9.))
                                    .accessibility_label(t("Add attachments", "添加附件"))
                                    .tooltip(t(
                                        "Add attachments · Multi-select, drag & drop, or Ctrl+V",
                                        "添加附件 · 支持多选、拖入、Ctrl+V",
                                    ))
                                    .disabled(importing_attachments)
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.choose_group_attachments(id, cx);
                                    })),
                            )
                            .child(
                                Button::new("group-trigger-mention")
                                    .ghost()
                                    .icon(Asset::AtSign)
                                    .size(px(30.))
                                    .rounded(px(9.))
                                    .accessibility_label(t("Mention member", "点名群成员"))
                                    .tooltip(t(
                                        "Mention a member, @discuss, or @all (@)",
                                        "点名成员、@讨论 或 @全体（@）",
                                    ))
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.trigger_group_mention(w, cx);
                                    })),
                            )
                            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(surfaces.line))
                            .child(
                                Button::new("group-quick-discuss")
                                    .ghost()
                                    .small()
                                    .h(px(28.))
                                    .px_2()
                                    .rounded(px(8.))
                                    .label(t("@discuss", "@讨论"))
                                    .tooltip(t(
                                        "Members reply in order, each seeing prior replies",
                                        "按成员顺序依次发言，后发言者可看到前面观点",
                                    ))
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.apply_group_broadcast_prefix(t("discuss", "讨论"), w, cx);
                                    })),
                            )
                            .child(
                                Button::new("group-quick-all")
                                    .ghost()
                                    .small()
                                    .h(px(28.))
                                    .px_2()
                                    .rounded(px(8.))
                                    .label(t("@all", "@全体"))
                                    .tooltip(t(
                                        "All members reply in parallel",
                                        "所有成员同时并行回复",
                                    ))
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.apply_group_broadcast_prefix(t("all", "全体"), w, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .pl_1p5()
                                    .text_xs()
                                    .text_color(surfaces.sub)
                                    .child(route_hint),
                            ),
                    )
                    .child(action_buttons),
            )
    }

    pub(in crate::ui) fn render_group(
        &self,
        group: &Group,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        col()
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(self.group_header(group, cx))
            .child(self.group_history(group.id, cx))
            .child(
                chat_column()
                    .pb_3()
                    .gap_2()
                    .when_some(self.render_composer_popup(cx), |d, popup| d.child(popup))
                    .child(self.group_composer(group, window, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GROUP_REPLY_FOOTER_HEIGHT, GroupScrollFollow, MemberLiveActivity, SessionStatus, State,
        Surfaces, col, member_bubble, reply_status_display, row, scroll_edges,
        split_group_mentions, summarize_group_sidebar_status,
    };
    use gpui::{
        Bounds, Context, InteractiveElement, IntoElement, ParentElement, Pixels, Render,
        ScrollHandle, Styled, Window, div, point, prelude::FluentBuilder as _, px, relative,
    };

    #[test]
    fn sidebar_status_prioritizes_pending_running_queued_and_unread() {
        let s = summarize_group_sidebar_status(true, true, true, 2, 1, true);
        assert!(s.icon == Some(SessionStatus::Approval) && s.badge.as_deref() == Some("Approval"));

        let s = summarize_group_sidebar_status(false, true, true, 1, 0, false);
        assert!(s.icon == Some(SessionStatus::Question) && s.badge.as_deref() == Some("Question"));

        let s = summarize_group_sidebar_status(false, false, true, 1, 0, false);
        assert!(s.icon == Some(SessionStatus::Running) && s.badge.as_deref() == Some("Replying"));

        let s = summarize_group_sidebar_status(false, false, false, 1, 1, false);
        assert!(s.icon == Some(SessionStatus::Running) && s.badge.as_deref() == Some("1 replying"));

        let s = summarize_group_sidebar_status(false, false, false, 0, 1, false);
        assert!(s.icon == Some(SessionStatus::Queued) && s.badge.as_deref() == Some("Queued"));

        let s = summarize_group_sidebar_status(false, false, true, 0, 0, true);
        assert!(s.icon == Some(SessionStatus::Failed) && s.badge.as_deref() == Some("Error"));

        let s = summarize_group_sidebar_status(false, false, false, 0, 0, true);
        assert!(s.icon == Some(SessionStatus::Unread) && s.badge.is_none());

        let s = summarize_group_sidebar_status(false, false, false, 0, 0, false);
        assert!(s.icon.is_none() && s.badge.is_none());
    }

    #[test]
    fn reply_status_display_never_duplicates_header_and_placeholder() {
        let queued_seq = reply_status_display(
            State::Queued,
            true,
            Some("Gemini Neon"),
            MemberLiveActivity::Idle,
            true,
            false,
        );
        assert_eq!(queued_seq.header_badge, None);
        assert_eq!(
            queued_seq.placeholder.as_deref(),
            Some("Waiting for Gemini Neon…")
        );

        let queued_connecting = reply_status_display(
            State::Queued,
            false,
            None,
            MemberLiveActivity::Connecting,
            true,
            false,
        );
        assert_eq!(queued_connecting.header_badge, None);
        assert_eq!(
            queued_connecting.placeholder.as_deref(),
            Some("Connecting…")
        );

        let running_thinking = reply_status_display(
            State::Running,
            true,
            None,
            MemberLiveActivity::Thinking,
            true,
            false,
        );
        assert_eq!(running_thinking.header_badge, None);
        assert_eq!(running_thinking.placeholder.as_deref(), Some("Thinking"));

        let running_tool = reply_status_display(
            State::Running,
            true,
            None,
            MemberLiveActivity::RunningTool,
            true,
            false,
        );
        assert_eq!(running_tool.header_badge, None);
        assert_eq!(running_tool.placeholder.as_deref(), Some("Running tool…"));

        let running_streaming = reply_status_display(
            State::Running,
            true,
            None,
            MemberLiveActivity::Idle,
            false,
            false,
        );
        assert_eq!(running_streaming.header_badge, None);
        assert_eq!(running_streaming.placeholder.as_deref(), Some("Replying…"));

        let failed_with_error = reply_status_display(
            State::Failed,
            false,
            None,
            MemberLiveActivity::Idle,
            true,
            true,
        );
        assert_eq!(failed_with_error.header_badge, Some("Failed"));
        assert_eq!(failed_with_error.placeholder, None);

        let cancelled_empty = reply_status_display(
            State::Cancelled,
            false,
            None,
            MemberLiveActivity::Idle,
            true,
            false,
        );
        assert_eq!(cancelled_empty.header_badge, None);
        assert_eq!(cancelled_empty.placeholder.as_deref(), Some("Stopped"));
    }

    #[gpui::test]
    fn group_scroll_follow_sticks_to_bottom_during_streaming_and_respects_user_scroll_up(
        cx: &mut gpui::TestAppContext,
    ) {
        struct StreamHarness {
            scroll: ScrollHandle,
            follow: GroupScrollFollow,
            content_height: f32,
        }

        impl Render for StreamHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let height = self.content_height;
                div()
                    .w(px(320.))
                    .h(px(200.))
                    .flex()
                    .flex_col()
                    .on_children_prepainted(cx.processor(|this, _, window, cx| {
                        if this.follow.sync_after_prepaint(&this.scroll) {
                            let view = cx.entity_id();
                            window.on_next_frame(move |_, cx| cx.notify(view));
                        }
                    }))
                    .child(
                        scroll_edges::VerticalScroll::new(
                            col()
                                .id("test-group-history")
                                .child(div().w_full().h(px(height)).flex_shrink_0()),
                        )
                        .track_scroll(&self.scroll)
                        .flex_1(),
                    )
            }
        }

        let (view, cx) = cx.add_window_view(|_, _| StreamHarness {
            scroll: ScrollHandle::new(),
            follow: GroupScrollFollow::default(),
            content_height: 500.,
        });

        let draw_settle = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };

        // Initial layout snaps to bottom (500 - 200 = 300).
        draw_settle(cx);
        let (max_y, offset_y, following) = view.read_with(cx, |this, _| {
            (
                f32::from(this.scroll.max_offset().y),
                f32::from(this.scroll.offset().y),
                this.follow.following,
            )
        });
        assert!(following);
        assert!(
            (max_y + offset_y).abs() < 1.0,
            "max_y={max_y}, offset_y={offset_y}"
        );

        // Streaming adds a large jump (> 40px): still sticks to the exact bottom.
        view.update(cx, |this, cx| {
            this.content_height = 820.;
            cx.notify();
        });
        draw_settle(cx);
        let (max_y, offset_y, following) = view.read_with(cx, |this, _| {
            (
                f32::from(this.scroll.max_offset().y),
                f32::from(this.scroll.offset().y),
                this.follow.following,
            )
        });
        assert!(following);
        assert!(
            max_y > 600. && (max_y + offset_y).abs() < 1.0,
            "max_y={max_y}, offset_y={offset_y}"
        );

        // User scrolls up: pauses following and stays at user's position during further streaming.
        view.update(cx, |this, cx| {
            let current = this.scroll.offset();
            this.scroll
                .set_offset(point(current.x, current.y + px(120.)));
            cx.notify();
        });
        draw_settle(cx);
        let paused_offset = view.read_with(cx, |this, _| {
            assert!(!this.follow.following);
            assert!(this.follow.show_jump_button(&this.scroll));
            f32::from(this.scroll.offset().y)
        });

        view.update(cx, |this, cx| {
            this.content_height = 1050.;
            cx.notify();
        });
        draw_settle(cx);
        view.read_with(cx, |this, _| {
            assert!(!this.follow.following);
            assert!((f32::from(this.scroll.offset().y) - paused_offset).abs() < 1.0);
        });

        // User scrolls back down near bottom: resumes following automatically.
        view.update(cx, |this, cx| {
            let max_y = this.scroll.max_offset().y;
            this.scroll.set_offset(point(px(0.), -max_y + px(4.)));
            cx.notify();
        });
        draw_settle(cx);
        view.read_with(cx, |this, _| {
            assert!(this.follow.following);
            let dist = f32::from(this.scroll.max_offset().y + this.scroll.offset().y);
            assert!(dist.abs() < 1.0, "dist={dist}");
        });
    }

    #[gpui::test]
    fn group_reply_external_footer_keeps_bubble_and_total_height_stable_on_completion(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::component::{clipboard::Clipboard, text::TextView};
        use std::{cell::RefCell, rc::Rc};

        struct ReplyLayoutHarness {
            running: bool,
            text: &'static str,
            item_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
            bubble_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
        }

        impl Render for ReplyLayoutHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let surfaces = Surfaces::new(cx);
                let running = self.running;
                let item_bounds = self.item_bounds.clone();
                let bubble_bounds = self.bubble_bounds.clone();

                let title = row()
                    .self_start()
                    .h(px(20.))
                    .px_1()
                    .gap_1p5()
                    .items_center()
                    .child(div().text_xs().child("Antigravity"))
                    .when(running, |d| d.child(div().size(px(12.))))
                    .child(div().h(px(20.)).px_1p5().text_xs().child("轨迹"));

                let bubble = member_bubble(&surfaces).child(
                    TextView::markdown("test-group-reply-md", self.text)
                        .scrollable(false)
                        .selectable(true),
                );

                let footer = if running {
                    row()
                        .h(GROUP_REPLY_FOOTER_HEIGHT)
                        .flex_shrink_0()
                        .self_start()
                        .px_1()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(14.)).h(px(10.)))
                        .child(div().text_xs().child("正在回复… · 3秒"))
                } else {
                    row()
                        .h(GROUP_REPLY_FOOTER_HEIGHT)
                        .flex_shrink_0()
                        .self_start()
                        .items_center()
                        .gap_1p5()
                        .child(Clipboard::new("test-group-copy").value(self.text))
                        .child(div().w(px(1.)).h(px(12.)).mx_0p5())
                        .child(div().text_xs().child("用时 3 秒 完成于 12:48:05"))
                };

                div().w(px(520.)).p_4().child(
                    col()
                        .w_full()
                        .on_children_prepainted(move |bounds, _, _| {
                            *item_bounds.borrow_mut() = bounds.first().copied();
                        })
                        .child(
                            col()
                                .self_start()
                                .max_w(relative(0.88))
                                .gap_0p5()
                                .min_w_0()
                                .child(
                                    col()
                                        .min_w_0()
                                        .gap_1p5()
                                        .on_children_prepainted(move |bounds, _, _| {
                                            *bubble_bounds.borrow_mut() = bounds.get(1).copied();
                                        })
                                        .child(title)
                                        .child(bubble),
                                )
                                .child(footer),
                        ),
                )
            }
        }

        cx.update(gpui::component::init);
        let item_bounds = Rc::new(RefCell::new(None));
        let bubble_bounds = Rc::new(RefCell::new(None));
        let (view, cx) = cx.add_window_view(|_, _| ReplyLayoutHarness {
            running: true,
            text: "2",
            item_bounds: item_bounds.clone(),
            bubble_bounds: bubble_bounds.clone(),
        });

        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
        };

        draw(cx);
        let running_item = item_bounds.borrow().expect("running item bounds");
        let running_bubble = bubble_bounds.borrow().expect("running bubble bounds");

        view.update(cx, |this, cx| {
            this.running = false;
            cx.notify();
        });
        draw(cx);
        let done_item = item_bounds.borrow().expect("completed item bounds");
        let done_bubble = bubble_bounds.borrow().expect("completed bubble bounds");

        assert!(
            (f32::from(running_item.size.height) - f32::from(done_item.size.height)).abs() < 0.5,
            "total reply height jumped on completion: running={:?}, completed={:?}",
            running_item.size.height,
            done_item.size.height
        );
        assert!(
            (f32::from(running_bubble.size.height) - f32::from(done_bubble.size.height)).abs()
                < 0.5,
            "bubble height jumped on completion: running={:?}, completed={:?}",
            running_bubble.size.height,
            done_bubble.size.height
        );
        assert!(
            (f32::from(running_bubble.size.width) - f32::from(done_bubble.size.width)).abs() < 0.5,
            "bubble width jumped on completion: running={:?}, completed={:?}",
            running_bubble.size.width,
            done_bubble.size.width
        );
    }

    #[test]
    fn split_group_mentions_extracts_multi_word_members_and_keywords() {
        use crate::store::{Group, GroupMember};
        use uuid::Uuid;

        let group = Group {
            id: Uuid::new_v4(),
            name: "测试群".into(),
            members: [
                GroupMember::new("a".into(), "小甲".into()),
                GroupMember::new("b".into(), "小甲 助手".into()),
                GroupMember::new("c".into(), "CodeBuddy".into()),
            ]
            .into_iter()
            .collect(),
            host: None,
        };
        assert_eq!(
            split_group_mentions(Some(&group), "@小甲 助手 @小甲 @CodeBuddy"),
            vec!["@小甲 助手", "@小甲", "@CodeBuddy"]
        );
        assert_eq!(split_group_mentions(Some(&group), "@讨论"), vec!["@讨论"]);
        assert_eq!(split_group_mentions(Some(&group), "@我"), vec!["@我"]);
    }
}
