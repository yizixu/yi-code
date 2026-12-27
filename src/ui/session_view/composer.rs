use super::*;
use gpui::assets::IconName as Asset;

impl SessionView {
    fn choose_attachments(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("Add attachments", "添加附件").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = paths.await else { return };
            let _ = this.update(cx, |view, cx| {
                if view.busy {
                    return;
                }
                match result {
                    Ok(Some(paths)) => {
                        let mut files = view.attachments.clone();
                        for path in paths {
                            if !files.contains(&path) {
                                files.push(path);
                            }
                        }
                        match yi_engine::attachment::check_count(files.len()) {
                            Ok(()) => {
                                view.attachments = files;
                                if view.connected {
                                    view.error = None;
                                }
                            }
                            Err(error) => view.error = Some(error.to_string()),
                        }
                    }
                    Ok(None) => return,
                    Err(error) => {
                        view.error = Some(tf!(
                            "Failed to choose attachments: {error}",
                            "选择附件失败：{error}"
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn attachment_list(&self, surfaces: &Surfaces, cx: &Context<Self>) -> impl IntoElement {
        let files = self.attachments.iter().enumerate().map(|(index, path)| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            row()
                .rounded_md()
                .pl_2()
                .gap_1()
                .bg(surfaces.tint)
                .child(
                    div()
                        .max_w(px(180.))
                        .truncate()
                        .text_xs()
                        .child(name.to_string()),
                )
                .child(
                    Button::new(("remove-attachment", index))
                        .xsmall()
                        .ghost()
                        .icon(Asset::X)
                        .accessibility_label(tf!("Remove attachment {name}", "移除附件 {name}"))
                        .tooltip(path.to_string_lossy().into_owned())
                        .disabled(self.busy)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if !view.busy && index < view.attachments.len() {
                                view.attachments.remove(index);
                                cx.notify();
                            }
                        })),
                )
        });
        let items = row()
            .id("attachment-list")
            .flex_wrap()
            .gap_1()
            .children(files);
        VerticalScroll::new(items).scrollbar().max_h(px(90.))
    }

    pub(super) fn send(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(input) = &self.composer else { return };
        let text = input.read(cx).value();
        if text.trim().is_empty() && self.attachments.is_empty() {
            return;
        }
        let action = Session::Send {
            id: self.snapshot.session_id.clone(),
            message: Box::new(cli::SessionMessage {
                text: Some(text.to_string()),
                attach: self.attachments.clone(),
                ..Default::default()
            }),
            notify: false,
            batch: None,
        };
        self.execute(t("Send message", "发送消息").into(), action, window, cx);
    }

    pub(super) fn composer_panel(
        &self,
        input: &Entity<TextareaState>,
        surfaces: &Surfaces,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let label = if self.snapshot.running() || !self.snapshot.queue.is_empty() {
            t("Queue", "加入队列")
        } else {
            t("Send", "发送消息")
        };
        let focus = f32::from(input.focus_handle(cx).is_focused(window));
        let composer = acp_chat::composer_frame(ChatSurface::Main, surfaces, focus, cx)
            .when(!self.attachments.is_empty(), |d| {
                d.child(self.attachment_list(surfaces, cx))
            })
            .child(
                div()
                    .key_context("YiChatInput")
                    .on_action(cx.listener(|view, _: &SendChat, window, cx| view.send(window, cx)))
                    .child(
                        Textarea::new(input)
                            .appearance(false)
                            .aria_label(t("Chat message", "聊天消息"))
                            .disabled(self.busy),
                    ),
            )
            .child(
                row()
                    .justify_between()
                    .child(
                        row()
                            .min_w_0()
                            .flex_wrap()
                            .child(
                                Button::new("add-attachment")
                                    .small()
                                    .ghost()
                                    .icon(Asset::Paperclip)
                                    .accessibility_label(t("Add attachments", "添加附件"))
                                    .tooltip(t("Add attachments", "添加附件"))
                                    .disabled(self.busy)
                                    .on_click(
                                        cx.listener(|view, _, _, cx| view.choose_attachments(cx)),
                                    ),
                            )
                            .children(self.config_buttons(cx)),
                    )
                    .child(
                        Button::new("chat-action")
                            .primary()
                            .label(label)
                            .disabled(
                                !self.connected
                                    || self.busy
                                    || (self.attachments.is_empty()
                                        && input.read(cx).value().trim().is_empty()),
                            )
                            .on_click(cx.listener(|view, _, window, cx| view.send(window, cx))),
                    ),
            );
        acp_chat::chat_column()
            .flex_shrink_0()
            .py_3()
            .child(composer)
    }
}
