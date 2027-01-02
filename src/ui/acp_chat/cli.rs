use super::*;
use crate::session_archive;
use crate::session_commands::SessionInfo;
pub(in crate::ui) use crate::session_config::{config_options_json, is_permission_key};
use crate::session_config::{resolve_choice, snapshot_has_model};
pub(in crate::ui) use crate::session_messages::filter_saved_messages;
use crate::session_messages::{RawMessage, format_recent_messages};
use anyhow::{Context as _, Result, anyhow, ensure};
use serde_json::{Value, json};
use yi_engine::cli::ConfigPair;
use yi_session::ErrorCode;

pub(in crate::ui) struct FailedCliCreation {
    slug: String,
    reply: tokio::sync::oneshot::Sender<Result<Value>>,
    error: anyhow::Error,
}

pub(in crate::ui) struct CliConfigJob {
    pub(in crate::ui) creation: Option<Value>,
    pub(in crate::ui) sender: Option<String>,
    pub(in crate::ui) pending: VecDeque<ConfigPair>,
    pub(in crate::ui) reply: tokio::sync::oneshot::Sender<Result<Value>>,
    pub(in crate::ui) first_message_id: Option<Uuid>,
}

pub(super) fn chat_config_json(chat: &Chat) -> Value {
    chat.config().snapshot()
}

fn live_status_str(
    chat: &Chat,
    queues: &Result<MessageQueues, String>,
    slug: &str,
) -> &'static str {
    chat.status(queues.as_ref().is_ok_and(|q| q.get(slug).is_some()))
        .as_str()
}

impl Chat {
    fn watch_session(&self, agent: Agent) -> crate::session_commands::WatchSession<'_> {
        crate::session_commands::WatchSession {
            unread: self.unread_completed_at.is_some(),
            core: &self.core,
            can_steer: self.can_steer(agent),
            config_revision: self.config_revision,
            configuring: self.cli_job.is_some(),
        }
    }
}

impl Chats {
    pub(in crate::ui) fn cache_provider_config(&mut self, agent: Agent, snapshot: Value) {
        if snapshot.as_array().is_some_and(|items| !items.is_empty()) {
            if !snapshot_has_model(&snapshot)
                && self
                    .provider_configs
                    .get(&agent)
                    .is_some_and(snapshot_has_model)
            {
                return;
            }
            self.provider_configs.insert(agent, snapshot);
        }
    }

    pub(in crate::ui) fn cached_provider_config(
        &self,
        library: &Library,
        agent: Agent,
    ) -> Option<Value> {
        crate::session_config::provider_config(
            library,
            agent,
            self.provider_configs.get(&agent),
            |slug| {
                self.tasks
                    .get(slug)
                    .filter(|chat| chat.core.phase != Phase::Offline)
                    .map(chat_config_json)
            },
        )
    }

    pub(in crate::ui) fn clear_unread(&mut self, slug: &str) -> bool {
        self.tasks.get_mut(slug).is_some_and(Chat::mark_read)
    }

