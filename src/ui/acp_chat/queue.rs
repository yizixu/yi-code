use super::*;
use gpui::assets::IconName;

impl Workspace {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn message_queue(
        &self,
        slug: &str,
        surface: ChatSurface,
        chat: &Chat,
        queue: &VecDeque<QueuedMessage>,
        busy: bool,
        provider_available: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let disabled = busy || self.pending_command.is_some();
        let status = if chat.core.phase == Phase::Prompting {
            t("Queued", "已排队")
        } else {
            t("Queue paused", "队列已暂停")
        };
        let agent = self
            .view
            .library
            .sessions()
            .find(|s| s.slug == slug)
            .map_or(Agent::AntigravityChat, |s| s.agent);
        let generation = chat.generation;
        let list_id = drag_sort::SortListId::QueuedMessages(generation);
        let can_reorder = self.connection.is_none() && !disabled && queue.len() > 1;
        let ids: Vec<Uuid> = queue.iter().map(|m| m.id).collect();
        let frosted = self.settings.appearance.frosted_glass;
        let mut rows = Vec::with_capacity(queue.len());
        for (index, message) in queue.iter().enumerate() {
            let msg_id = message.id;
            let id = SharedString::from(format!("queued-message-{msg_id}"));
            let count = match self.connected_chat() {
                Some(view) => view
                    .read(cx)
                    .snapshot
                    .queue
                    .get(index)
                    .filter(|item| item.id == msg_id)
                    .map_or(0, |item| item.attachment_count),
                None => {
                    message.attachments.images.len()
                        + message.attachments.files.len()
                        + message.attachments.contexts.len()
                }
            };
            let text = if message.notification {
                t(
                    "Collaboration result · pending summary",
                    "协作结果 · 等待汇总",
                )
                .to_owned()
            } else {
                message.text.replace(['\n', '\r'], " ")
            };
            let raw_preview = if count == 0 {
                text
            } else {
                tf!("[Attachment × {count}] {text}", "[附件 × {count}] {text}")
                    .trim_end()
                    .to_owned()
            };
            let preview = short(&raw_preview, 120);
            let motion = drag_sort::slot_motion(&list_id, index, window, cx);
            let drag_list = list_id.clone();
            let spec = drag_sort::GhostSpec {
                label: SharedString::from(preview.clone()),
                subtitle: None,
                icon: drag_sort::GhostIcon::Asset(IconName::CornerDownLeft),
                icon_color: Some(cx.theme().ring),
                size: None,
                max_height: Some(px(32.)),
                radius: px(8.),
                compact: true,
                frosted,
            };
            let item = row()
                .id(SharedString::from(format!("queued-row-{msg_id}")))
                .h(px(32.))
                .w_full()
                .flex_shrink_0()
                .gap_1p5()
                .pl_1p5()
                .pr_1()
                .rounded(px(8.))
                .hover(|s| s.bg(cx.theme().foreground.opacity(0.05)))
                .when(can_reorder, |r| {
                    r.cursor_grab().on_drag(
                        drag_sort::DragQueuedMessage {
                            generation,
                            slot: index,
                            spec,
                        },
                        move |drag, _, _, cx| {
                            let mut spec = drag.spec.clone();
                            spec.size = drag_sort::begin_drag(
                                drag_list.clone(),
                                drag_sort::SortAxis::Vertical,
                                drag.slot,
                                cx,
                            );
                            drag_sort::DragGhost::spawn(spec, cx)
                        },
                    )
                })
                .when(can_reorder, |r| {
                    r.child(drag_sort::drag_grip(
                        cx.theme().muted_foreground.opacity(0.4),
                    ))
                })
                .child({
                    let tip = raw_preview.clone();
                    label(id, preview)
                        .aria_label(raw_preview)
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .truncate()
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                })
                .child(self.queued_message_menu(
                    slug,
                    surface,
                    chat,
                    message,
                    index,
                    count,
                    disabled,
                    provider_available,
                    cx,
                ));
            rows.push(drag_sort::wrap_animated_slot(item, motion, px(8.), cx));
        }

        let prepaint_list = list_id.clone();
        let move_list = list_id.clone();
        let drop_list = list_id;
        let reorder_slug = slug.to_owned();
        let resume_slug = slug.to_owned();
        let queue_col = col()
            .on_children_prepainted(move |bounds, _, cx| {
                drag_sort::record_layout(
                    prepaint_list.clone(),
                    drag_sort::SortAxis::Vertical,
                    bounds,
                    cx,
                );
            })
            .id(surface.id("queue-list"))
            .when(can_reorder, |c| {
                c.on_drag_move(cx.listener(
                    move |_, event: &DragMoveEvent<drag_sort::DragQueuedMessage>, _, cx| {
                        if event.drag(cx).generation == generation
                            && drag_sort::update_pointer(&move_list, event.event.position, None, cx)
                        {
                            cx.notify();
                        }
                    },
                ))
                .can_drop(move |drag, _, _| {
                    drag.downcast_ref::<drag_sort::DragQueuedMessage>()
                        .is_some_and(|d| d.generation == generation)
                })
                .on_drop(cx.listener(
                    move |s, drag: &drag_sort::DragQueuedMessage, w, cx| {
                        if drag.generation != generation {
                            return;
                        }
                        if let Some((from, to)) = drag_sort::take_drop(&drop_list, cx)
                            && from != to
                            && let (Some(&from_id), Some(&to_id)) = (ids.get(from), ids.get(to))
                        {
                            s.click(
                                Click::Chat(ChatAction::ReorderQueued(
                                    reorder_slug.clone(),
                                    generation,
                                    from_id,
                                    to_id,
                                )),
                                w,
                                cx,
                            );
                        }
                    },
                ))
            })
            .children(rows);

        composer_panel(&Surfaces::for_mode(frosted, cx), cx)
            .id(surface.id("queued-messages"))
            .role(Role::Group)
            .aria_label(t("Queued messages", "待发消息"))
            .child(
                panel_header(IconName::Clock, cx.theme().ring)
                    .child(
                        label(
                            surface.id("queued-status"),
                            tf!("{status} · {}", "{status} · {} 条", queue.len()),
                        )
                        .flex_1(),
                    )
                    .when(
                        chat.can_steer(agent)
                            && provider_available
                            && !disabled
                            && queue.iter().any(|m| !m.notification),
                        |d| d.child(hint(t("Ctrl+Enter to steer", "Ctrl+Enter 插话"), cx)),
                    )
                    .when(chat.core.phase == Phase::Idle, |d| {
                        d.child(
                            self.button(
                                surface.id("resume-message-queue"),
                                t("Resume", "继续发送"),
                                Click::Chat(ChatAction::ResumeQueue(
                                    resume_slug.clone(),
                                    chat.generation,
                                )),
                                disabled || !provider_available,
                                cx,
                            )
                            .small()
                            .ghost(),
                        )
                    }),
            )
            .child(scroll_edges::VerticalScroll::new(queue_col).max_h(px(108.)))
    }

