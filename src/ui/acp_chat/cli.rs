use super::*;
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use yi_code::cli::ConfigPair;

pub(in crate::ui) struct FailedCliCreation {
    slug: String,
    reply: tokio::sync::oneshot::Sender<Result<Value>>,
    error: anyhow::Error,
}

pub(in crate::ui) struct CliConfigJob {
    pub(in crate::ui) workspace_id: String,
    pub(in crate::ui) sender: Option<String>,
    pub(in crate::ui) pending: VecDeque<ConfigPair>,
    pub(in crate::ui) reply: tokio::sync::oneshot::Sender<Result<Value>>,
    pub(in crate::ui) first_message_id: Option<Uuid>,
    pub(in crate::ui) from_new: bool,
}

pub(in crate::ui) fn is_permission_key(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "permission" | "permission_mode" | "mode"
    )
}

pub(super) fn chat_config_json(chat: &Chat) -> Value {
    json!(
        [&chat.models, &chat.thoughts, &chat.speeds, &chat.modes]
            .into_iter()
            .flatten()
            .map(select_config_json)
            .collect::<Vec<_>>()
    )
}

pub(in crate::ui) fn config_options_json(config: &[SessionConfigOption]) -> Value {
    let models = SelectConfig::from_category(config, SessionConfigOptionCategory::Model);
    let thoughts = SelectConfig::from_category(config, SessionConfigOptionCategory::ThoughtLevel);
    let speeds = SelectConfig::from_category(config, SessionConfigOptionCategory::Speed);
    let modes = SelectConfig::from_category(config, SessionConfigOptionCategory::Mode);
    json!(
        [&models, &thoughts, &speeds, &modes]
            .into_iter()
            .flatten()
            .map(select_config_json)
            .collect::<Vec<_>>()
    )
}

fn select_config_json(config: &Arc<SelectConfig>) -> Value {
    json!({
        "key": config.id.0,
        "current": config.current.0,
        "category": config.category,
        "options": config
            .choices
            .iter()
            .map(|choice| json!({"value": choice.value.0, "label": choice.name}))
            .collect::<Vec<_>>(),
    })
}

