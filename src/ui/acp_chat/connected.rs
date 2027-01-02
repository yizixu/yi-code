//! Adapt engine subscriptions to the same Chat and controls used by the local workbench.
use super::*;
use crate::ui::session_view::{SessionUpdated, SessionView, Snapshot};
use agent_client_protocol::v1::schema::RequestPermissionRequest;
use anyhow::{Context as _, ensure};
use yi_engine::cli::{
    Client, Command as Request, ConfigOptions, Session as Action, SessionMessage,
};

impl Chats {
    pub(super) fn pending_messages(&self, slug: &str) -> Option<&VecDeque<QueuedMessage>> {
        if self.connected_states.is_some() {
            let queue = &self.tasks.get(slug)?.connected_queue;
            return (!queue.is_empty()).then_some(queue);
        }
        self.queues.as_ref().ok()?.get(slug)
    }
}

impl Workspace {
    pub(super) fn connected_chat(&self) -> Option<&Entity<SessionView>> {
        self.connection.as_ref()?.chat.as_ref()
    }

    pub(in crate::ui) fn connected_chat_busy(&self, cx: &App) -> bool {
        self.connection.as_ref().is_some_and(|connection| {
            !connection.can_write()
                || connection.chat.as_ref().is_none_or(|chat| {
                    let view = chat.read(cx);
                    !view.can_write() || view.is_busy()
                })
        })
    }

    pub(super) fn search_connected_history(&self, cx: &mut Context<Self>) {
        if let Some(chat) = self.connected_chat() {
            let keyword = self.chats.search_input.read(cx).value().to_string();
            chat.update(cx, |view, cx| view.search_history(keyword, cx));
        }
    }

    pub(in crate::ui) fn connected_draft_pending(&self, slug: &str, cx: &App) -> bool {
        let active = self
            .connected_chat()
            .is_some_and(|view| view.read(cx).id == slug);
        let chat = self.chats.tasks.get(slug);
        let has_text = if active {
            !self.chats.input.read(cx).value().trim().is_empty()
        } else {
            chat.is_some_and(|chat| !chat.draft.trim().is_empty())
        };
        has_text
            || chat.is_some_and(|chat| {
                !chat.draft_attachments.is_empty() || chat.attachment_import.is_some()
            })
    }

    pub(in crate::ui) fn select_connected_chat(
        &mut self,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.connection.as_mut() else {
            return;
        };
        let writable = connection.can_write();
        if let Some(current) = &connection.chat {
            let slug = current.read(cx).id.clone();
            if Some(&slug) == id.as_ref() {
                if current.read(cx).host_writable != writable {
                    current.update(cx, |view, cx| {
                        view.host_writable = writable;
                        view.restore_history(window, cx);
                        cx.notify();
                    });
                    cx.notify();
                }
                return;
            }
            if let Some(chat) = self.chats.tasks.get_mut(&slug) {
                chat.draft = self.chats.input.read(cx).value().to_string();
            }
            current.update(cx, |view, _| view.stop_watching());
            connection.chat = None;
        }
        self.chats.popup.close();
        self.chats.reset_search();
        self.chats.model_popover_open = None;
        self.chats.details_expanded.clear();
        let Some(id) = id else { return };
        // A subscription is shorter-lived than its draft. An in-flight attachment import
        // must still complete against this same chat after switching machines or tabs.
        let chat = self.chats.tasks.entry(id.clone()).or_insert_with(|| Chat {
            generation: Uuid::new_v4(),
            ..Default::default()
        });
        let draft = std::mem::take(&mut chat.draft);
        self.chats.input.update(cx, |input, cx| {
            references::restore(input, &draft, window, cx)
        });
        let session = cx.new(|cx| {
            let mut view = SessionView::new(connection.client.clone(), id, true, window, cx);
            view.host_writable = writable;
            view
        });
        connection.chat = Some(session.clone());
        cx.subscribe_in(
            &session,
            window,
            |workspace, session, event: &SessionUpdated, window, cx| {
                if workspace.connected_chat() != Some(session) {
                    return;
                }
                workspace.project_chat(session, window, cx);
                if event.refresh_list
                    || workspace
                        .connection
                        .as_ref()
                        .is_some_and(|c| c.refresh_pending)
                {
                    workspace.refresh_connection(window, cx);
                }
            },
        )
        .detach();
        cx.observe(&session, |_, _, cx| cx.notify()).detach();
        self.project_chat(&session, window, cx);
    }

