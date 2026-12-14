use super::*;
use gpui::assets::IconName;

impl Workspace {
    pub(super) fn message_queue(
        &self,
        chat: &Chat,
        queue: &VecDeque<QueuedMessage>,
        busy: bool,
        provider_available: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let disabled = busy || self.pending_command.is_some();
        let status = if chat.phase == Phase::Prompting {
            "已排队"
        } else {
            "队列已暂停"
        };
        col()
            .id("queued-messages")
            .role(Role::Group)
            .aria_label("待发消息")
            .bg(Surfaces::new(cx).card)
            .border_1()
            .border_color(cx.theme().border)
            .rounded_lg()
            .p_1p5()
            .child(
                row()
                    .h(px(26.))
                    .justify_between()
                    .pl_1p5()
                    .child(hint(format!("{status} · {} 条", queue.len()), cx))
                    .when(chat.phase == Phase::Idle, |d| {
                        d.child(
                            self.button(
                                "resume-message-queue",
                                "继续发送",
                                Click::Chat(ChatAction::ResumeQueue(chat.generation)),
                                disabled || !provider_available,
                                cx,
                            )
                            .small()
                            .ghost(),
                        )
                    }),
            )
            .child(
                scroll_edges::VerticalScroll::new(col().id("queue-list").children(
                    queue.iter().enumerate().map(|(index, message)| {
                        let id = SharedString::from(format!("queued-message-{}", message.id));
                        let count =
                            message.attachments.images.len() + message.attachments.files.len();
                        let text = message.text.replace(['\n', '\r'], " ");
                        let raw_preview = if count == 0 {
                            text
                        } else {
                            format!("[附件 × {count}] {text}").trim_end().to_owned()
                        };
                        let preview = short(&raw_preview, 120);
                        row()
                            .h(px(32.))
                            .flex_shrink_0()
                            .gap_2()
                            .pl_1p5()
                            .pr_1()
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
                                chat,
                                message,
                                index,
                                disabled,
                                provider_available,
                                cx,
                            ))
                    }),
                ))
                .max_h(px(108.)),
            )
    }

    fn queued_message_menu(
        &self,
        chat: &Chat,
        message: &QueuedMessage,
        index: usize,
        disabled: bool,
        provider_available: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let generation = chat.generation;
        let id = message.id;
        let workspace = cx.weak_entity();
        let can_edit = chat.phase.accepts_input()
            && self.chats.input.read(cx).value().is_empty()
            && chat.draft_attachments.is_empty()
            && chat.attachment_import.is_none();
        let actions = [
            (
                "插入当前轮",
                IconName::CornerDownLeft,
                QueuedAction::Steer,
                provider_available && chat.can_steer(),
                false,
            ),
            (
                "移到队首",
                IconName::ArrowUpToLine,
                QueuedAction::MoveToFront,
                index != 0,
                false,
            ),
            (
                "取回编辑",
                IconName::Pencil,
                QueuedAction::Edit,
                can_edit,
                false,
            ),
            (
                "移出队列",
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
            .accessibility_label(format!("待发消息操作 · 第 {} 条", index + 1))
            .tooltip("待发消息操作")
            .disabled(disabled)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for (label, icon, action, enabled, sep_before) in actions.iter().cloned() {
                    let workspace = workspace.clone();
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
                                        Click::Chat(ChatAction::Queued(generation, id, action)),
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