fn format_choices(choices: &[&SessionConfigSelectOption]) -> String {
    choices
        .iter()
        .map(|choice| {
            if choice.name == choice.value.0.as_ref() {
                choice.value.0.to_string()
            } else {
                format!("{} ({})", choice.value.0, choice.name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn resolve_config_slot<'a>(chat: &'a Chat, key: &str) -> Result<&'a Arc<SelectConfig>> {
    let trimmed = key.trim();
    let slots = [&chat.models, &chat.thoughts, &chat.speeds, &chat.modes];
    if let Some(slot) = slots
        .into_iter()
        .flatten()
        .find(|config| config.id.0.as_ref() == trimmed)
    {
        return Ok(slot);
    }
    if let Some(slot) = slots
        .into_iter()
        .flatten()
        .find(|config| config.id.0.eq_ignore_ascii_case(trimmed))
    {
        return Ok(slot);
    }
    let alias_slot = match trimmed.to_ascii_lowercase().as_str() {
        "model" => chat.models.as_ref(),
        "effort" | "thought" | "thought_level" | "reasoning" | "reasoning_effort" => {
            chat.thoughts.as_ref()
        }
        "speed" | "tier" | "service_tier" => chat.speeds.as_ref(),
        "permission" | "permission_mode" | "mode" => chat.modes.as_ref(),
        _ => None,
    };
    if let Some(slot) = alias_slot {
        return Ok(slot);
    }
    let available: Vec<&str> = slots
        .into_iter()
        .flatten()
        .map(|config| config.id.0.as_ref())
        .collect();
    if available.is_empty() {
        bail!("当前会话没有可配置的选项");
    }
    bail!(
        "当前会话没有选项 \"{trimmed}\"；可用选项：{}",
        available.join(", ")
    );
}

fn tokenize_query(input: &str) -> Vec<String> {
    input
        .split(|c: char| !(c.is_alphanumeric() || c == '.'))
        .filter(|part| !part.is_empty())
        .map(|part| part.to_lowercase())
        .collect()
}

fn resolve_choice<'a>(
    config: &'a SelectConfig,
    query: &str,
) -> Result<&'a SessionConfigSelectOption> {
    let trimmed = query.trim();
    if let Some(exact) = config
        .choices
        .iter()
        .find(|choice| choice.value.0.as_ref() == trimmed)
    {
        return Ok(exact);
    }
    let ci_exact: Vec<&SessionConfigSelectOption> = config
        .choices
        .iter()
        .filter(|choice| {
            choice.value.0.eq_ignore_ascii_case(trimmed)
                || choice.name.eq_ignore_ascii_case(trimmed)
        })
        .collect();
    if ci_exact.len() == 1 {
        return Ok(ci_exact[0]);
    }
    let tokens = tokenize_query(trimmed);
    if !tokens.is_empty() {
        let matched: Vec<&SessionConfigSelectOption> = config
            .choices
            .iter()
            .filter(|choice| {
                let haystack = format!("{} {}", choice.value.0, choice.name).to_lowercase();
                let compact = haystack.replace(['/', '-', '_', '·', ' '], "");
                tokens
                    .iter()
                    .all(|token| haystack.contains(token) || compact.contains(token))
            })
            .collect();
        if matched.len() == 1 {
            return Ok(matched[0]);
        }
        if matched.len() > 1 {
            bail!(
                "选项 \"{}\" 的值 \"{trimmed}\" 匹配到多个候选：{}",
                config.id.0,
                format_choices(&matched)
            );
        }
    }
    let all: Vec<&SessionConfigSelectOption> = config.choices.iter().collect();
    bail!(
        "选项 \"{}\" 的值 \"{trimmed}\" 不可用；可选值：{}",
        config.id.0,
        format_choices(&all)
    );
}

fn live_status_str(
    chat: &Chat,
    queues: &Result<MessageQueues, String>,
    slug: &str,
) -> &'static str {
    if !chat.permissions.is_empty() {
        "awaiting_approval"
    } else if !chat.questions.is_empty() {
        "awaiting_answer"
    } else if chat.phase.is_running() {
        "running"
    } else if chat.phase.is_opening() {
        "connecting"
    } else if chat.error.is_some() || chat.queue_error.is_some() {
        "failed"
    } else if queues.as_ref().is_ok_and(|q| q.get(slug).is_some()) {
        "queued"
    } else if chat.unread_completed_at.is_some() {
        "unread"
    } else if chat.phase != Phase::Offline {
        "ready"
    } else {
        "offline"
    }
}

impl Chats {
    pub(in crate::ui) fn cache_provider_config(&mut self, agent: Agent, snapshot: Value) {
        if snapshot.as_array().is_some_and(|items| !items.is_empty()) {
            self.provider_configs.insert(agent, snapshot);
        }
    }

    pub(in crate::ui) fn cached_provider_config(
        &self,
        library: &Library,
        agent: Agent,
    ) -> Option<Value> {
        for task in library
            .sessions()
            .filter(|task| !task.archived && task.agent == agent)
        {
            if let Some(chat) = self.tasks.get(&task.slug)
                && chat.phase != Phase::Offline
            {
                let snapshot = chat_config_json(chat);
                if snapshot.as_array().is_some_and(|items| !items.is_empty()) {
                    return Some(snapshot);
                }
            }
        }
        self.provider_configs.get(&agent).cloned()
    }

    pub(in crate::ui) fn session_offline(&self, slug: &str) -> bool {
        self.tasks
            .get(slug)
            .is_none_or(|chat| chat.phase == Phase::Offline)
    }

