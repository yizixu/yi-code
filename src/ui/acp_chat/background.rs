use super::*;
use agent_client_protocol::v1::schema::StopReason;

const BACKGROUND_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

impl Workspace {
    fn can_suspend_chat(&self, task: &Conversation, chat: &Chat, cx: &App) -> bool {
        let slug = &task.slug;
        matches!(
            chat.restore,
            Some(acp::Restore::Load | acp::Restore::Resume)
        ) && task.acp.is_some()
            && task.acp == chat.session
            && !self.is_session_visible(slug)
            && !chat.send_on_connect
            && chat.group_turn.is_none()
            && chat.subagent_poll.is_none()
            && self.session_archive_blocker(slug, cx).is_none()
            && self
                .chats
                .queues
                .as_ref()
                .is_ok_and(|q| !q.awaiting_callbacks(slug))
            && !self.view.library.member_group(slug).is_some_and(|group| {
                self.groups.ready(group.id, slug) || self.groups.running(group.id, slug).is_some()
            })
    }

    pub(in crate::ui) fn release_idle_chats(&mut self, now: Instant, cx: &mut Context<Self>) {
        let mut released = false;
        for task in self.view.library.sessions() {
            let slug = &task.slug;
            let Some(chat) = self.chats.tasks.get(slug) else {
                continue;
            };
            if chat.core.connection().is_none() {
                continue;
            }
            let eligible = chat.core.phase == Phase::Idle && self.can_suspend_chat(task, chat, cx);
            let chat = self.chats.tasks.get_mut(slug).unwrap();
            if !eligible {
                chat.background_idle_since = None;
                continue;
            }
            // Saved conversation timestamps can predate this connection by days.
            let since = *chat.background_idle_since.get_or_insert(now);
            if now.duration_since(since) < BACKGROUND_IDLE_TIMEOUT {
                continue;
            }
            // Checking the transcript for daemon tasks is only needed before release.
            if chat.has_running_background_tasks() {
                chat.background_idle_since = None;
                continue;
            }
            self.chats.release_idle_connection(task);
            released = true;
        }
        if released {
            cx.notify();
        }
    }