    pub(in crate::ui) fn session_status_str(&self, task: &Conversation) -> &'static str {
        if task.archived {
            return "archived";
        }
        self.session_status(task).as_str()
    }

    pub(in crate::ui) fn session_offline(&self, slug: &str) -> bool {
        self.tasks
            .get(slug)
            .is_none_or(|chat| chat.core.phase == Phase::Offline)
    }

    pub(in crate::ui) fn start_cli_config_job(&mut self, slug: &str, job: CliConfigJob) {
        let chat = self.tasks.entry(slug.to_owned()).or_default();
        if let Some(previous) = chat.cli_job.replace(job) {
            let _ = previous.reply.send(Err(anyhow!(
                "{}",
                t(
                    "Superseded by a newer CLI config task",
                    "被新的 CLI 配置任务取代"
                )
            )));
        }
    }

    pub(in crate::ui) fn fail_cli_job(&mut self, slug: &str, error: &str) {
        let Some(job) = self
            .tasks
            .get_mut(slug)
            .and_then(|chat| chat.cli_job.take())
        else {
            return;
        };
        if job.creation.is_some() {
            if let Some(chat) = self.tasks.get_mut(slug) {
                chat.send_on_connect = false;
            }
            // The creation rollback retries queue writes and reports any error to the CLI.
            let _ = self.remove_cli_first_message(slug, job.first_message_id);
        }
        let _ = job.reply.send(Err(anyhow!("{error}")));
    }

    fn remove_cli_first_message(
        &mut self,
        slug: &str,
        first_message_id: Option<Uuid>,
    ) -> Result<()> {
        let Some(message_id) = first_message_id else {
            return Ok(());
        };
        let queues = self.queues.as_mut().map_err(|error| anyhow!("{error}"))?;
        queues.rollback_dispatch(slug, message_id)
    }

    pub(in crate::ui) fn drive_cli_job(&mut self, slug: &str) {
        loop {
            let Some(chat) = self.tasks.get_mut(slug) else {
                return;
            };
            if chat.core.phase != Phase::Idle || chat.cli_job.is_none() {
                return;
            }
            if chat
                .cli_job
                .as_ref()
                .is_some_and(|job| job.creation.is_some())
                && (chat.drive_defaults() || chat.cli_job.is_none())
            {
                return;
            }
            let next = chat
                .cli_job
                .as_mut()
                .and_then(|job| job.pending.pop_front());
            let Some(pair) = next else {
                let job = chat.cli_job.take().expect("cli_job checked");
                if job.creation.is_some() && chat.send_on_connect(&mut self.queues, slug) {
                    chat.sync_transcript_running(true);
                }
                let config = chat_config_json(chat);
                let status = live_status_str(chat, &self.queues, slug);
                let value = if let Some(mut body) = job.creation {
                    body["status"] = json!(status);
                    body["config"] = config;
                    if let Some(message_id) = job.first_message_id {
                        let queued = self.queues.as_ref().is_ok_and(|queues| {
                            queues
                                .get(slug)
                                .is_some_and(|queue| queue.iter().any(|item| item.id == message_id))
                        });
                        body["state"] = json!(if queued { "queued" } else { "submitted" });
                    }
                    body
                } else {
                    json!({
                        "accepted": true,
                        "session_id": slug,
                        "status": status,
                        "config": config,
                    })
                };
                let _ = job.reply.send(Ok(value));
                return;
            };
            let sender = chat.cli_job.as_ref().and_then(|job| job.sender.as_deref());
            match chat.config().change(&pair, sender) {
                Err(error) => {
                    self.fail_cli_job(slug, &format!("{error:#}"));
                    return;
                }
                Ok(None) => continue,
                Ok(Some(change)) => {
                    if !chat.start_change(change) {
                        self.fail_cli_job(slug, t("Session disconnected", "会话连接已断开"));
                        return;
                    }
                    chat.clear_error();
                    return;
                }
            }
        }
    }
}

impl Workspace {
    fn session_has_draft(&self, slug: &str, cx: &App) -> bool {
        let chat = self.chats.tasks.get(slug);
        if chat.is_some_and(|chat| {
            !chat.draft_attachments.is_empty() || chat.attachment_import.is_some()
        }) {
            return true;
        }
        if let Some(surface) = self.surface_for_slug(slug) {
            return !self
                .chat_surface_input(surface)
                .read(cx)
                .value()
                .trim()
                .is_empty();
        }
        self.ui_state
            .drafts
            .get(slug)
            .is_some_and(|text| !text.trim().is_empty())
            || chat.is_some_and(|chat| !chat.draft.trim().is_empty())
    }

    fn session_queue_count(&self, slug: &str) -> usize {
        self.chats
            .queues
            .as_ref()
            .ok()
            .and_then(|queues| queues.get(slug))
            .map_or(0, VecDeque::len)
    }

    pub(in crate::ui) fn session_updated_at(
        &self,
        task: &Conversation,
    ) -> Option<chrono::DateTime<chrono::Local>> {
        if let Some(time) = self.chats.last_activity_at(&task.slug) {
            return Some(time);
        }
        if let Some(dir) = self.chats.session_cache_path()
            && let Some(time) = crate::store::session_cache_modified_at(dir, &task.slug)
        {
            return Some(time);
        }
        if task.archived && task.helper_for.is_some() {
            return HelperResult::modified_at(&self.ui_state_dir, &task.slug);
        }
        None
    }

