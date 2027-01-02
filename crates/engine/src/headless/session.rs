use super::*;
use crate::{
    session_config::{Config, DefaultConfigStep, default_steps_for_member},
    session_messages::{RawMessage, format_recent_messages},
    session_settings::{ChatDefaults, ProviderPreferences},
    store::{Bot, GroupMember, PermissionMode, SavedConfigOption},
};
use agent_client_protocol::v1::schema::{
    SessionConfigOption, SessionConfigOptionCategory as Category, SessionUpdate,
};
use anyhow::bail;
use chrono::{DateTime, Local};
use serde_json::json;
use std::collections::VecDeque;
use yi_session::ErrorCode;
use yi_session::{
    Event, Input, ReplyOutcome, Restore, Session,
    worker::{
        Posted,
        turn::{SteerOutcome, Turn},
    },
};

pub(super) struct ConfigJob {
    pub receipt: Value,
    pub new_session: bool,
    pub sender: Option<String>,
    pub reply: tokio::sync::oneshot::Sender<Result<Value>>,
}

mod history;

pub(super) struct Chat {
    pub core: Session,
    pub rejoining: bool,
    pub notification_turn: bool,
    pub config_job: Option<ConfigJob>,
    pub configs: VecDeque<cli::ConfigPair>,
    pub config: Config,
    config_revision: u64,
    pub provider_id: Option<String>,
    pub updated_at: Option<chrono::DateTime<chrono::Local>>,
    pub send_on_connect: bool,
    pub turn: Turn,
    pub group_round: Option<Uuid>,
    pub group_result: Option<(Uuid, ReplyOutcome, String)>,
    pub helper_finished: bool,
    pub unread: bool,
    history: history::History,
    steering: bool,
    steer_error: Option<String>,
    next_entry: usize,
    pub defaults: VecDeque<DefaultConfigStep>,
    applying_default: bool,
    mode: Option<PermissionMode>,
    requested_mode: Option<PermissionMode>,
    fallback_model: Option<SavedConfigOption>,
    requested_fallback_model: Option<SavedConfigOption>,
    restore: Option<Restore>,
}

pub(super) fn status(task: &Conversation, chat: Option<&Chat>, queued: bool) -> &'static str {
    if task.archived {
        "archived"
    } else if let Some(chat) = chat {
        chat.status(queued)
    } else if queued {
        "queued"
    } else {
        "offline"
    }
}

pub(super) fn watch_snapshot(
    topic: &yi_session::watch::Topic,
    library: &crate::store::Library,
    chats: &std::collections::HashMap<String, Chat>,
    queues: &MessageQueues,
    providers: ProviderPreferences,
) -> Result<Value> {
    commands::watch_snapshot(
        topic,
        library,
        |task, history| {
            let chat = chats.get(&task.slug);
            let mut value = snapshot(task, chat, queues, history);
            value["updated_at"] = json!(chat.and_then(|c| c.updated_at));
            Ok(value)
        },
        |scope| {
            commands::list_snapshot(
                library,
                scope,
                |agent| providers.enabled(agent),
                |task| {
                    let chat = chats.get(&task.slug);
                    let queue_count = queues.get(&task.slug).map_or(0, |q| q.len());
                    commands::ListState {
                        status: status(task, chat, queue_count > 0),
                        queue_count,
                        updated_at: chat.and_then(|c| c.updated_at),
                        error: chat.and_then(|c| c.turn.last_error.as_deref()),
                        unread: chat.is_some_and(|c| c.unread),
                    }
                },
            )
        },
        |task| {
            let chat = chats.get(&task.slug);
            let queue_count = queues.get(&task.slug).map_or(0, |q| q.len());
            commands::GroupMemberWatchState {
                status: status(task, chat, queue_count > 0),
                stream_len: chat.map_or(0, |c| c.turn.reply_text().len()),
                pending_approvals: chat.map_or(0, |c| c.core.permissions().len()),
                pending_questions: chat.map_or(0, |c| c.core.questions().len()),
                updated_at: chat.and_then(|c| c.updated_at),
                error: chat.and_then(|c| c.turn.last_error.as_deref()),
            }
        },
    )
}