    pub(in crate::ui) fn start_cli_config_job(&mut self, slug: &str, job: CliConfigJob) {
        let chat = self.tasks.entry(slug.to_owned()).or_default();
        if let Some(previous) = chat.cli_job.replace(job) {
            let _ = previous.reply.send(Err(anyhow!("被新的 CLI 配置任务取代")));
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
        if job.from_new {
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
        if let Some(mut queue) = queues.get(slug).cloned() {
            let before = queue.len();
            queue.retain(|item| item.id != message_id);
            if queue.len() != before {
                queues.replace(slug, queue)?;
            }
        }
        Ok(())
    }

    pub(in crate::ui) fn drive_cli_job(&mut self, slug: &str) {
        loop {
            let Some(chat) = self.tasks.get_mut(slug) else {
                return;
            };
            if chat.phase != Phase::Idle || chat.cli_job.is_none() {
                return;
            }
            if chat.cli_job.as_ref().is_some_and(|job| job.from_new)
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
                if job.from_new && chat.send_on_connect(&mut self.queues, slug) {
                    chat.transcript.sync(&chat.entries, true);
                }
                let config = chat_config_json(chat);
                let status = live_status_str(chat, &self.queues, slug);
                let value = if job.from_new {
                    let mut body = json!({
                        "session_id": slug,
                        "workspace_id": job.workspace_id,
                        "status": status,
                        "config": config,
                    });
                    if let Some(message_id) = job.first_message_id {
                        let queued = self.queues.as_ref().is_ok_and(|queues| {
                            queues
                                .get(slug)
                                .is_some_and(|queue| queue.iter().any(|item| item.id == message_id))
                        });
                        body["message_id"] = json!(message_id);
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
            let resolved = (|| -> Result<(SessionConfigId, SessionConfigValueId, SessionConfigOptionCategory, bool)> {
                let slot = resolve_config_slot(chat, &pair.key)?;
                let choice = resolve_choice(slot, &pair.value)?;
                if slot.category == SessionConfigOptionCategory::Mode {
                    super::super::cli_commands::require_terminal_user(sender, "切换权限模式")?;
                }
                Ok((
                    slot.id.clone(),
                    choice.value.clone(),
                    slot.category.clone(),
                    slot.current != choice.value,
                ))
            })();
            match resolved {
                Err(error) => {
                    self.fail_cli_job(slug, &format!("{error:#}"));
                    return;
                }
                Ok((_, _, _, false)) => continue,
                Ok((id, value, category, true)) => {
                    let requested_mode =
                        (category == SessionConfigOptionCategory::Mode).then(|| PermissionMode {
                            id: id.clone(),
                            value: value.clone(),
                        });
                    if !chat.send(acp::Input::SetConfig(id, value, category)) {
                        self.fail_cli_job(slug, "会话连接已断开");
                        return;
                    }
                    chat.phase = if requested_mode.is_some() {
                        Phase::SwitchingMode
                    } else {
                        Phase::SwitchingModel
                    };
                    chat.requested_mode = requested_mode;
                    chat.error = None;
                    return;
                }
            }
        }
    }

    pub(in crate::ui) fn cli_session(&self, task: &Conversation, workspace: &str) -> Value {
        let chat = self.tasks.get(&task.slug);
        let status = match self.session_status(task) {
            SessionStatus::Approval => "awaiting_approval",
            SessionStatus::Question => "awaiting_answer",
            SessionStatus::Failed => "failed",
            SessionStatus::Running => "running",
            SessionStatus::Connecting => "connecting",
            SessionStatus::Queued => "queued",
            SessionStatus::Unread => "unread",
            SessionStatus::Ready => "ready",
            SessionStatus::Offline => "offline",
        };
        json!({
            "id": task.slug, "name": task.name, "workspace_id": workspace,
            "agent": task.agent.name(), "provider_session_id": self.session_id(task),
            "status": if task.archived { "archived" } else { status },
            "closed": task.closed, "draft": task.draft,
            "error": chat.and_then(|chat| chat.error.as_ref().or(chat.queue_error.as_ref())),
        })
    }

    pub(in crate::ui) fn cli_session_details(&self, task: &Conversation, workspace: &str) -> Value {
        let mut result = self.cli_session(task, workspace);
        if let Some(chat) = self.tasks.get(&task.slug) {
            result["config"] = chat_config_json(chat);
            result["approvals"] = json!(
                chat.permissions
                    .iter()
                    .map(|permission| json!({
                        "id": permission.token,
                        "tool_call": permission.request.tool_call,
                        "options": permission.request.options,
                    }))
                    .collect::<Vec<_>>()
            );
        }
        result
    }

    pub(in crate::ui) fn cli_read(&self, id: &str, limit: usize) -> Result<Value> {
        let chat = self
            .tasks
            .get(id)
            .context("会话历史尚未加载，请先执行 session connect")?;
        ensure!(!chat.phase.is_opening(), "会话正在连接或加载历史");
        let mut messages: Vec<_> = chat
            .entries
            .iter()
            .rev()
            .filter_map(|entry| match entry {
                Entry::Message(role, _, text, _) => Some(json!({
                    "role": if *role == RoleInChat::User { "user" } else { "assistant" },
                    "text": text.chars().take(25_000).collect::<String>(),
                    "truncated": text.chars().nth(25_000).is_some(),
                })),
                _ => None,
            })
            .take(limit.clamp(1, 100))
            .collect();
        messages.reverse();
        Ok(json!(messages))
    }

    pub(in crate::ui) fn cli_reply_status(&self, id: &str, message: Uuid) -> Result<Value> {
        let chat = self.tasks.get(id);
        if let Some(chat) = chat {
            let can_be_waiting = chat.phase == Phase::Prompting
                && chat
                    .active_turn
                    .as_ref()
                    .is_some_and(|turn| turn.messages.contains(&message));
            let waiting = if can_be_waiting && !chat.permissions.is_empty() {
                Some("awaiting_approval")
            } else if can_be_waiting && !chat.questions.is_empty() {
                Some("awaiting_answer")
            } else {
                None
            };
            if let Some(status) = chat.message_replies.status(id, message, waiting) {
                return Ok(status);
            }
        }
        let queues = self
            .queues
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        ensure!(
            queues
                .get(id)
                .is_some_and(|queue| queue.iter().any(|item| item.id == message)),
            "此会话中找不到消息 {message}。请核对 ID，或检查消息是否已移出队列"
        );
        Ok(json!({
            "session_id": id,
            "message_id": message,
            "state": "queued",
            "session_status": chat.map_or("queued", |chat| live_status_str(chat, &self.queues, id)),
        }))
    }

    pub(in crate::ui) fn cli_queue(&self, id: &str) -> Result<Value> {
        let queues = self
            .queues
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(queues.get(id).map_or(json!([]), |queue| json!(queue)))
    }

    pub(in crate::ui) fn cli_dequeue(&mut self, id: &str, message: Uuid) -> Result<Value> {
        let queues = self
            .queues
            .as_mut()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let mut queue = queues.get(id).cloned().context("此会话没有待发消息")?;
        let index = queue
            .iter()
            .position(|item| item.id == message)
            .context("消息已发出或移除")?;
        queue.remove(index);
        queues.replace(id, queue)?;
        Ok(json!({"message_id": message}))
    }

    pub(in crate::ui) fn cli_move_message(&mut self, id: &str, message: Uuid) -> Result<Value> {
        let queues = self
            .queues
            .as_mut()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let mut queue = queues.get(id).cloned().context("此会话没有待发消息")?;
        let index = queue
            .iter()
            .position(|item| item.id == message)
            .context("消息已发出或移除")?;
        let item = queue.remove(index).context("消息已发出或移除")?;
        queue.push_front(item);
        queues.replace(id, queue)?;
        Ok(json!({"message_id": message}))
    }

    pub(in crate::ui) fn cli_steer(&mut self, id: &str, message: Uuid) -> Result<Value> {
        let chat = self.tasks.get_mut(id).context("会话尚未连接")?;
        ensure!(chat.can_steer(), "当前轮无法插话");
        let queues = self
            .queues
            .as_mut()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let index = queues
            .get(id)
            .and_then(|queue| queue.iter().position(|item| item.id == message))
            .context("消息已发出或移除")?;
        ensure!(
            chat.send_queued(queues, id, index, true),
            "未能提交插话消息"
        );
        chat.transcript.sync(&chat.entries, true);
        Ok(json!({"message_id": message, "accepted": true}))
    }

    pub(in crate::ui) fn cli_config_batch(
        &mut self,
        id: &str,
        workspace_id: &str,
        pairs: Vec<ConfigPair>,
        sender: Option<&str>,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<Value>>> {
        let chat = self.tasks.get(id).context("请先连接会话")?;
        ensure!(chat.phase == Phase::Idle, "会话当前无法修改选项");
        ensure!(chat.cli_job.is_none(), "该会话正在应用另一项配置，请稍候");
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.start_cli_config_job(
            id,
            CliConfigJob {
                workspace_id: workspace_id.to_owned(),
                sender: sender.map(str::to_owned),
                pending: VecDeque::from(pairs),
                reply: tx,
                first_message_id: None,
                from_new: false,
            },
        );
        self.drive_cli_job(id);
        Ok(rx)
    }

    pub(in crate::ui) fn cli_cancel(&mut self, id: &str) -> Result<Value> {
        let chat = self.tasks.get_mut(id).context("会话尚未连接")?;
        ensure!(chat.phase == Phase::Prompting, "会话没有正在执行的一轮");
        ensure!(chat.send(acp::Input::Cancel), "会话连接已断开");
        chat.phase = Phase::Cancelling;
        chat.permissions.clear();
        Ok(json!({"accepted": true}))
    }
}

impl Workspace {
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
            let _ = reply.send(Err(
                error.context(format!("清理首条待发消息失败：{cleanup:#}"))
            ));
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
                    matches!(chat.phase, Phase::Idle | Phase::Offline)
                        && chat.cli_job.is_none()
                        && chat.entries.is_empty()
                        && chat.draft.is_empty()
                        && chat.draft_attachments.is_empty()
                        && chat.attachment_import.is_none()
                })
                && self.ui_state.drafts.get(&slug).is_none_or(String::is_empty)
                && !(task(&self.view).is_some_and(|task| task.slug == slug)
                    && !self.chats.input.read(cx).value().is_empty());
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
                let _ = reply.send(Err(error.context("清理新会话失败，后台工作线程已关闭")));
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
        let chat = self.chats.tasks.get(id).context("会话尚未连接")?;
        let approval = chat
            .permissions
            .iter()
            .find(|permission| permission.token == request)
            .context("审批请求已结束")?;
        let choice = approval
            .request
            .options
            .iter()
            .find(|choice| choice.option_id.0.as_ref() == option)
            .context("审批选项已变化")?;
        let fields = &approval.request.tool_call.fields;
        let title = fields.title.as_deref().unwrap_or("智能体操作");
        let mut details = scope(fields.raw_input.as_ref());
        if let Some(locations) = &fields.locations {
            details.extend(file_locations(locations));
        }
        let detail = format!("{title}\n{}\n\n会话 ID：{id}", details.join("\n"));
        let buttons = ["取消", choice.name.as_str()];
        let answer = w.prompt(
            PromptLevel::Warning,
            "确认会话审批",
            Some(&detail),
            &buttons,
            cx,
        );
        let generation = chat.generation;
        let option = choice.option_id.clone();
        let id = id.to_owned();
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(1) {
                return;
            }
            let _ = this.update(cx, |s, cx| {
                if let Some(chat) = s.chats.tasks.get_mut(&id)
                    && chat.generation == generation
                    && chat.phase == Phase::Prompting
                    && chat
                        .permissions
                        .iter()
                        .any(|permission| permission.token == request)
                    && chat.send(acp::Input::Decide(request, option))
                {
                    chat.permissions
                        .retain(|permission| permission.token != request);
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
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        let queues = self
            .chats
            .queues
            .as_mut()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let mut queue = queues.get(id).cloned().unwrap_or_default();
        let was_empty = queue.is_empty();
        let message = Uuid::new_v4();
        queue.push_back(QueuedMessage {
            id: message,
            text,
            attachments: Attachments::default(),
        });
        queues.replace(id, queue)?;
        if was_empty {
            self.resume_cli_queue(id, w, cx);
        }
        let queued = self.chats.queues.as_ref().is_ok_and(|queues| {
            queues
                .get(id)
                .is_some_and(|queue| queue.iter().any(|item| item.id == message))
        });
        let mut body = json!({
            "session_id": id,
            "message_id": message,
            "state": if queued { "queued" } else { "submitted" },
        });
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
        if !self
            .chats
            .queues
            .as_ref()
            .is_ok_and(|queues| queues.get(id).is_some())
        {
            return;
        }
        let chat = self.chats.tasks.entry(id.to_owned()).or_default();
        if chat.phase.is_running() {
            return;
        }
        chat.send_on_connect = true;
        if chat.send_on_connect(&mut self.chats.queues, id) {
            chat.transcript.sync(&chat.entries, true);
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
        workspace.read_with(cx, |workspace, _| {
            let chats = &workspace.chats;
            assert!(!chats.tasks.contains_key(&session.slug));
            let status = chats.cli_reply_status(&session.slug, message_id).unwrap();
            assert_eq!(status["state"], "queued");
            assert_eq!(
                status["session_status"],
                chats.cli_session(session, "")["status"]
            );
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
        assert!(missing.contains("可选值"));
        assert!(missing.contains("auto/gpt-6.2-sol"));
    }
}
