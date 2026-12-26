use super::*;
use crate::{
    acp::worker::{Posted, Record},
    session_config::{Config, DefaultConfigStep, default_steps},
    session_messages::{RawMessage, format_recent_messages},
    session_settings::ChatDefaults,
    store::{Bot, PermissionMode},
};
use agent_client_protocol::v1::schema::{
    ContentBlock, SessionConfigOptionCategory as Category, SessionUpdate,
};
use anyhow::bail;
use chrono::{DateTime, Local};
use serde_json::json;
use std::collections::VecDeque;
use yi_session::{Event, Input, ReplyOutcome, Restore, Session, worker::turn::Turn};

pub(super) struct ConfigJob {
    pub receipt: Value,
    pub new_session: bool,
    pub sender: Option<String>,
    pub reply: tokio::sync::oneshot::Sender<Result<Value>>,
}

struct Message {
    is_user: bool,
    text: String,
    timestamp: Option<DateTime<Local>>,
}

pub(super) struct Chat {
    pub client: Client,
    pub core: Session,
    pub rejoining: bool,
    pub notification_turn: bool,
    pub config_job: Option<ConfigJob>,
    pub configs: VecDeque<cli::ConfigPair>,
    pub config: Config,
    pub provider_id: Option<String>,
    pub updated_at: Option<chrono::DateTime<chrono::Local>>,
    pub send_on_connect: bool,
    pub turn: Turn,
    pub group_round: Option<Uuid>,
    pub group_result: Option<(Uuid, ReplyOutcome, String)>,
    pub helper_finished: bool,
    pub unread: bool,
    history: VecDeque<Message>,
    steering: bool,
    next_entry: usize,
    pub defaults: VecDeque<DefaultConfigStep>,
    mode: Option<PermissionMode>,
    requested_mode: Option<PermissionMode>,
    restore: Option<Restore>,
}

