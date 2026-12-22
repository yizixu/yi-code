use super::*;
use acp::worker::{Delivery, Posted, Record};

impl Chats {
    pub(in crate::ui) fn handoff_busy(&self) -> bool {
        self.tasks.values().any(|chat| {
            chat.cli_job.is_some()
                || chat.phase.is_opening()
                || matches!(
                    chat.phase,
                    Phase::SwitchingMode | Phase::SwitchingModel | Phase::RestoringMode
                )
        })
    }

    pub(in crate::ui) fn has_active_turns(&self) -> bool {
        self.tasks.values().any(|chat| chat.active_turn.is_some())
    }
}

impl Workspace {
    pub(in crate::ui) fn detach_chats(&mut self) -> anyhow::Result<()> {
        self.save_callback_results()?;
        let mut clients = Vec::new();
        let mut active = self.ui_state.background_sessions.clone();
        for (slug, chat) in &self.chats.tasks {
            if !chat.showing_cache && !chat.phase.is_opening() && !chat.entries.is_empty() {
                let saved = self
                    .view
                    .library
                    .sessions()
                    .find(|task| task.slug == *slug)
                    .and_then(|task| task.acp.as_ref());
                self.chats.save_session_cache(slug, saved);
            }
            let park = self.cli_host && chat.phase == Phase::Idle && chat.active_turn.is_none();
            if (park
                || chat.active_turn.is_some()
                || self.ui_state.background_sessions.contains_key(slug))
                && let Some(client) = &chat.connection
            {
                active.insert(slug.clone(), client.id);
                clients.push((client, park));
            }
        }
        let previous = std::mem::replace(&mut self.ui_state.background_sessions, active);
        if let Err(error) = self.ui_state.save(&self.ui_state_dir) {
            self.ui_state.background_sessions = previous;
            if !clients.is_empty() || !self.ui_state.background_terminals.is_empty() {
                return Err(error);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        for (client, park) in &clients {
            client.detach(*park);
        }
        for (client, _) in clients {
            client.wait_detached(deadline);
        }
        self.chats.flush_session_cache();
        Ok(())
    }

    pub(in crate::ui) fn shutdown_chats_for_exit(&mut self) {
        let _ = self.save_callback_results();
        for (slug, chat) in &self.chats.tasks {
            if !chat.showing_cache && !chat.phase.is_opening() && !chat.entries.is_empty() {
                let saved = self
                    .view
                    .library
                    .sessions()
                    .find(|task| task.slug == *slug)
                    .and_then(|task| task.acp.as_ref());
                self.chats.save_session_cache(slug, saved);
            }
        }
        for chat in self.chats.tasks.values_mut() {
            chat.connection = None;
        }
        self.ui_state.background_sessions.clear();
        self.chats.flush_session_cache();
    }

    pub(super) fn deliver_chat(
        &mut self,
        slug: &str,
        generation: Uuid,
        delivery: Delivery,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self
            .chats
            .tasks
            .get_mut(slug)
            .filter(|chat| chat.generation == generation)
        else {
            return;
        };
        if delivery.previous {
            match delivery.record {
                Record::Event(acp::Event::Ready(session, restore, config)) => {
                    chat.session = Some(session);
                    chat.restore = Some(restore);
                    if let Some(config) = config {
                        chat.apply_config(config);
                    }
                }
                Record::Event(acp::Event::ConfigSet(Ok(config))) => chat.apply_config(config),
                Record::Event(acp::Event::Update(update)) => chat.update(*update),
                Record::Event(acp::Event::Usage(usage)) => chat.usage.merge(usage),
                Record::Event(acp::Event::InjectedPrompt(text)) => {
                    chat.injected_prompt = Some(text)
                }
                Record::Event(event @ acp::Event::HistoryReply { .. }) => {
                    self.chat_event(slug, generation, event, w, cx);
                }
                Record::Event(acp::Event::SteerResult(index, result)) => {
                    chat.message_replies
                        .confirm_steer(index, result.as_ref().err().map(String::as_str));
                    if let Some(Entry::Message(RoleInChat::User, _, _, Some(details))) =
                        chat.entries.get_mut(index)
                    {
                        details.steer = Some(if result.is_ok() {
                            SteerStatus::Confirmed
                        } else {
                            SteerStatus::Unconfirmed
                        });
                    }
                }
                Record::Posted(post) => chat.restore_post(post, true),
                Record::Finished(event, timing) => {
                    chat.notification_turn = None;
                    if let Some(turn) = chat.active_turn.take() {
                        let network_interrupted =
                            matches!(event, acp::Event::End(StopReason::EndTurn))
                                && replies::detect_network_interruption(
                                    &chat.entries[turn.first_entry..],
                                )
                                .is_some();
                        let outcome = match event {
                            acp::Event::End(reason) => {
                                replies::turn_outcome(reason, &chat.entries[turn.first_entry..])
                            }
                            acp::Event::PromptError(error) | acp::Event::Disconnected(error) => {
                                ReplyOutcome::Failed(error)
                            }
                            _ => return,
                        };
                        let interrupt_label = match &outcome {
                            ReplyOutcome::Cancelled => "本轮已取消",
                            ReplyOutcome::Failed(_) if network_interrupted => {
                                "网络中断，结果待核对"
                            }
                            ReplyOutcome::Failed(_) => "请求失败，结果待核对",
                            ReplyOutcome::Completed => "已中断",
                        };
                        if let ReplyOutcome::Failed(error) = &outcome {
                            chat.error = Some(error.clone());
                            chat.unread_completed_at = None;
                        } else {
                            chat.error = None;
                        }
                        chat.interrupt_tools(interrupt_label);
                        chat.message_replies.finish(
                            turn.messages,
                            &chat.entries[turn.first_entry..],
                            outcome,
                        );
                    }
                    if let Some(Entry::Message(RoleInChat::Agent, _, _, details)) =
                        chat.entries.last_mut()
                    {
                        *details = Some(MessageDetails::from(timing));
                    }
                }
                _ => {}
            }
            return;
        }
        let rejoining = self.ui_state.background_sessions.remove(slug).is_some();
        if rejoining {
            chat.extract_fork_context_from_history(&self.view.library, slug);
            if let Some((_, _, task)) = self.view.library.session_workspace(slug)
                && task.agent != Agent::CodexChat
            {
                chat.mark_acp_history_replies();
                chat.reply_keys = ReplyKeys::antigravity();
            }
            if let (Some(dir), Some(session)) = (&self.chats.reply_timing_dir, &chat.session) {
                match ReplyTimings::load(dir, slug, &session.id) {
                    Ok(timings) => chat.restore_reply_timings(timings),
                    Err(error) => chat.timing_error = Some(format!("{error:#}")),
                }
            }
            if let Some(writer) = &self.chats.session_cache {
                let saved_acp = self
                    .view
                    .library
                    .sessions()
                    .find(|task| task.slug == slug)
                    .and_then(|task| task.acp.as_ref());
                writer.save_chat(slug, chat, saved_acp);
            }
        }
        match delivery.record {
            Record::Finished(event, timing) => {
                if let Some(turn) = &mut chat.active_turn {
                    turn.finished = Some(timing);
                }
                self.chat_event(slug, generation, event, w, cx);
                if rejoining {
                    self.sync_antigravity_subagents(slug, cx);
                }
                return;
            }
            Record::Event(event) => {
                if rejoining && let acp::Event::Disconnected(error) = &event {
                    self.background_member_lost(slug, error, w, cx);
                    self.schedule_ui_state_save(cx);
                }
                self.chat_event(slug, generation, event, w, cx);
                if rejoining {
                    self.sync_antigravity_subagents(slug, cx);
                }
                return;
            }
            Record::Posted(post) => {
                let stopped = post.group.is_some_and(|round| {
                    !self
                        .view
                        .library
                        .member_group(slug)
                        .is_some_and(|group| self.groups.running(group.id, slug) == Some(round))
                });
                chat.restore_post(post, false);
                if stopped {
                    chat.group_turn = None;
                    if chat.send(acp::Input::Cancel) {
                        chat.phase = Phase::Cancelling;
                    }
                }
            }
            Record::Cancelling => {
                chat.phase = Phase::Cancelling;
                chat.permissions.clear();
                chat.questions.clear();
            }
            Record::Idle => {
                chat.phase = Phase::Idle;
                chat.notification_turn = None;
                chat.interrupt_tools("已中断");
                if !chat.entries.is_empty() && chat.error.is_none() {
                    chat.unread_completed_at = Some(chrono::Local::now());
                }
                if chat.models.is_none()
                    && chat.supports_fallback_model()
                    && let Some(task) = self.view.library.sessions().find(|task| task.slug == slug)
                    && let Some(model) = configured_default_model_for(
                        &self.view.library,
                        &self.settings.chat_defaults,
                        task,
                    )
                {
                    let resolved =
                        resolve_known_model_value(&self.ui_state.known_models, task.agent, model);
                    chat.enqueue_missing_model_default(&resolved);
                    chat.drive_defaults();
                }
            }
            Record::Detached => return,
        }
        chat.sync_transcript();
        if rejoining {
            self.sync_antigravity_subagents(slug, cx);
            self.schedule_ui_state_save(cx);
            self.drive_notifications(w, cx);
        }
        cx.notify();
    }
}

impl Chat {
    fn restore_post(&mut self, post: Posted, previous: bool) {
        let images = post
            .images
            .iter()
            .filter_map(attachments::render_image)
            .collect();
        self.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            post.display,
            Some(MessageDetails {
                notification: post.message.filter(|_| post.notification),
                ended_at: Some(post.at.with_timezone(&chrono::Local)),
                images,
                image_attachments: post.images,
                steer: post.steer.map(|_| SteerStatus::Pending),
                ..Default::default()
            }),
        ));
        if post.steer.is_none() {
            self.notification_turn = post.message.filter(|_| post.notification);
            self.helper_finished = false;
            self.helper_retry_after = None;
            if !previous {
                self.phase = Phase::Prompting;
                self.group_turn = post.group;
            }
            let elapsed = (chrono::Utc::now() - post.at).to_std().unwrap_or_default();
            self.active_turn = Some(ActiveTurn {
                first_entry: self.entries.len(),
                started_at: Instant::now()
                    .checked_sub(elapsed)
                    .unwrap_or_else(Instant::now),
                finished: None,
                messages: Vec::new(),
            });
        }
        if let (Some(id), Some(turn)) = (post.message, &mut self.active_turn) {
            self.message_replies.start(id, post.steer);
            turn.messages.push(id);
        }
    }
}