    pub(in crate::ui) fn session_info(&self, task: &Conversation, cx: &App) -> SessionInfo<'_> {
        let chat = self.chats.tasks.get(&task.slug);
        SessionInfo {
            live: chat.map(|chat| chat.watch_session(task.agent)),
            provider_id: self.chats.session_id(task),
            queue_count: self.session_queue_count(&task.slug),
            has_draft: self.session_has_draft(&task.slug, cx),
            status: self.chats.session_status_str(task),
            updated_at: self.session_updated_at(task),
            error: chat.and_then(|chat| chat.error.as_ref().or(chat.queue_error.as_ref())),
        }
    }

    pub(in crate::ui) fn cli_session_details(
        &self,
        task: &Conversation,
        workspace: &str,
        cx: &App,
    ) -> Value {
        self.session_info(task, cx).value(
            task,
            workspace,
            self.chats.tasks.get(&task.slug).map(chat_config_json),
        )
    }

    pub(in crate::ui) fn session_archive_blocker(
        &self,
        slug: &str,
        cx: &App,
    ) -> Option<&'static str> {
        self.collaboration_state(slug).archive_blocker(
            slug,
            self.chats.queues.as_ref().ok(),
            || self.session_has_draft(slug, cx),
        )
    }
}

impl Chats {
    pub(in crate::ui) fn cli_read_loaded(
        &self,
        id: &str,
        limit: usize,
        since: Option<chrono::DateTime<chrono::Local>>,
        search: Option<&str>,
    ) -> Result<Option<Value>> {
        let Some(chat) = self.tasks.get(id) else {
            return Ok(None);
        };
        ensure!(
            !chat.core.phase.is_opening(),
            ErrorCode::HistoryLoading.message(t(
                "Session is connecting or loading history",
                "会话正在连接或加载历史",
            ))
        );
        if chat.entries.is_empty() && !chat.showing_cache && chat.core.phase == Phase::Offline {
            return Ok(None);
        }
        Ok(Some(Value::Array(format_recent_messages(
            Self::messages(chat),
            limit,
            since,
            search,
        ))))
    }

    pub(in crate::ui) fn read_cached_messages(
        cache_dir: &std::path::Path,
        slug: &str,
        expected_session: Option<&agent_client_protocol::v1::schema::SessionId>,
        limit: usize,
        since: Option<chrono::DateTime<chrono::Local>>,
        search: Option<&str>,
    ) -> Option<Value> {
        crate::session_messages::read_cached_messages(
            cache_dir,
            slug,
            expected_session,
            limit,
            since,
            search,
        )
    }