impl Chat {
    pub fn new(
        client: Client,
        task: &Conversation,
        defaults: &ChatDefaults,
        bot: Option<&Bot>,
        rejoining: bool,
    ) -> Self {
        let group_bot = task.is_group_member() && bot.is_some();
        let mode = if group_bot || rejoining {
            None
        } else {
            task.permission_mode.clone()
        };
        let steps = if !rejoining && (task.acp.is_none() || group_bot) {
            default_steps(task.agent, defaults, bot, mode.is_some())
        } else {
            VecDeque::new()
        };
        Self {
            client,
            core: Session::new(Phase::Connecting),
            rejoining,
            notification_turn: false,
            config_job: None,
            configs: VecDeque::new(),
            config: Config::default(),
            provider_id: None,
            updated_at: None,
            send_on_connect: false,
            turn: Turn::default(),
            group_round: None,
            group_result: None,
            helper_finished: false,
            unread: false,
            history: VecDeque::new(),
            steering: task.agent.supports_builtin_steer(),
            next_entry: 0,
            defaults: steps,
            mode,
            requested_mode: None,
            restore: None,
        }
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
            self.turn.last_error.as_deref().unwrap_or("会话已断开")
        );
        Ok(())
    }

    pub fn status(&self, queued: bool) -> &'static str {
        self.core
            .status(queued, self.turn.last_error.is_some(), self.unread)
            .as_str()
    }

    fn remember(&mut self, is_user: bool, text: String, timestamp: Option<DateTime<Local>>) {
        if self.history.len() == 100 {
            self.history.pop_front();
        }
        self.history.push_back(Message {
            is_user,
            text,
            timestamp,
        });
    }

    pub fn recent_messages(&self, limit: usize, since: Option<DateTime<Local>>) -> Vec<Value> {
        let saved = self.history.iter().map(|msg| RawMessage {
            is_user: msg.is_user,
            text: &msg.text,
            timestamp: msg.timestamp,
        });
        let streaming = self.turn.replies().map(|text| RawMessage {
            is_user: false,
            text,
            timestamp: None,
        });
        format_recent_messages(saved.chain(streaming).collect(), limit, since)
    }

    fn posted(&mut self, post: Posted) {
        self.updated_at = Some(post.at.with_timezone(&Local));
        self.remember(true, post.display, self.updated_at);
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
        let message = post.as_ref().and_then(|p| p.message);
        let display = post.clone();
        let accepted = self.core.submit(input, message, |input| {
            ensure!(self.client.send(input, post), "会话连接已断开");
            Ok(())
        })?;
        ensure!(accepted, "当前会话状态不允许该操作");
        if let Some(post) = display {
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

    pub fn steer(&mut self, slug: &str, queues: &mut MessageQueues, id: Uuid) -> Result<()> {
        ensure!(
            self.steering,
            "当前不支持在回复期间直接插话，消息将保留在待发队列中"
        );
        ensure!(self.core.can_steer(), "当前轮无法插话");
        let index = queues.position(slug, id)?;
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
                let post = Posted {
                    display: message.attachments.prompt_text(&message.text).into_owned(),
                    notification: message.notification,
                    images: Vec::new(),
                    message: Some(message.id),
                    group: None,
                    steer,
                    at: chrono::Utc::now(),
                };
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
        ensure!(sent, "发送失败，消息仍在队列中");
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
                    self.config = Config::new(options);
                }
                if live {
                    let task = store
                        .library
                        .session_workspace(slug)
                        .context("找不到会话")?
                        .2;
                    if *restore != Restore::Unavailable && task.acp.as_ref() != Some(session) {
                        store.save_acp(slug, session.clone())?;
                    }
                    configuring = true;
                }
            }
            Record::Event(Event::Update(update)) => match update.as_ref() {
                SessionUpdate::ConfigOptionUpdate(update) => {
                    self.config = Config::new(&update.config_options)
                }
                SessionUpdate::UserMessageChunk(chunk)
                | SessionUpdate::AgentMessageChunk(chunk)
                    if self.provider_id.is_none() =>
                {
                    if let ContentBlock::Text(text) = &chunk.content {
                        self.remember(
                            matches!(update.as_ref(), SessionUpdate::UserMessageChunk(_)),
                            text.text.clone(),
                            None,
                        );
                    }
                }
                _ => {}
            },
            Record::Event(Event::ConfigSet(result)) => {
                if let Ok(options) = result {
                    self.config = Config::new(options);
                }
                if live && self.starting() {
                    if let Err(error) = result {
                        bail!("设置会话选项失败：{error}");
                    }
                    if let Some(mode) = self.requested_mode.take() {
                        ensure!(
                            self.config
                                .modes
                                .as_ref()
                                .is_some_and(|m| m.id == mode.id && m.current == mode.value),
                            "权限模式未生效"
                        );
                        let task = store
                            .library
                            .session_workspace(slug)
                            .context("找不到会话")?
                            .2;
                        let saved = task.acp.clone();
                        store.save_permission_mode(slug, task.agent, saved.as_ref(), mode)?;
                    }
                    self.core.phase = Phase::Idle;
                    configuring = true;
                }
            }
            _ => {}
        }
        let advance = self.turn.apply(&mut self.core, delivery);
        if let Some((outcome, replies)) = self.turn.finished.take() {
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
                self.remember(false, text, self.updated_at);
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
            if self.send_on_connect {
                self.resume(slug, queues)?;
            }
            self.finish_configuration(queues.get(slug).is_some());
        } else if advance && !queues.notification_first(slug) {
            self.resume(slug, queues)?;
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
            "切换权限模式由用户在应用或普通终端中执行"
        );
        ensure!(
            self.core.phase == Phase::Idle || self.core.phase.is_opening(),
            "会话当前无法修改选项"
        );
        ensure!(
            self.config_job.is_none() && self.configs.is_empty(),
            "该会话正在应用另一项配置，请稍候"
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
        self.requested_mode = None;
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
                .context("上次选择的权限模式已不可用")?;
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
            let change = if let Some(step) =
                self.config
                    .next_default(&mut self.defaults, Some(&self.configs), model_supported)
            {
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
            self.requested_mode = change.mode();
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