    #[allow(clippy::too_many_arguments)]
    fn queued_message_menu(
        &self,
        slug: &str,
        surface: ChatSurface,
        chat: &Chat,
        message: &QueuedMessage,
        index: usize,
        attachment_count: usize,
        disabled: bool,
        provider_available: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let agent = self
            .view
            .library
            .sessions()
            .find(|s| s.slug == slug)
            .map_or(Agent::AntigravityChat, |s| s.agent);
        let generation = chat.generation;
        let id = message.id;
        let workspace = cx.weak_entity();
        let target_slug = slug.to_owned();
        let can_edit = !message.notification
            && (self.connection.is_none() || attachment_count == 0)
            && chat.core.phase.accepts_input()
            && self.chat_surface_input(surface).read(cx).value().is_empty()
            && chat.draft_attachments.is_empty()
            && chat.attachment_import.is_none();
        let can_scratch = self.connection.is_none()
            && !message.notification
            && attachment_count == 0
            && !message.text.trim().is_empty();
        let actions = [
            (
                t("Steer current turn", "插入当前轮"),
                IconName::CornerDownLeft,
                QueuedAction::Steer,
                provider_available && chat.can_steer(agent),
                false,
            ),
            (
                t("Move to front", "移到队首"),
                IconName::ArrowUpToLine,
                QueuedAction::MoveToFront,
                index != 0,
                false,
            ),
            (
                t("Edit", "取回编辑"),
                IconName::Pencil,
                QueuedAction::Edit,
                can_edit,
                false,
            ),
            (
                t("Move to scratchpad", "转为随手记"),
                IconName::FilePenLine,
                QueuedAction::MoveToScratchpad,
                can_scratch,
                false,
            ),
            (
                t("Remove from queue", "移出队列"),
                IconName::Trash,
                QueuedAction::Remove,
                true,
                true,
            ),
        ];
        Button::new(SharedString::from(format!("queued-message-menu-{id}")))
            .small()
            .ghost()
            .icon(IconName::Ellipsis)
            .accessibility_label(tf!(
                "Queued message actions · #{}",
                "待发消息操作 · 第 {} 条",
                index + 1
            ))
            .tooltip(t("Queued message actions", "待发消息操作"))
            .disabled(disabled)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for (label, icon, action, enabled, sep_before) in actions.iter().cloned() {
                    let workspace = workspace.clone();
                    let target_slug = target_slug.clone();
                    if sep_before {
                        menu = menu.separator();
                    }
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .icon(icon)
                            .disabled(!enabled)
                            .on_click(move |_, w, cx| {
                                let _ = workspace.update(cx, |s, cx| {
                                    s.click(
                                        Click::Chat(ChatAction::Queued(
                                            target_slug.clone(),
                                            generation,
                                            id,
                                            action,
                                        )),
                                        w,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                menu
            })
    }
}