    fn messages(chat: &Chat) -> impl DoubleEndedIterator<Item = RawMessage<'_>> + Clone {
        chat.entries
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| match entry {
                Entry::Message(role, _, text, details) if *role != RoleInChat::Thought => {
                    let timestamp = details
                        .as_ref()
                        .and_then(|d| d.ended_at)
                        .or_else(|| chat.turn_timings.get(&idx).and_then(|d| d.ended_at));
                    Some(RawMessage {
                        is_user: *role == RoleInChat::User,
                        text: text.as_str(),
                        timestamp,
                    })
                }
                _ => None,
            })
    }

    pub(in crate::ui) fn watch_snapshot(
        &self,
        topic: &yi_session::watch::Topic,
        library: &crate::store::Library,
        settings: &Settings,
    ) -> Result<Value> {
        crate::session_commands::watch_snapshot(
            topic,
            library,
            |task, history| self.session_snapshot(task, history),
            |scope| self.list_snapshot(library, scope, settings),
            |task| {
                let chat = self.tasks.get(&task.slug);
                crate::session_commands::GroupMemberWatchState {
                    status: self.session_status_str(task),
                    stream_len: chat
                        .and_then(|c| Self::messages(c).next_back())
                        .map_or(0, |m| m.text.len()),
                    pending_approvals: chat.map_or(0, |c| c.core.permissions().len()),
                    pending_questions: chat.map_or(0, |c| c.core.questions().len()),
                    updated_at: chat.and_then(|c| c.last_activity_at),
                    error: chat.and_then(|c| c.error.as_deref().or(c.queue_error.as_deref())),
                }
            },
        )
    }

    fn list_snapshot(
        &self,
        library: &crate::store::Library,
        scope: &yi_session::watch::ListScope,
        settings: &Settings,
    ) -> Result<Value> {
        let queues = self.queues.as_ref().map_err(|error| anyhow!("{error}"))?;
        crate::session_commands::list_snapshot(
            library,
            scope,
            |agent| settings.can_use_provider(agent),
            |task| {
                let chat = self.tasks.get(&task.slug);
                crate::session_commands::ListState {
                    status: self.session_status_str(task),
                    queue_count: queues.get(&task.slug).map_or(0, |q| q.len()),
                    updated_at: chat.and_then(|c| c.last_activity_at),
                    error: chat.and_then(|c| c.error.as_deref().or(c.queue_error.as_deref())),
                    unread: chat.is_some_and(|c| c.unread_completed_at.is_some()),
                }
            },
        )
    }

    fn session_snapshot(&self, task: &Conversation, history: bool) -> Result<Value> {
        let queues = self.queues.as_ref().map_err(|error| anyhow!("{error}"))?;
        let chat = self.tasks.get(&task.slug);
        let messages = chat
            .into_iter()
            .filter(|chat| !chat.core.phase.is_opening())
            .flat_map(Self::messages);
        let mut value = crate::session_commands::snapshot(
            task,
            chat.map(|chat| chat.watch_session(task.agent)),
            self.session_status_str(task),
            chat.and_then(|chat| chat.error.as_deref().or(chat.queue_error.as_deref())),
            queues,
            messages,
            history,
        );
        value["updated_at"] = json!(self.last_activity_at(&task.slug));
        Ok(value)
    }

    pub(in crate::ui) fn cli_reply_status(&self, id: &str, message: Uuid) -> Result<Value> {
        let chat = self.tasks.get(id);
        if let Some(status) = chat.and_then(|chat| chat.core.reply_status(id, message)) {
            return Ok(status);
        }
        let queues = self
            .queues
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        crate::session_commands::queued_status(
            queues,
            id,
            message,
            chat.map_or("queued", |chat| live_status_str(chat, &self.queues, id)),
        )
    }

    pub(in crate::ui) fn cli_queue(&self, id: &str) -> Result<Value> {
        let queues = self
            .queues
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(queues.get(id).map_or(json!([]), |queue| json!(queue)))
    }

    pub(in crate::ui) fn cli_dequeue(&mut self, id: &str, message: Uuid) -> Result<Value> {
        self.message_queues()?.remove(id, message)?;
        Ok(json!({"message_id": message}))
    }

    pub(in crate::ui) fn cli_move_message(&mut self, id: &str, message: Uuid) -> Result<Value> {
        self.message_queues()?.move_message(id, message, 0)?;
        Ok(json!({"message_id": message}))
    }

    pub(in crate::ui) fn cli_steer(
        &mut self,
        id: &str,
        agent: Agent,
        message: Uuid,
        turn: Option<Uuid>,
    ) -> Result<Value> {
        let chat = self
            .tasks
            .get_mut(id)
            .context(ErrorCode::Conflict.message(t("Session is not connected", "会话尚未连接")))?;
        crate::session_commands::ensure_steer_turn(&chat.core, turn)?;
        ensure!(
            chat.supports_steer(agent),
            "{}",
            tf!(
                "{} does not currently support steering during a reply; message will remain queued",
                "{} 当前不支持在回复期间直接插话，消息将保留在待发队列中",
                agent.name()
            )
        );
        ensure!(
            chat.can_steer(agent),
            ErrorCode::Conflict.message(t("Cannot steer the current turn", "当前轮无法插话"))
        );
        let queues = self
            .queues
            .as_mut()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let index = queues.position(id, message)?;
        ensure!(
            chat.send_queued(queues, id, index, true),
            ErrorCode::Conflict.message(t("Failed to submit steer message", "未能提交插话消息"))
        );
        self.sync_collaboration_rows(id);
        if let Some(chat) = self.tasks.get_mut(id) {
            chat.sync_transcript_running(true);
        }
        Ok(json!({"message_id": message, "accepted": true}))
    }

    pub(in crate::ui) fn scheduled_model_ready(&self, slug: &str, model: &str) -> Result<bool> {
        let Some(chat) = self.tasks.get(slug) else {
            return Ok(false);
        };
        ensure!(
            chat.cli_job.is_none(),
            ErrorCode::Conflict.message(t(
                "Session is applying another config change; please wait",
                "该会话正在应用另一项配置，请稍候",
            ))
        );
        // 复用会话正在运行时，已选中的模型可以直接排队，避免等本轮结束。
        if !chat.core.phase.is_running() {
            return Ok(false);
        }
        let config = chat.config();
        let slot = config.resolve("model")?;
        Ok(resolve_choice(slot, model)?.value == slot.current)
    }

    pub(in crate::ui) fn cli_config_batch(
        &mut self,
        id: &str,
        pairs: Vec<ConfigPair>,
        sender: Option<&str>,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<Value>>> {
        let chat = self
            .tasks
            .get(id)
            .context(ErrorCode::Conflict.message(t("Connect the session first", "请先连接会话")))?;
        ensure!(
            chat.core.phase == Phase::Idle || chat.core.phase.is_opening(),
            ErrorCode::Conflict.message(t(
                "Session options cannot be changed right now",
                "会话当前无法修改选项",
            ))
        );
        ensure!(
            chat.cli_job.is_none(),
            ErrorCode::Conflict.message(t(
                "Session is applying another config change; please wait",
                "该会话正在应用另一项配置，请稍候",
            ))
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.start_cli_config_job(
            id,
            CliConfigJob {
                creation: None,
                sender: sender.map(str::to_owned),
                pending: VecDeque::from(pairs),
                reply: tx,
                first_message_id: None,
            },
        );
        self.drive_cli_job(id);
        Ok(rx)
    }

    pub(in crate::ui) fn cli_respond(
        &mut self,
        id: &str,
        sender: Option<&str>,
        action: yi_engine::cli::Session,
    ) -> Result<Value> {
        let chat = self
            .tasks
            .get_mut(id)
            .context(ErrorCode::Conflict.message(t("Session is not connected", "会话尚未连接")))?;
        let question = match &action {
            yi_engine::cli::Session::Answer { request, .. } => Some(*request),
            _ => None,
        };
        let receipt = crate::session_commands::respond(&mut chat.core, sender, action)?;
        if let Some(token) = question {
            chat.question_cards.remove(&token);
        }
        Ok(receipt)
    }

    pub(in crate::ui) fn cli_cancel(&mut self, id: &str, message: Option<Uuid>) -> Result<Value> {
        let chat = self
            .tasks
            .get_mut(id)
            .context(ErrorCode::Conflict.message(t("Session is not connected", "会话尚未连接")))?;
        chat.core.check_cancel(message)?;
        ensure!(
            chat.send(acp::Input::Cancel),
            ErrorCode::Conflict.message(t("Session disconnected", "会话连接已断开"))
        );
        Ok(json!({"accepted": true}))
    }
}

impl Workspace {
    fn helper_messages(&self, slug: &str, limit: usize) -> Vec<Value> {
        format_recent_messages(Chats::messages(&self.chats.tasks[slug]), limit, None, None)
    }

    pub(in crate::ui) fn with_archive_results(&self, command: Command) -> Command {
        let slugs = match &command {
            Command::Archive(slug, true) => std::slice::from_ref(slug),
            Command::ArchiveSessions(slugs, true) => slugs.as_slice(),
            _ => return command,
        };
        let results = session_archive::helper_results(
            &self.view.library,
            slugs,
            |slug| self.collaboration_state(slug),
            |slug, limit| self.helper_messages(slug, limit),
        );
        if results.is_empty() {
            return command;
        }
        Command::ArchiveWithResults {
            slugs: slugs.to_vec(),
            results: results.into(),
            automatic: false,
        }
    }

    pub(in crate::ui) fn defer_helper_archive(
        &mut self,
        results: &[HelperResult],
        cx: &mut Context<Self>,
    ) {
        let delay = if results.iter().any(|result| {
            self.chats
                .tasks
                .get(&result.slug)
                .is_some_and(|chat| chat.helper_retry_after.is_some())
        }) {
            Duration::from_secs(60)
        } else {
            Duration::from_secs(2)
        };
        let retry_at = Instant::now() + delay;
        for result in results {
            if let Some(chat) = self.chats.tasks.get_mut(&result.slug)
                && chat.helper_finished
            {
                chat.helper_retry_after = Some(retry_at);
            }
        }
        cx.spawn(async move |this, cx| {
            while let Some(remaining) = retry_at.checked_duration_since(Instant::now()) {
                cx.background_executor()
                    .timer(remaining.max(Duration::from_millis(1)))
                    .await;
            }
            let _ = this.update(cx, |s, cx| s.archive_finished_helpers(cx));
        })
        .detach();
    }

    pub(in crate::ui) fn archive_finished_helpers(&mut self, cx: &mut Context<Self>) {
        if self.pending_command.is_some() || self.pending_cli.is_some() {
            return;
        }
        let Ok(queues) = &self.chats.queues else {
            return;
        };
        let now = Instant::now();
        let (slugs, results) = session_archive::finished_helpers(
            &self.view.library,
            queues,
            |slug| {
                let chat = self.chats.tasks.get(slug)?;
                if chat.queue_error.is_some()
                    || chat.helper_retry_after.is_some_and(|at| at > now)
                    || task(&self.view).is_some_and(|current| current.slug == slug)
                    || self.panels.active_side_chat.as_deref() == Some(slug)
                {
                    return None;
                }
                Some(self.collaboration_state(slug))
            },
            |task| self.session_has_draft(&task.slug, cx),
            |slug, limit| self.helper_messages(slug, limit),
        );
        if !results.is_empty() {
            self.run(
                Command::ArchiveWithResults {
                    slugs,
                    results: results.into(),
                    automatic: true,
                },
                cx,
            );
        }
    }

    pub(in crate::ui) fn rollback_cli_creation(
        &mut self,
        slug: String,
        first_message_id: Option<Uuid>,
        reply: tokio::sync::oneshot::Sender<Result<Value>>,
        error: anyhow::Error,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = self.chats.tasks.get_mut(&slug) {
            chat.send_on_connect = false;
        }
        if let Err(cleanup) = self.chats.remove_cli_first_message(&slug, first_message_id) {
            let _ = reply.send(Err(error.context(tf!(
                "Failed to clean up first queued message: {cleanup:#}",
                "清理首条待发消息失败：{cleanup:#}"
            ))));
            return;
        }
        self.chats
            .failed_cli_creations
            .push_back(FailedCliCreation { slug, reply, error });
        self.finish_failed_cli_creation(cx);
    }

    pub(in crate::ui) fn finish_failed_cli_creation(&mut self, cx: &mut Context<Self>) {
        while self.pending_command.is_none() {
            let Some(FailedCliCreation { slug, reply, error }) =
                self.chats.failed_cli_creations.pop_front()
            else {
                return;
            };
            let can_delete = self
                .view
                .library
                .session_workspace(&slug)
                .is_some_and(|(_, _, session)| !session.archived && !session.closed)
                && self
                    .chats
                    .queues
                    .as_ref()
                    .is_ok_and(|queues| queues.get(&slug).is_none())
                && self.chats.tasks.get(&slug).is_none_or(|chat| {
                    matches!(chat.core.phase, Phase::Idle | Phase::Offline)
                        && chat.cli_job.is_none()
                        && chat.entries.is_empty()
                        && chat.draft.is_empty()
                        && chat.draft_attachments.is_empty()
                        && chat.attachment_import.is_none()
                })
                && self.ui_state.drafts.get(&slug).is_none_or(String::is_empty)
                && !self.surface_for_slug(&slug).is_some_and(|surface| {
                    !self.chat_surface_input(surface).read(cx).value().is_empty()
                });
            if !can_delete {
                let _ = reply.send(Err(error));
                continue;
            }
            self.run(Command::Delete(slug), cx);
            if self.pending_command.is_some() {
                self.pending_cli = Some(super::super::cli_commands::Pending::failed_creation(
                    reply, error,
                ));
            } else {
                let _ = reply.send(Err(error.context(t(
                    "Failed to clean up new session: background worker is closed",
                    "清理新会话失败，后台工作线程已关闭",
                ))));
            }
        }
    }

    pub(in crate::ui) fn request_cli_approval(
        &mut self,
        id: &str,
        request: Uuid,
        option: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        let chat =
            self.chats.tasks.get(id).context(
                ErrorCode::Conflict.message(t("Session is not connected", "会话尚未连接")),
            )?;
        let approval = chat
            .core
            .permissions()
            .iter()
            .find(|permission| permission.token == request)
            .context(t("Approval request has ended", "审批请求已结束"))?;
        let choice = approval
            .request
            .options
            .iter()
            .find(|choice| choice.option_id.0.as_ref() == option)
            .context(t("Approval options have changed", "审批选项已变化"))?;
        let fields = &approval.request.tool_call.fields;
        let title = fields
            .title
            .as_deref()
            .unwrap_or_else(|| t("Agent action", "智能体操作"));
        let mut details = scope(fields.raw_input.as_ref());
        if let Some(locations) = &fields.locations {
            details.extend(file_locations(locations));
        }
        let detail = tf!(
            "{title}\n{}\n\nSession ID: {id}",
            "{title}\n{}\n\n会话 ID：{id}",
            details.join("\n")
        );
        let buttons = [t("Cancel", "取消"), choice.name.as_str()];
        let answer = w.prompt(
            PromptLevel::Warning,
            t("Confirm session approval", "确认会话审批"),
            Some(&detail),
            &buttons,
            cx,
        );
        let generation = chat.generation;
        let option = choice.option_id.clone();
        let id = id.to_owned();
        cx.spawn_in(w, async move |this, cx| {
            if answer.await != Ok(1) {
                return;
            }
            let _ = this.update_in(cx, |s, w, cx| {
                if let Some(chat) = s.chats.tasks.get_mut(&id)
                    && chat.generation == generation
                    && chat.send(acp::Input::Decide(request, option))
                {
                    s.drive_notifications(w, cx);
                    cx.notify();
                }
            });
        })
        .detach();
        Ok(json!({"confirmation_requested": true}))
    }

    pub(in crate::ui) fn cli_send(
        &mut self,
        id: &str,
        text: String,
        attachments: Attachments,
        mut callback: Option<crate::store::CallbackRequest>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        if let Some(request) = &mut callback {
            request.resume = self
                .chats
                .tasks
                .get(id)
                .is_none_or(|chat| !chat.core.phase.is_running());
        }
        let queues = self.chats.message_queues()?;
        let was_empty = queues.get(id).is_none();
        let (message, mut body) = queues.dispatch(id, text, attachments, callback)?;
        if was_empty {
            self.resume_cli_queue(id, w, cx);
            if self.chats.session_offline(id) {
                self.drive_notifications(w, cx);
            }
        }
        let queued = self.chats.queues.as_ref().is_ok_and(|queues| {
            queues
                .get(id)
                .is_some_and(|queue| queue.iter().any(|item| item.id == message))
        });
        if !queued {
            body["state"] = json!("submitted");
        }
        if let Some(chat) = self.chats.tasks.get(id) {
            body["status"] = json!(live_status_str(chat, &self.chats.queues, id));
            let config = chat_config_json(chat);
            if config.as_array().is_some_and(|items| !items.is_empty()) {
                body["config"] = config;
            }
        }
        Ok(body)
    }

    pub(in crate::ui) fn resume_cli_queue(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(queues) = &self.chats.queues else {
            return;
        };
        if queues.get(id).is_none()
            || (queues.notification_first(id)
                && !self
                    .view
                    .library
                    .session_workspace(id)
                    .is_some_and(|(_, _, session)| session.is_open()))
        {
            return;
        }
        let chat = self.chats.tasks.entry(id.to_owned()).or_default();
        if chat.core.phase.is_running() {
            return;
        }
        chat.send_on_connect = true;
        if chat.send_on_connect(&mut self.chats.queues, id) {
            chat.sync_transcript_running(true);
        }
        self.open_chat(id, w, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SelectConfig, SessionConfigId, SessionConfigOptionCategory, SessionConfigSelectOption,
        SessionConfigValueId, resolve_choice,
    };

    #[gpui::test]
    fn restored_message_reports_queued_session_before_connecting(cx: &mut gpui::TestAppContext) {
        use super::super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = crate::store::Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let session = store.library.session().unwrap();
        let message_id = Uuid::new_v4();
        store
            .open_message_queues()
            .unwrap()
            .replace(
                &session.slug,
                VecDeque::from([QueuedMessage {
                    id: message_id,
                    notification: false,
                    origin_turn: None,
                    steer_attempted: false,
                    text: "重启后待发送".into(),
                    attachments: Attachments::default(),
                }]),
            )
            .unwrap();

        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.chats.queues = Ok(store.open_message_queues().unwrap());
            workspace
        });
        workspace.read_with(cx, |workspace, cx| {
            let chats = &workspace.chats;
            assert!(!chats.tasks.contains_key(&session.slug));
            let status = chats.cli_reply_status(&session.slug, message_id).unwrap();
            assert_eq!(status["state"], "queued");
            let summary = workspace.session_info(session, cx).value(session, "", None);
            assert_eq!(status["session_status"], summary["status"]);
            assert_eq!(summary["queue_count"], 1);
            assert_eq!(summary["pending_approvals"], 0);
            assert_eq!(summary["pending_questions"], 0);
            assert_eq!(summary["has_draft"], false);
            assert_eq!(
                workspace.session_archive_blocker(&session.slug, cx),
                Some("Has queued messages")
            );
        });
        workspace.update(cx, |workspace, cx| {
            let slug = &session.slug;
            let mut archived = session.clone();
            archived.archived = true;
            workspace.ui_state.set_draft(slug, "已保存的文字草稿");
            let details = workspace.cli_session_details(&archived, "scratch", cx);
            assert_eq!(details["status"], "archived");
            assert_eq!(details["queue_count"], 1);
            assert_eq!(details["has_draft"], true);
            workspace.chats.cli_dequeue(slug, message_id).unwrap();
            assert!(workspace.session_archive_blocker(slug, cx).is_some());
            workspace.ui_state.set_draft(slug, "");
            assert!(workspace.session_archive_blocker(slug, cx).is_none());
            let chat = workspace.chats.tasks.entry(slug.clone()).or_default();
            chat.draft_attachments = DraftAttachment::restored(Attachments {
                files: vec![crate::attachment::FileAttachment {
                    name: "草稿.txt".into(),
                    uri: "file:///draft.txt".into(),
                }],
                ..Default::default()
            });
            assert_eq!(
                workspace.cli_session_details(session, "scratch", cx)["has_draft"],
                true
            );
            assert!(workspace.session_archive_blocker(slug, cx).is_some());
        });
    }

    fn sample_model_config() -> SelectConfig {
        SelectConfig {
            id: SessionConfigId::new("model"),
            category: SessionConfigOptionCategory::Model,
            current: SessionConfigValueId::new("gpt-6.2-sol"),
            choices: vec![
                SessionConfigSelectOption::new("gpt-6.2-sol", "GPT-6.2-Sol"),
                SessionConfigSelectOption::new("auto/gpt-6.2-sol", "GPT-6.2 Sol · routing group"),
                SessionConfigSelectOption::new("cpa-ityoung/gpt-6.2-sol", "GPT-6.2 Sol · 蔡总"),
            ],
        }
    }

    #[::core::prelude::v1::test]
    fn resolve_choice_matches_exact_label_and_unique_tokens() {
        let config = sample_model_config();
        assert_eq!(
            resolve_choice(&config, "gpt-6.2-sol")
                .unwrap()
                .value
                .0
                .as_ref(),
            "gpt-6.2-sol"
        );
        assert_eq!(
            resolve_choice(&config, "auto/gpt-6.2-sol")
                .unwrap()
                .value
                .0
                .as_ref(),
            "auto/gpt-6.2-sol"
        );
        assert_eq!(
            resolve_choice(&config, "GPT-6.2 Sol · routing group")
                .unwrap()
                .value
                .0
                .as_ref(),
            "auto/gpt-6.2-sol"
        );
        assert_eq!(
            resolve_choice(&config, "gpt 6.2 sol routing")
                .unwrap()
                .value
                .0
                .as_ref(),
            "auto/gpt-6.2-sol"
        );
        let ambiguous = resolve_choice(&config, "gpt 6.2 sol")
            .unwrap_err()
            .to_string();
        assert!(ambiguous.contains("auto/gpt-6.2-sol"));
        assert!(ambiguous.contains("gpt-6.2-sol"));
        let missing = resolve_choice(&config, "nonexistent")
            .unwrap_err()
            .to_string();
        assert!(missing.contains("valid values"));
        assert!(missing.contains("auto/gpt-6.2-sol"));
    }

    #[::core::prelude::v1::test]
    fn provider_config_cache_does_not_overwrite_models_with_mode_only_snapshot() {
        let full = serde_json::json!([
            {
                "key": "model",
                "current": "gemini-4-neon",
                "category": "model",
                "options": [{"value": "gemini-4-neon", "label": "Gemini 4 Neon"}]
            },
            {
                "key": "mode",
                "current": "full-access",
                "category": "mode",
                "options": [{"value": "full-access", "label": "Full access"}]
            }
        ]);
        let mode_only = serde_json::json!([
            {
                "key": "mode",
                "current": "full-access",
                "category": "mode",
                "options": [{"value": "full-access", "label": "Full access"}]
            }
        ]);
        assert!(super::snapshot_has_model(&full));
        assert!(!super::snapshot_has_model(&mode_only));
    }
}