fn snapshot(
    task: &Conversation,
    chat: Option<&Chat>,
    queues: &MessageQueues,
    history: bool,
) -> Value {
    let messages = chat
        .into_iter()
        .filter(|chat| !chat.core.phase.is_opening())
        .flat_map(Chat::messages);
    commands::snapshot(
        task,
        chat.map(Chat::watch_session),
        status(task, chat, queues.get(&task.slug).is_some()),
        chat.and_then(|chat| {
            chat.turn
                .last_error
                .as_deref()
                .or(chat.steer_error.as_deref())
        }),
        queues,
        messages,
        history,
    )
}

impl Chat {
    pub(super) fn watch_session(&self) -> commands::WatchSession<'_> {
        commands::WatchSession {
            unread: self.unread,
            core: &self.core,
            can_steer: self.can_steer(),
            config_revision: self.config_revision,
            configuring: self.config_job.is_some() || !self.configs.is_empty(),
        }
    }

    #[cfg(test)]
    pub fn new(
        core: Session,
        task: &Conversation,
        defaults: &ChatDefaults,
        bot: Option<&Bot>,
        rejoining: bool,
    ) -> Self {
        Self::new_with_member(core, task, defaults, bot, None, rejoining)
    }

    pub fn new_with_member(
        core: Session,
        task: &Conversation,
        defaults: &ChatDefaults,
        bot: Option<&Bot>,
        member: Option<&GroupMember>,
        rejoining: bool,
    ) -> Self {
        let group_member = member.is_some() || task.is_group_member();
        let member_override = member.is_some_and(GroupMember::has_config_override);
        let mode = if group_member || rejoining {
            None
        } else {
            task.permission_mode.clone()
        };
        let mut steps = if rejoining {
            VecDeque::new()
        } else if !task.session_config.is_empty() {
            let mut restored = task.session_config.restore_steps();
            if group_member && mode.is_none() {
                restored.push_back(DefaultConfigStep::FullAccess);
            }
            restored
        } else if task.acp.is_none() || group_member || member_override {
            default_steps_for_member(task.agent, defaults, bot, member, mode.is_some())
        } else {
            VecDeque::new()
        };
        let fallback_model = (!rejoining)
            .then(|| task.session_config.model.clone())
            .flatten();
        let _ = &mut steps;
        Self {
            core,
            rejoining,
            notification_turn: false,
            config_job: None,
            configs: VecDeque::new(),
            config: Config::default(),
            config_revision: 0,
            provider_id: None,
            updated_at: None,
            send_on_connect: false,
            turn: Turn::default(),
            group_round: None,
            group_result: None,
            helper_finished: false,
            unread: false,
            history: history::History::default(),
            steering: task.agent.supports_builtin_steer(),
            steer_error: None,
            next_entry: 0,
            defaults: steps,
            applying_default: false,
            mode,
            requested_mode: None,
            fallback_model,
            requested_fallback_model: None,
            restore: None,
        }
    }

    fn apply_config(&mut self, options: &[SessionConfigOption]) {
        let config = Config::new(options);
        if config.models.is_some() {
            self.fallback_model = None;
            self.requested_fallback_model = None;
        }
        self.config_revision = config.revision_after(&self.config, self.config_revision);
        self.config = config;
    }

    fn persist_session_config(&self, slug: &str, store: &mut Store) -> Result<()> {
        if !self.core.phase.accepts_input()
            || !self.defaults.is_empty()
            || !self.configs.is_empty()
            || self.mode.is_some()
        {
            return Ok(());
        }
        let next = self
            .config
            .saved_session_config(self.fallback_model.as_ref());
        if next.is_empty() {
            return Ok(());
        }
        let Some((_, _, task)) = store.library.session_workspace(slug) else {
            return Ok(());
        };
        if task.archived || task.session_config == next {
            return Ok(());
        }
        let agent = task.agent;
        let saved = task.acp.clone();
        store.save_session_config(slug, agent, saved.as_ref(), next)
    }

    pub fn starting(&self) -> bool {
        self.core.phase.is_opening()
            || matches!(
                self.core.phase,
                Phase::SwitchingMode | Phase::SwitchingModel
            )
    }

    pub fn check_connection(&self) -> Result<()> {
        ensure!(
            self.core.phase != Phase::Offline,
            "{}",
            self.turn
                .last_error
                .as_deref()
                .unwrap_or(t("Session disconnected", "会话已断开"))
        );
        Ok(())
    }

    pub fn status(&self, queued: bool) -> &'static str {
        self.core
            .status(queued, self.turn.last_error.is_some(), self.unread)
            .as_str()
    }

    fn messages(&self) -> impl DoubleEndedIterator<Item = RawMessage<'_>> + Clone {
        let streaming = self.turn.replies().map(|text| RawMessage {
            is_user: false,
            text,
            timestamp: None,
        });
        self.history.messages().chain(streaming)
    }

    pub fn search_messages(
        &self,
        limit: usize,
        cutoff: Option<DateTime<Local>>,
        search: Option<&str>,
    ) -> Vec<Value> {
        format_recent_messages(self.messages(), limit, cutoff, search)
    }

    fn posted(&mut self, post: Posted) {
        if post.steer.is_none() || !post.notification {
            self.steer_error = None;
        }
        self.updated_at = Some(post.at.with_timezone(&Local));
        self.history.push(true, post.display, self.updated_at, None);
        if let Some(entry) = post.steer {
            self.next_entry = self.next_entry.max(entry + 1);
        } else {
            self.notification_turn = post.notification;
            self.group_round = post.group;
            self.helper_finished = false;
            self.unread = false;
            self.turn.last_error = None;
        }
    }

    pub fn submit(&mut self, input: Input, post: Option<Posted>) -> Result<()> {
        ensure!(
            self.core.send(input, post.clone())?,
            t(
                "Current session state does not allow this action",
                "当前会话状态不允许该操作"
            )
        );
        if let Some(post) = post {
            self.posted(post);
        }
        Ok(())
    }

    pub fn cancel(&mut self) -> Result<()> {
        self.submit(Input::Cancel, None)
    }

    pub fn resume(&mut self, slug: &str, queues: &mut MessageQueues) -> Result<()> {
        self.check_connection()?;
        self.send_on_connect = self.starting();
        if self.core.phase != Phase::Idle || queues.get(slug).is_none() {
            return Ok(());
        }
        // 复用的定时会话可能在上一轮运行期间收到新的默认配置。
        if !self.defaults.is_empty() && self.configure()? {
            self.send_on_connect = true;
            return Ok(());
        }
        self.send_queued(slug, queues, 0, None)
    }

    pub fn steer(
        &mut self,
        slug: &str,
        queues: &mut MessageQueues,
        id: Uuid,
        turn: Option<Uuid>,
    ) -> Result<()> {
        commands::ensure_steer_turn(&self.core, turn)?;
        ensure!(
            self.steering,
            t(
                "Steering during a reply is not supported; the message will remain in the queue",
                "当前不支持在回复期间直接插话，消息将保留在待发队列中"
            )
        );
        ensure!(
            self.group_round.is_none(),
            t("Cannot steer during a group chat round", "群聊轮次无法插话")
        );
        ensure!(
            self.core.can_steer(),
            ErrorCode::Conflict.message(t("Cannot steer the current turn", "当前轮无法插话"))
        );
        let index = queues.position(slug, id)?;
        self.send_queued(slug, queues, index, Some(self.next_entry))
    }

    pub fn can_steer(&self) -> bool {
        self.steering && self.core.can_steer() && self.group_round.is_none()
    }

    pub fn steer_notification(
        &mut self,
        slug: &str,
        queues: &mut MessageQueues,
        id: Uuid,
    ) -> Result<()> {
        if !self.can_steer() {
            return Ok(());
        }
        let Ok(index) = queues.position(slug, id) else {
            return Ok(());
        };
        self.send_queued(slug, queues, index, Some(self.next_entry))
    }

    fn send_queued(
        &mut self,
        slug: &str,
        queues: &mut MessageQueues,
        index: usize,
        steer: Option<usize>,
    ) -> Result<()> {
        let sent = queues.send_queued(
            slug,
            index,
            steer.is_some(),
            self.core.can_receive_notification(),
            |message| {
                let post = Posted::new(
                    message.attachments.prompt_text(&message.text).into_owned(),
                    Some((message.id, message.notification)),
                    None,
                    steer,
                );
                let text = message.text.clone();
                let attachments = message.attachments.clone();
                let input = match steer {
                    Some(entry) => Input::Steer {
                        entry,
                        text,
                        attachments,
                    },
                    None => Input::Prompt(text, attachments),
                };
                self.submit(input, Some(post)).is_ok()
            },
        )?;
        ensure!(
            sent,
            t(
                "Failed to send; the message is still in the queue",
                "发送失败，消息仍在队列中"
            )
        );
        Ok(())
    }

    pub fn deliver(
        &mut self,
        slug: &str,
        delivery: Delivery,
        store: &mut Store,
        queues: &mut MessageQueues,
    ) -> Result<()> {
        let live = !delivery.previous;
        let mut configuring = false;
        let mut config_updated = false;
        if live {
            self.rejoining = false;
        }
        match &delivery.record {
            Record::Posted(post) => self.posted(Posted {
                display: post.display.clone(),
                images: Vec::new(),
                ..*post
            }),
            Record::Event(Event::SteeringSupported(supported)) => self.steering = *supported,
            Record::Finished(_, timing) => {
                self.updated_at = chrono::DateTime::from_timestamp_millis(timing.completed_at_ms)
                    .map(|at| at.with_timezone(&chrono::Local));
            }
            Record::Event(Event::Ready(session, restore, options)) => {
                self.provider_id = Some(session.id.0.to_string());
                self.restore = Some(*restore);
                if let Some(options) = options {
                    self.apply_config(options);
                }
                if live {
                    let task = store
                        .library
                        .session_workspace(slug)
                        .context(t("Session not found", "找不到会话"))?
                        .2;
                    if *restore != Restore::Unavailable && task.acp.as_ref() != Some(session) {
                        store.save_acp(slug, session.clone())?;
                    }
                    configuring = true;
                }
            }
            Record::Event(Event::HistoryReply {
                id,
                completed_at: Some(time),
                ..
            }) if self.provider_id.is_none() => {
                self.history.set_reply_time(id, time.with_timezone(&Local));
            }
            Record::Event(Event::Update(update)) => match update.as_ref() {
                SessionUpdate::ConfigOptionUpdate(update) => {
                    self.apply_config(&update.config_options);
                    config_updated = true;
                }
                update if self.provider_id.is_none() => self.history.replay(update),
                _ => {}
            },
            Record::Event(Event::ConfigSet(result)) => {
                let was_default = std::mem::take(&mut self.applying_default);
                match result {
                    Ok(options) => {
                        if let Some(fb) = self.requested_fallback_model.take() {
                            self.fallback_model = Some(fb);
                        }
                        self.apply_config(options);
                    }
                    Err(_) => {
                        self.requested_fallback_model = None;
                    }
                }
                if live && self.starting() {
                    if let Err(error) = result {
                        if was_default {
                            self.requested_mode = None;
                            self.core.phase = Phase::Idle;
                            configuring = true;
                        } else {
                            bail!(
                                "{}",
                                crate::tf!(
                                    "Failed to set session option: {error}",
                                    "设置会话选项失败：{error}"
                                )
                            );
                        }
                    } else {
                        if let Some(mode) = self.requested_mode.take() {
                            if self
                                .config
                                .modes
                                .as_ref()
                                .is_some_and(|m| m.id == mode.id && m.current == mode.value)
                            {
                                let task = store
                                    .library
                                    .session_workspace(slug)
                                    .context(t("Session not found", "找不到会话"))?
                                    .2;
                                if !task.is_group_member() {
                                    let saved = task.acp.clone();
                                    store.save_permission_mode(
                                        slug,
                                        task.agent,
                                        saved.as_ref(),
                                        mode,
                                    )?;
                                }
                            } else if !was_default {
                                bail!(
                                    "{}",
                                    t("Permission mode did not take effect", "权限模式未生效")
                                );
                            }
                        }
                        self.core.phase = Phase::Idle;
                        configuring = true;
                    }
                }
            }
            _ => {}
        }
        let advance = self.turn.apply(&mut self.core, delivery);
        if live && self.group_round.is_some() {
            while let Some(token) = self.core.questions().front().map(|(id, _)| *id) {
                if !self
                    .core
                    .send(Input::Answer(token, crate::question::Answer::Decline), None)
                    .unwrap_or(false)
                {
                    break;
                }
            }
            let pending_rejects: Vec<_> = self
                .core
                .permissions()
                .iter()
                .filter_map(|perm| {
                    let reject = perm
                        .request
                        .options
                        .iter()
                        .find(|o| {
                            matches!(
                                o.kind,
                                agent_client_protocol::v1::schema::PermissionOptionKind::RejectOnce
                            )
                        })
                        .or_else(|| {
                            perm.request.options.iter().find(|o| {
                                matches!(
                                    o.kind,
                                    agent_client_protocol::v1::schema::PermissionOptionKind::RejectAlways
                                )
                            })
                        })?;
                    Some((perm.token, reject.option_id.clone()))
                })
                .collect();
            for (token, option_id) in pending_rejects {
                let _ = self.core.send(Input::Decide(token, option_id), None);
            }
        }
        let has_turn_reply = !self.turn.reply_text().trim().is_empty();
        for (id, outcome) in self.turn.steer_results.drain(..) {
            if let SteerOutcome::Rejected(error) = &outcome
                && error.to_ascii_lowercase().contains("already has an active")
            {
                self.steering = false;
            }
            let Some(id) = id else { continue };
            if !queues.is_in_flight_notification(slug, id) {
                if live && let SteerOutcome::Rejected(error) = outcome {
                    self.steer_error = Some(crate::tf!(
                        "Steer not confirmed · {error}",
                        "插话未确认 · {error}"
                    ));
                }
                continue;
            }
            let confirmed = matches!(outcome, SteerOutcome::Accepted)
                || (matches!(outcome, SteerOutcome::Cancelled)
                    && (has_turn_reply || self.turn.finished.is_some()));
            if confirmed {
                queues.confirm_notification(slug, id)?;
            } else {
                self.core.discard_steer_attempt(id);
                queues.reject_notification(slug, id)?;
                self.history.remove_user_notification(slug, id);
            }
        }
        if let Some((outcome, replies)) = self.turn.finished.take() {
            if outcome == ReplyOutcome::Completed {
                for id in queues.in_flight_notification_ids(slug) {
                    if self.core.replies.contains(id) && !self.core.replies.is_awaiting_steer(id) {
                        queues.confirm_notification(slug, id)?;
                    }
                }
            }
            self.notification_turn = false;
            self.helper_finished = outcome == ReplyOutcome::Completed;
            self.unread = self.helper_finished;
            if let Some(round) = self.group_round.take()
                && live
            {
                let text = replies
                    .iter()
                    .map(String::as_str)
                    .filter(|text| !text.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                self.group_result = Some((round, outcome, text));
            }
            for text in replies {
                self.history.push(false, text, self.updated_at, None);
            }
        }
        if !live {
            return Ok(());
        }
        self.check_connection()?;
        if configuring {
            if self.configure()? {
                return Ok(());
            }
            self.persist_session_config(slug, store)?;
            if self.send_on_connect {
                self.resume(slug, queues)?;
            }
            self.finish_configuration(queues.get(slug).is_some());
        } else {
            if config_updated {
                self.persist_session_config(slug, store)?;
            }
            if advance && !queues.notification_first(slug) {
                self.resume(slug, queues)?;
            }
        }
        Ok(())
    }

    pub fn prepare_config(
        &mut self,
        options: cli::ConfigOptions,
        sender: Option<&str>,
    ) -> Result<()> {
        let pairs = options.resolve()?;
        ensure!(
            sender.is_none()
                || !pairs
                    .iter()
                    .any(|p| crate::session_config::is_permission_key(&p.key)),
            t(
                "Switching permission mode must be performed by the user in the app or a regular terminal",
                "切换权限模式由用户在应用或普通终端中执行"
            )
        );
        ensure!(
            self.core.phase == Phase::Idle || self.core.phase.is_opening(),
            ErrorCode::Conflict.message(t(
                "Session options cannot be modified right now",
                "会话当前无法修改选项"
            ))
        );
        ensure!(
            self.config_job.is_none() && self.configs.is_empty(),
            ErrorCode::Conflict.message(t(
                "This session is applying another configuration; please wait",
                "该会话正在应用另一项配置，请稍候"
            ))
        );
        self.configs = pairs.into();
        Ok(())
    }

    pub fn finish_configuration(&mut self, queued: bool) {
        if let Some(mut job) = self.config_job.take() {
            job.receipt["config"] = self.config.snapshot();
            job.receipt["status"] = json!(self.status(queued));
            if job.receipt.get("message_id").is_some() && self.core.phase.is_running() {
                job.receipt["state"] = json!("submitted");
            }
            let _ = job.reply.send(Ok(job.receipt));
        }
    }

    pub fn reset_configuration(&mut self) {
        self.configs.clear();
        self.applying_default = false;
        self.requested_mode = None;
        self.requested_fallback_model = None;
        if matches!(
            self.core.phase,
            Phase::SwitchingModel | Phase::SwitchingMode
        ) {
            self.core.phase = Phase::Idle;
        }
    }

    // Wait for each ConfigSet before resolving the next option against the new choices.
    pub fn configure(&mut self) -> Result<bool> {
        if let Some(saved) = self.mode.take() {
            let slot = self
                .config
                .modes
                .as_ref()
                .filter(|slot| {
                    slot.id == saved.id
                        && slot
                            .choices
                            .iter()
                            .any(|choice| choice.value == saved.value)
                })
                .context(t(
                    "The previously selected permission mode is no longer available",
                    "上次选择的权限模式已不可用",
                ))?;
            if slot.current != saved.value {
                self.submit(
                    Input::SetConfig(saved.id, saved.value, Category::Mode),
                    None,
                )?;
                self.core.phase = Phase::SwitchingMode;
                return Ok(true);
            }
        }
        let model_supported = self.restore != Some(Restore::Unavailable)
            || self.config.modes.is_some()
            || self.config.thoughts.is_some()
            || self.config.speeds.is_some();
        loop {
            let mut from_default = false;
            let change = if let Some(step) =
                self.config
                    .next_default(&mut self.defaults, Some(&self.configs), model_supported)
            {
                from_default = true;
                step
            } else if let Some(pair) = self.configs.pop_front() {
                let sender = self
                    .config_job
                    .as_ref()
                    .and_then(|job| job.sender.as_deref());
                let Some(change) = self.config.change(&pair, sender)? else {
                    continue;
                };
                change
            } else {
                return Ok(false);
            };
            self.applying_default = from_default;
            self.requested_mode = change.mode();
            self.requested_fallback_model = (self.config.models.is_none()
                && change.category == Category::Model)
                .then(|| SavedConfigOption {
                    id: change.id.clone(),
                    value: change.value.clone(),
                });
            self.submit(change.input(), None)?;
            self.core.phase = if self.requested_mode.is_some() {
                Phase::SwitchingMode
            } else {
                Phase::SwitchingModel
            };
            return Ok(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::ContentChunk;
    use yi_session::watch::Subscriptions;

    #[test]
    fn watch_list_all_tracks_queue_and_unread_but_ignores_streamed_text() -> Result<()> {
        let data = tempfile::tempdir()?;
        let mut store = Store::open(data.path().to_owned())?;
        store.new_session(0, 0, crate::agent::Agent::CodexChat)?;
        let mut queues = store.open_message_queues()?;
        let task = store.library.session().unwrap();
        let slug = task.slug.clone();
        let chat = Chat::new(
            Session::new(Phase::Prompting),
            task,
            &ChatDefaults::default(),
            None,
            false,
        );
        let mut chats = HashMap::from([(slug.clone(), chat)]);
        let mut watches = Subscriptions::default();
        let providers = ProviderPreferences::default();
        let (tx, rx) = async_channel::bounded(1);
        let initial = commands::subscribe(
            &mut watches,
            Some(tx),
            cli::Session::WatchList {
                workspace: None,
                archived: false,
                all: true,
            },
            &store.library,
            |_| None,
            |topic| watch_snapshot(topic, &store.library, &chats, &queues, providers),
        )?;
        assert!(initial["revision"].is_string());
        let chat = chats.get_mut(&slug).unwrap();
        let chunk = SessionUpdate::AgentMessageChunk(ContentChunk::new("回复片段".into()));
        chat.deliver(
            &slug,
            Event::Update(Box::new(chunk)).into(),
            &mut store,
            &mut queues,
        )?;
        assert_eq!(chat.turn.reply_text(), "回复片段");
        let mut publish = |chats: &HashMap<String, Chat>, queues: &MessageQueues| {
            watches.publish(|topic| {
                watch_snapshot(topic, &store.library, chats, queues, providers).ok()
            });
        };
        publish(&chats, &queues);
        assert!(rx.is_empty());
        chats.get_mut(&slug).unwrap().unread = true;
        publish(&chats, &queues);
        assert_ne!(*rx.try_recv()?, initial);
        queues.dispatch(&slug, "待处理".into(), Default::default(), None)?;
        publish(&chats, &queues);
        assert!(rx.try_recv().is_ok());
        chats.get_mut(&slug).unwrap().core.phase = Phase::Idle;
        publish(&chats, &queues);
        assert!(rx.try_recv().is_ok());
        Ok(())
    }

    #[test]
    fn persists_and_restores_session_model_and_parameters_across_restart() -> Result<()> {
        use crate::acp::SavedSession;
        use agent_client_protocol::v1::schema::{SessionConfigSelectOption, SessionId};
        use yi_session::worker::Request;

        let make_options = |model: &str, effort: &str, speed: &str, mode: &str| {
            vec![
                SessionConfigOption::select(
                    "model",
                    "Model",
                    model.to_owned(),
                    vec![
                        SessionConfigSelectOption::new("m-default", "Default Model"),
                        SessionConfigSelectOption::new("m-pro", "Pro Model"),
                    ],
                )
                .category(Category::Model),
                SessionConfigOption::select(
                    "reasoning_effort",
                    "Effort",
                    effort.to_owned(),
                    vec![
                        SessionConfigSelectOption::new("medium", "Medium"),
                        SessionConfigSelectOption::new("xhigh", "XHigh"),
                    ],
                )
                .category(Category::ThoughtLevel),
                SessionConfigOption::select(
                    "service_tier",
                    "Speed",
                    speed.to_owned(),
                    vec![
                        SessionConfigSelectOption::new("default", "Standard"),
                        SessionConfigSelectOption::new("fast", "Fast"),
                    ],
                )
                .category(Category::Speed),
                SessionConfigOption::select(
                    "mode",
                    "Mode",
                    mode.to_owned(),
                    vec![
                        SessionConfigSelectOption::new("default", "Default"),
                        SessionConfigSelectOption::new("full-access", "Full access"),
                    ],
                )
                .category(Category::Mode),
            ]
        };

        let data = tempfile::tempdir()?;
        let slug = {
            let mut store = Store::open(data.path().to_owned())?;
            store.new_session(0, 0, crate::agent::Agent::CodexChat)?;
            let slug = store.library.session().unwrap().slug.clone();
            store.commit_draft(&slug, Some("持久化验证".into()))?;
            let mut queues = store.open_message_queues()?;
            let task = store.library.session().unwrap().clone();
            let (core, inbox, _ack) = Session::connected(Uuid::new_v4());
            let mut chat = Chat::new(core, &task, &ChatDefaults::default(), None, false);

            let saved = SavedSession {
                id: SessionId::new("provider-thread-1"),
                cwd: data.path().to_owned(),
            };
            chat.deliver(
                &slug,
                Event::Ready(
                    saved,
                    Restore::Load,
                    Some(make_options("m-default", "medium", "default", "default")),
                )
                .into(),
                &mut store,
                &mut queues,
            )?;

            // User changes model, thought level, speed, and permission mode.
            let opts: cli::ConfigOptions = serde_json::from_value(json!({
                "args": [],
                "model": "m-pro",
                "effort": "xhigh",
                "speed": "fast",
                "permission": "full-access",
                "configs": [],
            }))?;
            chat.prepare_config(opts, None)?;
            assert!(chat.configure()?);
            assert!(matches!(
                inbox.try_recv()?,
                Request::Send(Input::SetConfig(id, val, Category::Model), None)
                    if id.0.as_ref() == "model" && val.0.as_ref() == "m-pro"
            ));
            chat.deliver(
                &slug,
                Event::ConfigSet(Ok(make_options("m-pro", "medium", "default", "default"))).into(),
                &mut store,
                &mut queues,
            )?;
            assert!(matches!(
                inbox.try_recv()?,
                Request::Send(Input::SetConfig(id, val, Category::ThoughtLevel), None)
                    if id.0.as_ref() == "reasoning_effort" && val.0.as_ref() == "xhigh"
            ));
            chat.deliver(
                &slug,
                Event::ConfigSet(Ok(make_options("m-pro", "xhigh", "default", "default"))).into(),
                &mut store,
                &mut queues,
            )?;
            assert!(matches!(
                inbox.try_recv()?,
                Request::Send(Input::SetConfig(id, val, Category::Speed), None)
                    if id.0.as_ref() == "service_tier" && val.0.as_ref() == "fast"
            ));
            chat.deliver(
                &slug,
                Event::ConfigSet(Ok(make_options("m-pro", "xhigh", "fast", "default"))).into(),
                &mut store,
                &mut queues,
            )?;
            assert!(matches!(
                inbox.try_recv()?,
                Request::Send(Input::SetConfig(id, val, Category::Mode), None)
                    if id.0.as_ref() == "mode" && val.0.as_ref() == "full-access"
            ));
            chat.deliver(
                &slug,
                Event::ConfigSet(Ok(make_options("m-pro", "xhigh", "fast", "full-access"))).into(),
                &mut store,
                &mut queues,
            )?;
            assert!(inbox.is_empty());
            slug
        };

        // Simulate client restart by reopening Store from disk and reconnecting the session.
        let mut reopened = Store::open(data.path().to_owned())?;
        let mut queues = reopened.open_message_queues()?;
        let persisted = reopened
            .library
            .session_workspace(&slug)
            .expect("persisted session")
            .2
            .clone();
        assert_eq!(
            persisted
                .session_config
                .model
                .as_ref()
                .map(|m| m.value.0.as_ref()),
            Some("m-pro")
        );
        assert_eq!(
            persisted
                .session_config
                .thought_level
                .as_ref()
                .map(|t| t.value.0.as_ref()),
            Some("xhigh")
        );
        assert_eq!(
            persisted
                .session_config
                .speed
                .as_ref()
                .map(|s| s.value.0.as_ref()),
            Some("fast")
        );
        assert_eq!(
            persisted
                .permission_mode
                .as_ref()
                .map(|m| m.value.0.as_ref()),
            Some("full-access")
        );

        let mut defaults = ChatDefaults::default();
        defaults.set_default_model(crate::agent::Agent::CodexChat, Some("m-default".into()));
        let (core, inbox, _ack) = Session::connected(Uuid::new_v4());
        let mut restored_chat = Chat::new(core, &persisted, &defaults, None, false);

        // Runtime boots back with factory defaults on session load.
        let saved = persisted.acp.clone().unwrap();
        restored_chat.deliver(
            &slug,
            Event::Ready(
                saved,
                Restore::Load,
                Some(make_options("m-default", "medium", "default", "default")),
            )
            .into(),
            &mut reopened,
            &mut queues,
        )?;
        assert!(matches!(
            inbox.try_recv()?,
            Request::Send(Input::SetConfig(id, val, Category::Mode), None)
                if id.0.as_ref() == "mode" && val.0.as_ref() == "full-access"
        ));
        restored_chat.deliver(
            &slug,
            Event::ConfigSet(Ok(make_options(
                "m-default",
                "medium",
                "default",
                "full-access",
            )))
            .into(),
            &mut reopened,
            &mut queues,
        )?;
        assert!(matches!(
            inbox.try_recv()?,
            Request::Send(Input::SetConfig(id, val, Category::Model), None)
                if id.0.as_ref() == "model" && val.0.as_ref() == "m-pro"
        ));
        restored_chat.deliver(
            &slug,
            Event::ConfigSet(Ok(make_options(
                "m-pro",
                "medium",
                "default",
                "full-access",
            )))
            .into(),
            &mut reopened,
            &mut queues,
        )?;
        assert!(matches!(
            inbox.try_recv()?,
            Request::Send(Input::SetConfig(id, val, Category::ThoughtLevel), None)
                if id.0.as_ref() == "reasoning_effort" && val.0.as_ref() == "xhigh"
        ));
        restored_chat.deliver(
            &slug,
            Event::ConfigSet(Ok(make_options("m-pro", "xhigh", "default", "full-access"))).into(),
            &mut reopened,
            &mut queues,
        )?;
        assert!(matches!(
            inbox.try_recv()?,
            Request::Send(Input::SetConfig(id, val, Category::Speed), None)
                if id.0.as_ref() == "service_tier" && val.0.as_ref() == "fast"
        ));
        restored_chat.deliver(
            &slug,
            Event::ConfigSet(Ok(make_options("m-pro", "xhigh", "fast", "full-access"))).into(),
            &mut reopened,
            &mut queues,
        )?;
        assert_eq!(restored_chat.core.phase, Phase::Idle);
        assert!(inbox.is_empty());
        Ok(())
    }
}