    fn project_chat(
        &mut self,
        session: &Entity<SessionView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = session.read(cx);
        let id = view.id.clone();
        let Some(chat) = self.chats.tasks.get_mut(&id) else {
            return;
        };
        let snapshot = &view.snapshot;
        let slots = &view.config.slots;
        chat.models = slots.models.clone();
        chat.thoughts = slots.thoughts.clone();
        chat.speeds = slots.speeds.clone();
        chat.modes = slots.modes.clone();
        chat.error = view.error().map(str::to_owned);
        if !snapshot.session_id.is_empty() {
            chat.sync_connected_snapshot(snapshot);
        } else {
            chat.core.phase = Phase::Connecting;
            chat.showing_cache = !chat.entries.is_empty();
        }
        let question = chat.core.questions().front().cloned();
        chat.question_cards
            .retain(|token, _| question.as_ref().is_some_and(|(id, _)| id == token));
        if let Some((token, question)) = question {
            chat.question_cards
                .entry(token)
                .or_insert_with(|| questions::QuestionCard::new(token, question, window, cx));
        }
        Self::bind_transcript_scroll(&id, &chat.transcript, cx);
        if let Some(popover) = self.chats.model_popover_view.borrow().as_ref() {
            let _ = popover.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    pub(super) fn mark_connected_read(&self, window: &Window, cx: &mut Context<Self>) {
        if let Some(session) = self.connected_chat()
            && session.read(cx).should_mark_read(window)
        {
            let session = session.clone();
            cx.defer_in(window, move |workspace, window, cx| {
                if workspace.connected_chat() == Some(&session)
                    && workspace.is_session_actively_viewed(&session.read(cx).id, window)
                {
                    session.update(cx, |view, cx| view.mark_read(window, cx));
                }
            });
        }
    }

    pub(super) fn connected_action(
        &mut self,
        action: ChatAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.connected_chat().cloned() else {
            return;
        };
        if self.connected_chat_busy(cx) && !matches!(action, ChatAction::ScrollToBottom(_)) {
            return;
        }
        let view = session.read(cx);
        let id = view.id.clone();
        let Some(chat) = self.chats.tasks.get_mut(&id) else {
            return;
        };
        let generation = chat.generation;
        let matches = |slug: &str, version: Uuid| slug == id && version == generation;
        let snapshot = &view.snapshot;
        let turn = snapshot.active_messages.first().copied();
        let (label, command) = match action {
            ChatAction::ScrollToBottom(slug) if slug == id => {
                chat.follow_reply();
                cx.notify();
                return;
            }
            ChatAction::Open(slug) if slug == id => (
                t("Load session history", "加载会话历史"),
                Action::Connect { id },
            ),
            ChatAction::Send(slug, version) if matches(&slug, version) => {
                self.send_connected(session, None, window, cx);
                return;
            }
            ChatAction::Steer(slug, version, true)
                if matches(&slug, version) && snapshot.can_steer =>
            {
                self.send_connected(session, turn, window, cx);
                return;
            }
            ChatAction::Steer(slug, version, false)
                if matches(&slug, version) && snapshot.can_steer =>
            {
                let Some(item) = snapshot.queue.iter().find(|m| !m.notification) else {
                    return;
                };
                (
                    t("Steer", "插话"),
                    Action::Steer {
                        id,
                        message: item.id,
                        turn,
                    },
                )
            }
            ChatAction::Cancel(slug, version) if matches(&slug, version) && snapshot.running() => (
                t("Cancel turn", "取消本轮"),
                Action::Cancel { id, message: turn },
            ),
            ChatAction::Queued(slug, version, message, op) if matches(&slug, version) => match op {
                QueuedAction::Steer if snapshot.can_steer => {
                    (t("Steer", "插话"), Action::Steer { id, message, turn })
                }
                QueuedAction::MoveToFront => (
                    t("Move to front", "移到队首"),
                    Action::MoveToFront { id, message },
                ),
                QueuedAction::Remove => (
                    t("Remove from queue", "移出队列"),
                    Action::Dequeue { id, message },
                ),
                QueuedAction::Edit => {
                    self.edit_connected_message(session, message, window, cx);
                    return;
                }
                _ => return,
            },
            ChatAction::ResumeQueue(slug, version) if matches(&slug, version) => {
                (t("Resume queue", "恢复队列"), Action::Resume { id })
            }
            ChatAction::SetConfig(slug, version, key, value)
                if matches(&slug, version) && snapshot.configurable =>
            {
                let Ok(slot) = view.config.slots.resolve(&key.0) else {
                    return;
                };
                if slot.current == value || !slot.choices.iter().any(|choice| choice.value == value)
                {
                    return;
                }
                (
                    t("Change session settings", "修改会话配置"),
                    Action::Config {
                        id,
                        options: ConfigOptions::single(key.0.to_string(), value.0.to_string()),
                    },
                )
            }
            ChatAction::Decide(slug, version, request, option) if matches(&slug, version) => (
                t("Review request", "审批请求"),
                Action::Approve {
                    id,
                    request,
                    option: option.0.to_string(),
                    confirm: true,
                },
            ),
            ChatAction::Question(slug, version, request, action) if matches(&slug, version) => {
                if view.can_write()
                    && !view.is_busy()
                    && let Some(card) = chat.question_cards.get_mut(&request)
                    && let Some(answer) = card.handle(action, window, cx)
                {
                    session.update(cx, |view, cx| view.answer(request, answer, window, cx));
                }
                cx.notify();
                return;
            }
            _ => return,
        };
        session.update(cx, |view, cx| {
            view.execute(label.into(), command, window, cx)
        });
    }

    fn send_connected(
        &mut self,
        session: Entity<SessionView>,
        steer: Option<Uuid>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let id = session.read(cx).id.clone();
        let Some(chat) = self.chats.tasks.get(&id) else {
            return;
        };
        let text = self.chats.input.read(cx).value().to_string();
        if chat.attachment_import.is_some()
            || (text.trim().is_empty() && chat.draft_attachments.is_empty())
        {
            return;
        }
        let (attachments, _) = attachments::payload(&chat.draft_attachments);
        let attachment_ids: Vec<_> = chat.draft_attachments.iter().map(|file| file.id).collect();
        let weak = cx.weak_entity();
        session.update(cx, |view, cx| {
            view.execute_with(
                t("Send message", "发送消息").into(),
                move |client| {
                    let receipt = send_message(&client, &id, &text, attachments)?;
                    // Delivery is committed before an optional steer. A missed turn must never
                    // restore the submitted draft and encourage a duplicate delivery.
                    let error = steer.and_then(|turn| {
                        let action = Action::Steer {
                            id: id.clone(),
                            message: receipt,
                            turn: Some(turn),
                        };
                        client.call_connected(Request::Session { action }).err()
                    });
                    Ok((id, text, error))
                },
                move |(id, text, error), view, window, cx| {
                    if let Some(error) = error {
                        view.report_error(tf!(
                            "Message sent, steer failed: {error:#}",
                            "消息已提交，插话失败：{error:#}"
                        ));
                    }
                    let _ = weak.update(cx, |workspace, cx| {
                        if let Some(chat) = workspace.chats.tasks.get_mut(&id) {
                            chat.draft_attachments
                                .retain(|item| !attachment_ids.contains(&item.id));
                            chat.follow_reply();
                        }
                        if task(&workspace.view).is_some_and(|session| session.slug == id)
                            && workspace.chats.input.read(cx).value().as_str() == text
                        {
                            workspace.consume_staged_scratch_notes(&id);
                            workspace
                                .chats
                                .input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            if workspace.is_session_actively_viewed(&id, window) {
                                workspace.chats.input.focus_handle(cx).focus(window, cx);
                            }
                        }
                        cx.notify();
                    });
                },
                window,
                cx,
            );
        });
    }

    fn edit_connected_message(
        &self,
        session: Entity<SessionView>,
        message: Uuid,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.chats.input.clone();
        if !input.read(cx).value().is_empty() {
            return;
        }
        session.update(cx, |view, cx| {
            let id = view.id.clone();
            view.execute_with(
                t("Edit", "取回编辑").into(),
                move |client| {
                    // Watch previews can be truncated. Fetch the complete text before dequeuing.
                    let queue = client.call_connected(Request::Session {
                        action: Action::Queue { id: id.clone() },
                    })?;
                    let item = serde_json::from_value::<Vec<QueuedMessage>>(queue)?
                        .into_iter()
                        .find(|item| item.id == message)
                        .context(t("Message is no longer queued", "消息已离开队列"))?;
                    ensure!(
                        !item.notification && item.attachments.is_empty(),
                        t(
                            "Only text messages can be edited here",
                            "只能取回纯文本消息"
                        )
                    );
                    client.call_connected(Request::Session {
                        action: Action::Dequeue { id, message },
                    })?;
                    Ok(item.text)
                },
                move |mut text, _, window, cx| {
                    let current = input.read(cx).value();
                    if !current.is_empty() {
                        text.push('\n');
                        text.push_str(&current);
                    }
                    input.update(cx, |input, cx| {
                        references::restore(input, &text, window, cx)
                    });
                    input.focus_handle(cx).focus(window, cx);
                },
                window,
                cx,
            );
        });
    }
}

impl Chat {
    fn sync_connected_snapshot(&mut self, snapshot: &Snapshot) {
        self.showing_cache = false;
        let phase = if snapshot.running() {
            Phase::Prompting
        } else if snapshot.status == "connecting" {
            Phase::Connecting
        } else {
            Phase::Idle
        };
        self.core = Session::new(phase);
        self.runtime_steering_supported = Some(snapshot.can_steer);
        for approval in &snapshot.approvals {
            let request = RequestPermissionRequest::new(
                SessionId::new(snapshot.session_id.clone()),
                approval.tool_call.clone(),
                approval.options.clone(),
            );
            self.core.request_permission(approval.id, Box::new(request));
        }
        for question in &snapshot.questions {
            self.core.ask(question.id, question.question.clone());
        }
        self.connected_queue = snapshot
            .queue
            .iter()
            .map(|item| QueuedMessage {
                id: item.id,
                text: item.text.to_string(),
                notification: item.notification,
                origin_turn: None,
                steer_attempted: false,
                attachments: Attachments::default(),
            })
            .collect();
        let messages = &snapshot.messages;
        let common = self.entries.iter().zip(messages).take_while(|(entry, message)| {
            matches!(entry, Entry::Message(role, _, text, _) if (*role == RoleInChat::User) == (message.role == "user") && text == message.text.as_str())
        }).count();
        let had_active_turn = self.active_turn.is_some();
        let delta_text: Option<String> = if snapshot.running() && had_active_turn {
            let mut appended = String::new();
            for (idx, message) in messages.iter().enumerate().skip(common) {
                if message.role == "user" {
                    continue;
                }
                let prev = self.entries.get(idx).and_then(|entry| match entry {
                    Entry::Message(RoleInChat::Agent, _, text, _) => Some(text.as_str()),
                    _ => None,
                });
                match prev {
                    Some(prev) if message.text.starts_with(prev) => {
                        appended.push_str(&message.text[prev.len()..]);
                    }
                    Some(prev) if message.text.len() > prev.len() => {
                        let start = message.text.floor_char_boundary(prev.len());
                        appended.push_str(&message.text[start..]);
                    }
                    None => appended.push_str(message.text.as_str()),
                    _ => {}
                }
            }
            (!appended.is_empty()).then_some(appended)
        } else {
            None
        };
        if messages.len() < self.entries.len() {
            self.transcript = Transcript::default();
            self.reading = ReadingState::Following;
        }
        self.entries.truncate(common);
        self.entries
            .extend(messages[common..].iter().map(|message| {
                let role = if message.role == "user" {
                    RoleInChat::User
                } else {
                    RoleInChat::Agent
                };
                Entry::Message(role, None, message.text.to_string(), None)
            }));
        if snapshot.running() {
            let first_entry = self
                .entries
                .iter()
                .rposition(|entry| matches!(entry, Entry::Message(RoleInChat::User, ..)))
                .map_or(0, |i| i + 1);
            if self
                .active_turn
                .as_ref()
                .is_none_or(|turn| turn.first_entry != first_entry)
            {
                self.active_turn = Some(ActiveTurn {
                    first_entry,
                    started_at: Instant::now(),
                    finished: None,
                });
                self.token_speed.reset();
            } else if !snapshot.approvals.is_empty() || !snapshot.questions.is_empty() {
                self.token_speed.pause_for_human(Instant::now());
            } else if let Some(delta) = delta_text {
                self.token_speed.record_text(&delta, Instant::now());
            }
        } else {
            self.active_turn = None;
            self.token_speed.reset();
        }
        self.sync_transcript();
        if common < messages.len() {
            self.transcript.invalidate_search(common);
            self.transcript.remeasure_rows(common..messages.len());
            if self.reading == ReadingState::History {
                self.reading = ReadingState::UnreadReply;
            }
        }
    }
}

fn send_message(
    client: &Client,
    id: &str,
    text: &str,
    mut attachments: Attachments,
) -> anyhow::Result<Uuid> {
    let mut paths = Vec::new();
    for file in std::mem::take(&mut attachments.files) {
        paths.push(
            url::Url::parse(&file.uri)?
                .to_file_path()
                .ok()
                .context(t("Invalid attachment path", "附件路径无效"))?,
        );
    }
    // Image drafts contain normalized PNG bytes, including photos pasted from the clipboard.
    let mut images = Vec::new();
    for image in std::mem::take(&mut attachments.images) {
        let dir = tempfile::tempdir()?;
        let filename = std::path::Path::new(&image.name)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("image");
        let path = dir.path().join(format!("{filename}.png"));
        std::fs::write(
            &path,
            composer::decode_base64(&image.data).context(t("Invalid image", "图片格式无效"))?,
        )?;
        images.push(dir);
        paths.push(path);
    }
    let message = SessionMessage {
        text: Some(attachments.prompt_text(text).into_owned()),
        attach: paths,
        ..Default::default()
    };
    let receipt = client.call_connected(Request::Session {
        action: Action::Send {
            id: id.to_owned(),
            message: Box::new(message),
            notify: false,
            batch: None,
        },
    })?;
    let error = t(
        "Host did not return a valid message receipt",
        "宿主未返回有效的消息回执",
    );
    ensure!(receipt["session_id"] == id, error);
    Ok(Uuid::parse_str(
        receipt["message_id"].as_str().context(error)?,
    )?)
}