    pub(in crate::ui) fn detach_chats(&mut self) -> anyhow::Result<()> {
        self.save_callback_results()?;
        let mut clients = Vec::new();
        let mut active = self.ui_state.background_sessions.clone();
        for (slug, chat) in &self.chats.tasks {
            if !chat.showing_cache && !chat.core.phase.is_opening() && !chat.entries.is_empty() {
                let saved = self
                    .view
                    .library
                    .sessions()
                    .find(|task| task.slug == *slug)
                    .and_then(|task| task.acp.as_ref());
                self.chats.save_session_cache(slug, saved);
            }
            // 群成员可能还在连接或应用配置，已落盘的排队轮次也需要接管。
            let Some(client) = chat.core.connection() else {
                continue;
            };
            let preparing_member = chat.core.phase != Phase::Idle
                && self
                    .view
                    .library
                    .member_group(slug)
                    .is_some_and(|group| self.groups.ready(group.id, slug));
            if chat.active_turn.is_some() || active.contains_key(slug) || preparing_member {
                active.insert(slug.clone(), client.id);
                clients.push(client);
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
        for client in &clients {
            client.detach(false);
        }
        for client in clients {
            client.wait_detached(deadline);
        }
        self.chats.flush_session_cache();
        Ok(())
    }

    pub(in crate::ui) fn shutdown_chats_for_exit(&mut self) {
        let _ = self.save_callback_results();
        for (slug, chat) in &self.chats.tasks {
            if !chat.showing_cache && !chat.core.phase.is_opening() && !chat.entries.is_empty() {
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
            chat.core.release();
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
        let actively_viewed = self.is_session_actively_viewed(slug, w);
        let Some(chat) = self
            .chats
            .tasks
            .get_mut(slug)
            .filter(|chat| chat.generation == generation)
        else {
            return;
        };
        if delivery.previous {
            if matches!(
                delivery.record,
                Record::Event(acp::Event::HistoryReply { .. })
            ) {
                self.chat_event(slug, generation, delivery, w, cx);
                return;
            }
            let is_previous = delivery.previous;
            let effect = chat.apply_delivery(&delivery);
            let previous_revision = chat.config_revision;
            match delivery.record {
                Record::Event(acp::Event::Ready(session, restore, config)) => {
                    chat.session = Some(session);
                    chat.restore = Some(restore);
                    if let Some(config) = config {
                        chat.apply_config(config);
                    }
                }
                Record::Event(acp::Event::ConfigSet(Ok(config))) => chat.apply_config(config),
                Record::Event(acp::Event::Update(update)) => {
                    let now = Instant::now();
                    let is_tool = matches!(
                        update.as_ref(),
                        SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_)
                    );
                    if !is_previous {
                        chat.record_stream_chunk(&update, now);
                    }
                    chat.update(*update);
                    if !is_previous && is_tool {
                        chat.sync_tool_stream_state(now);
                    }
                }
                Record::Event(acp::Event::Usage(usage)) => {
                    if !is_previous {
                        chat.settle_stream_usage(&usage, Instant::now());
                    }
                    chat.usage.merge(usage);
                }
                Record::Event(acp::Event::Permission(..))
                | Record::Event(acp::Event::Question(..)) => {
                    if !is_previous {
                        chat.token_speed.pause_for_human(Instant::now());
                    }
                }
                Record::Event(acp::Event::PermissionClosed(_))
                | Record::Event(acp::Event::QuestionClosed(_)) => {
                    if !is_previous {
                        chat.sync_tool_stream_state(Instant::now());
                    }
                }
                Record::Event(acp::Event::InjectedPrompt(text)) => {
                    chat.injected_prompt = Some(text)
                }
                Record::Event(acp::Event::SteeringSupported(supported)) => {
                    chat.runtime_steering_supported = Some(supported)
                }
                Record::Event(acp::Event::SteerResult(index, _)) => {
                    if let Effect::Steer(_, outcome) = effect {
                        let _ = chat.apply_steer_result(index, outcome);
                    }
                }
                Record::Posted(post) => chat.restore_post(post, true),
                Record::Finished(_, mut timing) => {
                    chat.notification_turn = None;
                    if !is_previous && timing.avg_tokens_per_sec.is_none() {
                        timing.avg_tokens_per_sec = chat
                            .token_speed
                            .average_tokens_per_sec(timing.elapsed, Instant::now());
                    }
                    if chat.active_turn.take().is_some() {
                        chat.token_speed.reset();
                        let Effect::Finished(outcome) = effect else {
                            return;
                        };
                        // 停放的 Worker 会把最后一轮作为历史回放，接管后仍需结算协助会话。
                        chat.helper_finished = outcome == ReplyOutcome::Completed
                            && self.view.library.session_workspace(slug).is_some_and(
                                |(_, _, task)| task.helper_for.is_some() && task.side_chat,
                            );
                        let interrupt_label = replies::interrupt_label(&outcome);
                        if let Some(error) = outcome.status().1 {
                            chat.set_error(error.to_owned());
                            if actively_viewed {
                                chat.mark_error_read();
                            }
                            chat.unread_completed_at = None;
                        } else {
                            chat.clear_error();
                        }
                        chat.interrupt_tools(interrupt_label);
                    }
                    if let Some(Entry::Message(RoleInChat::Agent, _, _, details)) =
                        chat.entries.last_mut()
                    {
                        *details = Some(MessageDetails::from(timing));
                    }
                }
                _ => {}
            }
            if chat.config_revision != previous_revision {
                cx.notify();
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
            if !matches!(
                delivery.record,
                Record::Posted(_)
                    | Record::Finished(..)
                    | Record::Event(acp::Event::Disconnected(_))
            ) && let Some(writer) = &self.chats.session_cache
            {
                let saved_acp = self
                    .view
                    .library
                    .sessions()
                    .find(|task| task.slug == slug)
                    .and_then(|task| task.acp.as_ref());
                writer.save_chat(slug, chat, saved_acp);
            }
        }
        if matches!(delivery.record, Record::Event(_) | Record::Finished(..)) {
            if rejoining && let Record::Event(acp::Event::Disconnected(error)) = &delivery.record {
                self.background_member_lost(slug, error, w, cx);
                self.schedule_ui_state_save(cx);
            }
            self.chat_event(slug, generation, delivery, w, cx);
            if rejoining {
                self.sync_antigravity_subagents(slug, cx);
            }
            return;
        }
        let parked = matches!(delivery.record, Record::Idle);
        chat.apply_delivery(&delivery);
        match delivery.record {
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
                    chat.send(acp::Input::Cancel);
                }
            }
            Record::Cancelling => {
                if chat.active_turn.is_some() {
                    chat.question_cards.clear();
                }
            }
            Record::Idle => {
                chat.notification_turn = None;
                chat.interrupt_tools(t("Interrupted", "已中断"));
                if !chat.entries.is_empty() && chat.error.is_none() {
                    chat.unread_completed_at = Some(chrono::Local::now());
                }
                if chat.models.is_none()
                    && chat.supports_fallback_model()
                    && let Some(task) = self.view.library.sessions().find(|task| task.slug == slug)
                {
                    if let Some(saved_model) = &task.session_config.model {
                        chat.fallback_model = Some(saved_model.clone());
                    } else if let Some(model) = configured_default_model_for(
                        &self.view.library,
                        &self.settings.chat_defaults,
                        task,
                    ) {
                        let resolved = resolve_known_model_value(
                            &self.ui_state.known_models,
                            task.agent,
                            model,
                        );
                        chat.enqueue_missing_model_default(&resolved);
                        chat.drive_defaults();
                    }
                }
            }
            Record::Event(_) | Record::Finished(..) | Record::Detached => return,
        }
        chat.sync_transcript();
        if rejoining {
            let helper_finished = chat.helper_finished;
            self.sync_antigravity_subagents(slug, cx);
            self.schedule_ui_state_save(cx);
            if parked {
                self.drive_member(slug, w, cx);
                if self
                    .chats
                    .queues
                    .as_ref()
                    .is_ok_and(|queues| queues.has_target(slug))
                {
                    self.resume_pending_dispatches(w, cx);
                }
            }
            self.drive_notifications(w, cx);
            if helper_finished {
                self.archive_finished_helpers(cx);
            }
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
        let entry_index = self.entries.len();
        if let Some(wire_entry) = post.steer {
            self.steer_entries.insert(wire_entry, entry_index);
        }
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
                self.group_turn = post.group;
            }
            let elapsed = (chrono::Utc::now() - post.at).to_std().unwrap_or_default();
            self.active_turn = Some(ActiveTurn {
                first_entry: self.entries.len(),
                started_at: Instant::now()
                    .checked_sub(elapsed)
                    .unwrap_or_else(Instant::now),
                finished: None,
            });
        }
    }

    pub(super) fn apply_delivery(&mut self, delivery: &Delivery) -> Effect {
        if matches!(
            delivery.record,
            Record::Finished(acp::Event::End(StopReason::EndTurn), _)
                | Record::Event(acp::Event::End(StopReason::EndTurn))
        ) && *self.core.delivery_phase(delivery) == Phase::Prompting
        {
            self.complete_silent_command(delivery.previous);
        }
        let entries = self
            .active_turn
            .as_ref()
            .map_or(&[][..], |turn| &self.entries[turn.first_entry..]);
        self.core.apply(delivery, replies::agent_replies(entries))
    }

    // Silent command completions are part of both the transcript and the message receipt.
    fn complete_silent_command(&mut self, previous: bool) {
        let Some(turn) = &self.active_turn else {
            return;
        };
        let Some(Entry::Message(RoleInChat::User, _, prompt, _)) = turn
            .first_entry
            .checked_sub(1)
            .and_then(|index| self.entries.get(index))
        else {
            return;
        };
        let entries = &self.entries[turn.first_entry..];
        let text =
            if acp::is_compact_command(prompt) && replies::last_agent_reply(entries).is_none() {
                self.usage.mark_compacted_pending_refresh();
                acp::COMPACT_COMPLETED_MESSAGE.to_owned()
            } else if !previous
                && entries.is_empty()
                && let Some(cmd) = acp::parse_slash_command_name(prompt)
            {
                tf!("Command `/{cmd}` completed.", "命令 `/{cmd}` 已执行完成。")
            } else {
                return;
            };
        self.entries
            .push(Entry::Message(RoleInChat::Agent, None, text, None));
    }
}

#[cfg(test)]
mod tests {
    #[gpui::test]
    fn idle_release_requires_a_full_background_interval_and_preserves_history(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::CodexChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let saved = acp::SavedSession {
            id: SessionId::new("saved"),
            cwd: root.path().into(),
        };
        store.commit_draft(&slug, None).unwrap();
        store.save_acp(&slug, saved.clone()).unwrap();
        let backend = root.path().join("no-backend");
        std::fs::write(&backend, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| Workspace::new(backend, w, cx));
        workspace.update(cx, |ws, cx| {
            ws.view.library = store.library.clone();
            ws.chats.queues = Ok(store.open_message_queues().unwrap());
            let dir = store.session_cache_dir();
            ws.chats.session_cache = Some(cache::CacheWriter::new(dir.clone()));
            let (mut core, inbox, _ack) = Session::connected(Uuid::new_v4());
            core.phase = Phase::Idle;
            let chat = ws.chats.tasks.entry(slug.clone()).or_default();
            chat.core = core;
            chat.session = Some(saved.clone());
            chat.restore = Some(acp::Restore::Load);
            chat.entries.push(Entry::Message(
                RoleInChat::Agent,
                None,
                "已完成".into(),
                None,
            ));
            let start = Instant::now();
            ws.release_idle_chats(start, cx);
            assert!(ws.chats.tasks[&slug].background_idle_since.is_none());

            store.new_session(0, 0, Agent::CodexChat).unwrap();
            ws.view.library = store.library.clone();
            let message = ws
                .chats
                .queue_first_prompt_with_attachments(&slug, "待发送".into(), Attachments::default())
                .unwrap();
            ws.release_idle_chats(start, cx);
            assert!(ws.chats.tasks[&slug].background_idle_since.is_none());
            ws.chats.cli_dequeue(&slug, message).unwrap();
            ws.chats.tasks.get_mut(&slug).unwrap().restore = Some(acp::Restore::Unavailable);
            ws.release_idle_chats(start, cx);
            assert!(ws.chats.tasks[&slug].background_idle_since.is_none());
            ws.chats.tasks.get_mut(&slug).unwrap().restore = Some(acp::Restore::Load);
            ws.release_idle_chats(start, cx);
            assert_eq!(ws.chats.tasks[&slug].background_idle_since, Some(start));
            let deadline = start + BACKGROUND_IDLE_TIMEOUT;
            ws.release_idle_chats(deadline - Duration::from_millis(1), cx);
            assert!(!inbox.is_closed());
            ws.chats.tasks.get_mut(&slug).unwrap().draft = "草稿".into();
            ws.release_idle_chats(deadline, cx);
            assert!(!inbox.is_closed());
            ws.chats.tasks.get_mut(&slug).unwrap().draft.clear();
            ws.release_idle_chats(deadline, cx);
            assert!(!inbox.is_closed());
            ws.release_idle_chats(deadline + BACKGROUND_IDLE_TIMEOUT, cx);
            assert!(inbox.is_closed());
            assert!(ws.chats.session_offline(&slug));
            ws.chats.flush_session_cache();
            assert!(cache::load(&dir, &slug, &saved.id).is_some());
            assert!(ws.hydrate_cached_chat(&slug, &saved, cx));
            assert_eq!(ws.chats.tasks[&slug].entries.len(), 1);
        });
    }
}
