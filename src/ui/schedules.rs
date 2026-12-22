use super::acp_chat::{
    ScheduledSessionConfig, SessionStatus, groups::Target as GroupTarget, segment_group,
    segment_pill_item,
};
use super::*;
use crate::{
    agent::Agent,
    schedule::{
        RunSource, RunStatus, ScheduleDraft, ScheduleRun, ScheduleStore, ScheduleTarget,
        ScheduleTrigger, ScheduledTask, format_local_display, format_relative_next, parse_hhmm,
        parse_local_datetime, parse_weekdays,
    },
    store::{Conversation, SessionLaunch},
};
use anyhow::{Context as _, Result, bail, ensure};
use chrono::{Duration as ChronoDuration, Local};
use gpui::{
    assets::IconName as Asset,
    component::{checkbox::Checkbox, spinner::Spinner},
};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use yi_code::cli::{self, ConfigPair};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerKind {
    Once,
    Interval,
    Daily,
    Weekly,
    Cron,
}

impl TriggerKind {
    const ALL: [Self; 5] = [
        Self::Once,
        Self::Interval,
        Self::Daily,
        Self::Weekly,
        Self::Cron,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Once => "一次性",
            Self::Interval => "固定间隔",
            Self::Daily => "每天",
            Self::Weekly => "每周",
            Self::Cron => "Cron",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetKind {
    Agent,
    Bot,
    Session,
    Group,
}

impl TargetKind {
    const ALL: [Self; 4] = [Self::Agent, Self::Bot, Self::Session, Self::Group];

    fn label(self) -> &'static str {
        match self {
            Self::Agent => "智能体",
            Self::Bot => "Bot",
            Self::Session => "已有会话",
            Self::Group => "群聊",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PendingScheduleTrigger {
    pub(super) task_id: Uuid,
    pub(super) source: RunSource,
}

#[derive(Default)]
pub(super) struct ScheduleViewState {
    pub(super) selected: Option<Uuid>,
}

pub(super) struct ScheduleEditor {
    name: Entity<InputState>,
    enabled: bool,
    catch_up: bool,
    trigger_kind: TriggerKind,
    once_at: Entity<InputState>,
    interval_minutes: Entity<InputState>,
    time_hhmm: Entity<InputState>,
    weekdays: Vec<u8>,
    cron_expr: Entity<InputState>,
    target_kind: TargetKind,
    workspace_id: String,
    agent: Agent,
    model: Entity<InputState>,
    bot_id: Option<Uuid>,
    session_id: Option<String>,
    group_id: Option<Uuid>,
    reuse_session: bool,
    prompt: Entity<TextareaState>,
}

impl ScheduleEditor {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx).placeholder("例如：每日代码巡检、工作日晨报汇总")
        });
        let once_at = cx.new(|cx| {
            InputState::new(window, cx).placeholder("YYYY-MM-DD HH:MM，例如 2026-12-20 09:00")
        });
        let interval_minutes =
            cx.new(|cx| InputState::new(window, cx).placeholder("分钟数（1 - 10080），例如 60"));
        let time_hhmm = cx.new(|cx| InputState::new(window, cx).placeholder("HH:MM，例如 09:00"));
        let cron_expr = cx
            .new(|cx| InputState::new(window, cx).placeholder("分 时 日 月 周，例如 0 9 * * 1-5"));
        let model = cx.new(|cx| InputState::new(window, cx).placeholder("留空跟随默认模型"));
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("定时触发时发送给智能体、Bot 或群聊的任务指令…")
        });
        cx.subscribe_in(&prompt, window, |_, input, event: &InputEvent, w, cx| {
            if matches!(
                event,
                InputEvent::PressEnter {
                    secondary: false,
                    ..
                }
            ) {
                input.update(cx, |input, cx| {
                    super::acp_chat::composer::continue_markdown_list_on_enter(input, w, cx);
                });
            }
        })
        .detach();
        for input in [&once_at, &interval_minutes, &time_hhmm, &cron_expr, &model] {
            cx.observe(input, |_, _, cx| cx.notify()).detach();
        }
        Self {
            name,
            enabled: true,
            catch_up: false,
            trigger_kind: TriggerKind::Daily,
            once_at,
            interval_minutes,
            time_hhmm,
            weekdays: vec![1, 2, 3, 4, 5],
            cron_expr,
            target_kind: TargetKind::Agent,
            workspace_id: "scratch".into(),
            agent: Agent::AntigravityChat,
            model,
            bot_id: None,
            session_id: None,
            group_id: None,
            reuse_session: false,
            prompt,
        }
    }

    fn build_trigger(&self, cx: &App) -> Result<ScheduleTrigger> {
        let raw = match self.trigger_kind {
            TriggerKind::Once => ScheduleTrigger::Once {
                at: self.once_at.read(cx).value().to_string(),
            },
            TriggerKind::Interval => {
                let text = self.interval_minutes.read(cx).value();
                let every_minutes: u32 = text
                    .trim()
                    .parse()
                    .with_context(|| format!("请输入有效的间隔分钟数：「{}」", text.trim()))?;
                ScheduleTrigger::Interval { every_minutes }
            }
            TriggerKind::Daily => {
                let (hour, minute) = parse_hhmm(&self.time_hhmm.read(cx).value())?;
                ScheduleTrigger::Daily { hour, minute }
            }
            TriggerKind::Weekly => {
                let (hour, minute) = parse_hhmm(&self.time_hhmm.read(cx).value())?;
                ScheduleTrigger::Weekly {
                    days: self.weekdays.clone(),
                    hour,
                    minute,
                }
            }
            TriggerKind::Cron => ScheduleTrigger::Cron {
                expression: self.cron_expr.read(cx).value().to_string(),
            },
        };
        raw.normalize()
    }
}

pub(super) struct ScheduleRuntime {
    pub(super) store: ScheduleStore,
    pub(super) hydrated: bool,
    pub(super) queue: VecDeque<PendingScheduleTrigger>,
    pub(super) pending_model: Option<(String, String)>,
}

impl ScheduleRuntime {
    pub(super) fn load(dir: &std::path::Path) -> (Self, Option<String>) {
        match ScheduleStore::load(dir) {
            Ok(store) => (
                Self {
                    store,
                    hydrated: false,
                    queue: VecDeque::new(),
                    pending_model: None,
                },
                None,
            ),
            Err(err) => (
                Self {
                    store: ScheduleStore::default(),
                    hydrated: false,
                    queue: VecDeque::new(),
                    pending_model: None,
                },
                Some(format!("{err:#}")),
            ),
        }
    }
}

impl Workspace {
    pub(super) fn start_schedule_loop(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update_in(cx, |s, w, cx| {
                    s.tick_schedules(w, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn tick_schedules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.projects_hydrated {
            return;
        }
        let now = Local::now();
        if !self.schedules.hydrated {
            self.schedules.hydrated = true;
            let (changed, catch_up_ids) = self.schedules.store.reconcile_on_startup(now);
            if changed {
                self.save_schedules(cx);
            }
            for id in catch_up_ids {
                self.schedules.queue.push_back(PendingScheduleTrigger {
                    task_id: id,
                    source: RunSource::Scheduled,
                });
            }
        }
        let due_ids = self.schedules.store.take_due(now);
        if !due_ids.is_empty() {
            self.save_schedules(cx);
            for id in due_ids {
                self.schedules.queue.push_back(PendingScheduleTrigger {
                    task_id: id,
                    source: RunSource::Scheduled,
                });
            }
            cx.notify();
        }
        self.pump_schedule_queue(window, cx);
    }

    pub(super) fn pump_schedule_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.projects_hydrated || self.pending_command.is_some() || self.pending_cli.is_some() {
            return;
        }
        while let Some(trigger) = self.schedules.queue.pop_front() {
            let needs_backend =
                self.execute_scheduled_task(trigger.task_id, trigger.source, window, cx);
            if needs_backend {
                break;
            }
        }
    }

    pub(super) fn finish_scheduled_model_if_needed(
        &mut self,
        slug: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((pending_slug, model)) = self.schedules.pending_model.as_ref() else {
            return;
        };
        if pending_slug != slug {
            return;
        }
        let model = model.clone();
        self.schedules.pending_model = None;
        let (reply, _rx) = tokio::sync::oneshot::channel();
        self.chats.start_cli_config_job(
            slug,
            acp_chat::cli::CliConfigJob {
                creation: None,
                sender: None,
                pending: VecDeque::from([ConfigPair {
                    key: "model".into(),
                    value: model,
                }]),
                reply,
                first_message_id: None,
            },
        );
        self.open_chat(slug, window, cx);
        self.chats.drive_cli_job(slug);
    }

    fn save_schedules(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.schedules.store.save(&self.ui_state_dir) {
            self.push_notice(
                notices::NoticeLevel::Error,
                format!("保存定时任务失败：{err:#}"),
                cx,
            );
        }
    }

    /// Returns `true` if a `Command` was dispatched to `Backend` (so caller should pause queue until completion).
    fn execute_scheduled_task(
        &mut self,
        task_id: Uuid,
        source: RunSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(task) = self.schedules.store.get(task_id).cloned() else {
            return false;
        };
        let started_at = Local::now().to_rfc3339();
        let outcome = self.dispatch_scheduled_target(&task, window, cx);
        match outcome {
            Ok(dispatched) => {
                let run = ScheduleRun {
                    id: Uuid::new_v4(),
                    started_at,
                    source,
                    status: RunStatus::Launched,
                    session_id: dispatched.session_id.clone(),
                    group_id: dispatched.group_id,
                    round_id: dispatched.round_id,
                    message_id: dispatched.message_id.clone(),
                    detail: dispatched.detail.clone(),
                };
                self.schedules
                    .store
                    .record_run(task.id, run, dispatched.update_last_session);
                self.save_schedules(cx);
                let target = dispatched
                    .session_id
                    .map(notices::NoticeTarget::Session)
                    .or_else(|| dispatched.group_id.map(notices::NoticeTarget::Group))
                    .or(Some(notices::NoticeTarget::Schedules));
                self.push_notice_with(
                    notices::NoticeLevel::Info,
                    Some(format!("定时任务 · {}", task.name)),
                    format!("{}：{}", source.label(), dispatched.detail),
                    target,
                    cx,
                );
                cx.notify();
                dispatched.uses_backend
            }
            Err(err) => {
                let err_text = format!("{err:#}");
                let run = ScheduleRun {
                    id: Uuid::new_v4(),
                    started_at,
                    source,
                    status: RunStatus::Failed,
                    session_id: None,
                    group_id: None,
                    round_id: None,
                    message_id: None,
                    detail: err_text.clone(),
                };
                self.schedules.store.record_run(task.id, run, None);
                self.save_schedules(cx);
                self.push_notice_with(
                    notices::NoticeLevel::Error,
                    Some(format!("定时任务失败 · {}", task.name)),
                    err_text,
                    Some(notices::NoticeTarget::Schedules),
                    cx,
                );
                cx.notify();
                false
            }
        }
    }

    fn dispatch_scheduled_target(
        &mut self,
        task: &ScheduledTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<DispatchedSchedule> {
        match &task.target {
            ScheduleTarget::Group { group_id } => {
                let (_, group) = self
                    .view
                    .library
                    .group(*group_id)
                    .context("目标群聊不存在或已被删除")?;
                let group_name = group.name.clone();
                let text = task.prompt.trim().to_owned();
                ensure!(!text.is_empty(), "群聊定时任务的提示词不能为空");
                let value =
                    self.group_send(*group_id, None, text, GroupTarget::Auto, window, cx)?;
                let round_id = value["round_id"]
                    .as_str()
                    .and_then(|s| Uuid::parse_str(s).ok());
                Ok(DispatchedSchedule {
                    session_id: None,
                    group_id: Some(*group_id),
                    round_id,
                    message_id: None,
                    update_last_session: None,
                    detail: format!("已向群聊「{group_name}」发送消息"),
                    uses_backend: false,
                })
            }
            ScheduleTarget::Session { session_id } => {
                let (_, _, session) = self
                    .view
                    .library
                    .session_workspace(session_id)
                    .context("目标会话不存在或已被删除")?;
                ensure!(!session.archived, "目标会话已归档，请先恢复或更换目标");
                ensure!(!session.is_group_member(), "群成员会话请改为指向对应群聊");
                ensure!(
                    self.settings.can_use_provider(session.agent),
                    "供应商 {} 当前未启用或不可用",
                    session.agent.name()
                );
                let session_name = session.name.clone();
                let is_draft = session.can_configure();
                let text = task.prompt.trim().to_owned();
                ensure!(!text.is_empty(), "会话定时任务的提示词不能为空");
                if is_draft {
                    ensure!(
                        self.chats.message_queues()?.get(session_id).is_none(),
                        "目标临时会话已有待发任务"
                    );
                    let (msg_id, _) = self
                        .chats
                        .message_queues()?
                        .dispatch(session_id, text, None)?;
                    self.run(Command::CommitCliDraft(session_id.clone()), cx);
                    Ok(DispatchedSchedule {
                        session_id: Some(session_id.clone()),
                        group_id: None,
                        round_id: None,
                        message_id: Some(msg_id.to_string()),
                        update_last_session: None,
                        detail: format!("已向会话「{session_name}」发送消息"),
                        uses_backend: self.pending_command.is_some(),
                    })
                } else {
                    let value = self.cli_send(session_id, text, None, window, cx)?;
                    let message_id = value["message_id"].as_str().map(str::to_owned);
                    Ok(DispatchedSchedule {
                        session_id: Some(session_id.clone()),
                        group_id: None,
                        round_id: None,
                        message_id,
                        update_last_session: None,
                        detail: format!("已向会话「{session_name}」发送消息"),
                        uses_backend: false,
                    })
                }
            }
            ScheduleTarget::Bot {
                workspace_id,
                bot_id,
                reuse_session,
            } => {
                let workspace = self
                    .view
                    .library
                    .workspace_by_id(workspace_id)
                    .context("目标工作区不存在或已被删除")?;
                let ws_name = workspace.name.clone();
                let bot = self
                    .view
                    .library
                    .global_bot(*bot_id)
                    .context("目标 Bot 不存在或已被删除")?
                    .clone();
                ensure!(
                    self.settings.can_use_provider(bot.agent),
                    "供应商 {} 当前未启用或不可用",
                    bot.agent.name()
                );
                let prompt = if task.prompt.trim().is_empty() {
                    bot.prompt.trim().to_owned()
                } else {
                    task.prompt.trim().to_owned()
                };
                ensure!(!prompt.is_empty(), "任务提示词与 Bot 默认提示词均为空");

                if *reuse_session
                    && let Some(prev_slug) = task.last_session_id.as_deref()
                    && let Some((_, prev_ws, prev_sess)) =
                        self.view.library.session_workspace(prev_slug)
                    && can_reuse_scheduled_bot_session(prev_ws, prev_sess, workspace_id, &bot)
                {
                    let desired = scheduled_bot_config(&bot, &self.settings.chat_defaults);
                    self.sync_reused_scheduled_session(prev_slug, bot.agent, desired, window, cx);
                    let value = self.cli_send(prev_slug, prompt, None, window, cx)?;
                    let message_id = value["message_id"].as_str().map(str::to_owned);
                    return Ok(DispatchedSchedule {
                        session_id: Some(prev_slug.to_owned()),
                        group_id: None,
                        round_id: None,
                        message_id,
                        update_last_session: None,
                        detail: format!("已在复用会话中触发 Bot「{}」", bot.name),
                        uses_backend: false,
                    });
                }

                let slug = format!("sched-bot-{}", Uuid::new_v4().simple());
                let (msg_id, _) = self.chats.message_queues()?.dispatch(&slug, prompt, None)?;
                self.run(
                    Command::RunGlobalBot(
                        workspace_id.clone(),
                        *bot_id,
                        slug.clone(),
                        SessionLaunch::Scheduled(task.id),
                    ),
                    cx,
                );
                if self.pending_command.is_none() {
                    self.discard_first_prompt(&slug, cx);
                    bail!("后台工作线程不可用");
                }
                let detail = if workspace_id == "scratch" {
                    format!("已启动 Bot「{}」", bot.name)
                } else {
                    format!("已在「{ws_name}」启动 Bot「{}」", bot.name)
                };
                Ok(DispatchedSchedule {
                    session_id: Some(slug.clone()),
                    group_id: None,
                    round_id: None,
                    message_id: Some(msg_id.to_string()),
                    update_last_session: Some(slug),
                    detail,
                    uses_backend: true,
                })
            }
            ScheduleTarget::Agent {
                workspace_id,
                agent,
                reuse_session,
                model,
            } => {
                let workspace = self
                    .view
                    .library
                    .workspace_by_id(workspace_id)
                    .context("目标工作区不存在或已被删除")?;
                let ws_name = workspace.name.clone();
                ensure!(
                    self.settings.can_use_provider(*agent),
                    "供应商 {} 当前未启用或不可用",
                    agent.name()
                );
                let prompt = task.prompt.trim().to_owned();
                ensure!(!prompt.is_empty(), "任务提示词不能为空");

                if *reuse_session
                    && let Some(prev_slug) = task.last_session_id.as_deref()
                    && let Some((_, prev_ws, prev_sess)) =
                        self.view.library.session_workspace(prev_slug)
                    && can_reuse_scheduled_agent_session(prev_ws, prev_sess, workspace_id, *agent)
                {
                    let desired = scheduled_agent_config(
                        *agent,
                        model.as_deref(),
                        &self.settings.chat_defaults,
                    );
                    self.sync_reused_scheduled_session(prev_slug, *agent, desired, window, cx);
                    let value = self.cli_send(prev_slug, prompt, None, window, cx)?;
                    let message_id = value["message_id"].as_str().map(str::to_owned);
                    return Ok(DispatchedSchedule {
                        session_id: Some(prev_slug.to_owned()),
                        group_id: None,
                        round_id: None,
                        message_id,
                        update_last_session: None,
                        detail: format!("已在复用会话中触发 {}", agent.name()),
                        uses_backend: false,
                    });
                }

                let slug = format!("sched-{}", Uuid::new_v4().simple());
                let title = if *reuse_session {
                    task.name.clone()
                } else {
                    format!("{} · {}", task.name, Local::now().format("%m-%d %H:%M"))
                };
                let (msg_id, _) = self.chats.message_queues()?.dispatch(&slug, prompt, None)?;
                if let Some(m) = model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                    self.schedules.pending_model = Some((slug.clone(), m.to_owned()));
                }
                self.run(
                    Command::CreateSession(
                        workspace_id.clone(),
                        slug.clone(),
                        title,
                        *agent,
                        SessionLaunch::Scheduled(task.id),
                    ),
                    cx,
                );
                if self.pending_command.is_none() {
                    self.schedules.pending_model = None;
                    self.discard_first_prompt(&slug, cx);
                    bail!("后台工作线程不可用");
                }
                let detail = if workspace_id == "scratch" {
                    format!("已启动 {} 会话", agent.name())
                } else {
                    format!("已在「{ws_name}」启动 {} 会话", agent.name())
                };
                Ok(DispatchedSchedule {
                    session_id: Some(slug.clone()),
                    group_id: None,
                    round_id: None,
                    message_id: Some(msg_id.to_string()),
                    update_last_session: Some(slug),
                    detail,
                    uses_backend: true,
                })
            }
        }
    }

    pub(super) fn trigger_schedule_now(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        ensure!(
            self.schedules.store.get(id).is_some(),
            "找不到定时任务 {id}"
        );
        if self.pending_command.is_some() || self.pending_cli.is_some() {
            self.schedules.queue.push_back(PendingScheduleTrigger {
                task_id: id,
                source: RunSource::Manual,
            });
            cx.notify();
            return Ok(json!({
                "id": id,
                "queued": true,
                "message": "工作台正在处理其他操作，已排入定时执行队列"
            }));
        }
        self.execute_scheduled_task(id, RunSource::Manual, window, cx);
        let task = self.schedules.store.get(id);
        let run = task.and_then(ScheduledTask::last_run);
        Ok(json!({
            "id": id,
            "queued": false,
            "run": run,
        }))
    }

    pub(super) fn handle_cli_schedule_action(
        &mut self,
        action: cli::Schedule,
        sender: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        use cli::Schedule as S;
        match action {
            S::List { enabled } => {
                let items: Vec<Value> = self
                    .schedules
                    .store
                    .tasks()
                    .iter()
                    .filter(|t| !enabled || t.enabled)
                    .map(|t| self.schedule_summary_json(t))
                    .collect();
                Ok(Value::Array(items))
            }
            S::Show { id, limit } => {
                let task = self
                    .schedules
                    .store
                    .get(id)
                    .with_context(|| format!("找不到定时任务 {id}"))?;
                Ok(self.schedule_detail_json(task, limit.clamp(1, 50)))
            }
            S::Save(args) => {
                let cli::ScheduleSaveArgs {
                    id,
                    name,
                    once,
                    every,
                    daily,
                    weekly,
                    cron,
                    workspace,
                    agent,
                    model,
                    bot,
                    session,
                    group,
                    reuse_session,
                    text,
                    file: _,
                    enabled,
                    catch_up,
                } = *args;
                let existing = match id {
                    Some(id) => Some(
                        self.schedules
                            .store
                            .get(id)
                            .with_context(|| format!("找不到定时任务 {id}"))?
                            .clone(),
                    ),
                    None => None,
                };
                let trigger = build_cli_trigger(
                    once,
                    every,
                    daily,
                    weekly,
                    cron,
                    existing.as_ref().map(|t| &t.trigger),
                )?;
                let target = self.build_cli_target(
                    workspace,
                    agent,
                    model,
                    bot,
                    session,
                    group,
                    reuse_session,
                    existing.as_ref().map(|t| &t.target),
                    sender,
                )?;
                self.validate_schedule_target(&target, sender)?;
                let final_name = name
                    .or_else(|| existing.as_ref().map(|t| t.name.clone()))
                    .context("请通过 --name 指定任务名称")?;
                let final_prompt = text
                    .or_else(|| existing.as_ref().map(|t| t.prompt.clone()))
                    .unwrap_or_default();
                let final_enabled =
                    enabled.unwrap_or_else(|| existing.as_ref().is_none_or(|t| t.enabled));
                let final_catch_up =
                    catch_up.unwrap_or_else(|| existing.as_ref().is_some_and(|t| t.catch_up));

                let saved = self.schedules.store.upsert(
                    ScheduleDraft {
                        id,
                        name: final_name,
                        enabled: final_enabled,
                        trigger,
                        target,
                        prompt: final_prompt,
                        catch_up: final_catch_up,
                    },
                    Local::now(),
                )?;
                self.save_schedules(cx);
                cx.notify();
                Ok(self.schedule_detail_json(&saved, 5))
            }
            S::Enable { id } => {
                let saved = self.schedules.store.set_enabled(id, true, Local::now())?;
                self.save_schedules(cx);
                cx.notify();
                Ok(self.schedule_summary_json(&saved))
            }
            S::Disable { id } => {
                let saved = self.schedules.store.set_enabled(id, false, Local::now())?;
                self.save_schedules(cx);
                cx.notify();
                Ok(self.schedule_summary_json(&saved))
            }
            S::Run { id } => self.trigger_schedule_now(id, window, cx),
            S::Delete { id, confirm } => {
                ensure!(confirm, "请使用 --confirm 确认删除定时任务");
                let removed = self.schedules.store.delete(id)?;
                if self.schedule_view.selected == Some(id) {
                    self.schedule_view.selected = None;
                }
                self.save_schedules(cx);
                cx.notify();
                Ok(json!({
                    "deleted": true,
                    "id": removed.id,
                    "name": removed.name,
                }))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_cli_target(
        &self,
        workspace: Option<String>,
        agent: Option<cli::ProviderName>,
        model: Option<String>,
        bot: Option<Uuid>,
        session: Option<String>,
        group: Option<Uuid>,
        reuse_session: Option<bool>,
        existing: Option<&ScheduleTarget>,
        sender: Option<&str>,
    ) -> Result<ScheduleTarget> {
        build_cli_schedule_target(
            &self.view.library,
            workspace,
            agent,
            model,
            bot,
            session,
            group,
            reuse_session,
            existing,
            sender,
        )
    }

    fn default_schedule_workspace(&self, sender: Option<&str>) -> String {
        resolve_default_schedule_workspace(&self.view.library, sender)
    }

    fn sync_reused_scheduled_session(
        &mut self,
        slug: &str,
        agent: Agent,
        config: ScheduledSessionConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_chat(slug, window, cx);
        self.chats
            .apply_scheduled_config(slug, agent, config, &self.ui_state.known_models);
    }

    fn validate_schedule_target(
        &self,
        target: &ScheduleTarget,
        sender: Option<&str>,
    ) -> Result<()> {
        match target {
            ScheduleTarget::Agent {
                workspace_id,
                agent,
                ..
            } => {
                self.view
                    .library
                    .workspace_by_id(workspace_id)
                    .with_context(|| format!("找不到目标工作区：{workspace_id}"))?;
                ensure!(
                    self.settings.provider_enabled(*agent),
                    "供应商 {} 未启用",
                    agent.name()
                );
            }
            ScheduleTarget::Bot {
                workspace_id,
                bot_id,
                ..
            } => {
                self.view
                    .library
                    .workspace_by_id(workspace_id)
                    .with_context(|| format!("找不到目标工作区：{workspace_id}"))?;
                let bot = self
                    .view
                    .library
                    .global_bot(*bot_id)
                    .with_context(|| format!("找不到 Bot：{bot_id}"))?;
                ensure!(
                    self.settings.provider_enabled(bot.agent),
                    "Bot 关联的供应商 {} 未启用",
                    bot.agent.name()
                );
            }
            ScheduleTarget::Session { session_id } => {
                let (_, _, session) = self
                    .view
                    .library
                    .session_workspace(session_id)
                    .with_context(|| format!("找不到目标会话：{session_id}"))?;
                ensure!(!session.archived, "目标会话已归档，请先恢复或更换目标");
                ensure!(!session.is_group_member(), "群成员会话请改为选择对应群聊");
            }
            ScheduleTarget::Group { group_id } => {
                if let Some(slug) = sender
                    && let Some(own) = self.view.library.member_group(slug)
                {
                    ensure!(
                        own.id == *group_id,
                        "托管会话只能为所在群聊配置群聊定时任务"
                    );
                }
                self.view
                    .library
                    .group(*group_id)
                    .with_context(|| format!("找不到目标群聊：{group_id}"))?;
            }
        }
        Ok(())
    }

    fn schedule_target_label(&self, target: &ScheduleTarget) -> String {
        match target {
            ScheduleTarget::Agent {
                workspace_id,
                agent,
                reuse_session,
                model,
            } => {
                let ws_label = self.workspace_display_label(workspace_id);
                let mut parts = vec![format!("{} · {ws_label}", agent.name())];
                if let Some(m) = model.as_deref().filter(|m| !m.is_empty()) {
                    parts.push(m.to_owned());
                }
                if *reuse_session {
                    parts.push("复用会话".into());
                }
                parts.join(" · ")
            }
            ScheduleTarget::Bot {
                workspace_id,
                bot_id,
                reuse_session,
            } => {
                let bot_name = self
                    .view
                    .library
                    .global_bot(*bot_id)
                    .map_or("已删除的 Bot", |b| b.name.as_str());
                let ws_label = self.workspace_display_label(workspace_id);
                if *reuse_session {
                    format!("Bot「{bot_name}」 · {ws_label} · 复用会话")
                } else {
                    format!("Bot「{bot_name}」 · {ws_label}")
                }
            }
            ScheduleTarget::Session { session_id } => {
                let name = self
                    .view
                    .library
                    .session_workspace(session_id)
                    .map(|(_, _, s)| s.name.as_str())
                    .unwrap_or("已删除的会话");
                format!("会话「{name}」")
            }
            ScheduleTarget::Group { group_id } => {
                let name = self
                    .view
                    .library
                    .group(*group_id)
                    .map(|(_, g)| g.name.as_str())
                    .unwrap_or("已删除的群聊");
                format!("群聊「{name}」")
            }
        }
    }

    fn workspace_display_label(&self, workspace_id: &str) -> String {
        if workspace_id == "scratch" {
            return "不绑定工作区".into();
        }
        for project in self.view.library.projects.iter().filter(|p| !p.scratch) {
            if let Some(ws) = project.workspaces.iter().find(|w| w.id == workspace_id) {
                return format!("{} / {}", project.name(), ws.name);
            }
        }
        format!("工作区({workspace_id})")
    }

    fn schedule_summary_json(&self, task: &ScheduledTask) -> Value {
        json!({
            "id": task.id,
            "name": task.name,
            "enabled": task.enabled,
            "trigger": task.trigger,
            "trigger_summary": task.trigger.summary(),
            "target": task.target,
            "target_summary": self.schedule_target_label(&task.target),
            "catch_up": task.catch_up,
            "next_run_at": task.next_run_at,
            "last_run_at": task.last_run_at,
            "last_session_id": task.last_session_id,
            "last_status": task.last_run().map(|r| r.status),
            "run_count": task.runs.len(),
        })
    }

    fn schedule_detail_json(&self, task: &ScheduledTask, limit: usize) -> Value {
        let mut value = self.schedule_summary_json(task);
        value["prompt"] = json!(task.prompt);
        value["created_at"] = json!(task.created_at);
        value["updated_at"] = json!(task.updated_at);
        value["runs"] = json!(task.runs.iter().take(limit).collect::<Vec<_>>());
        value
    }

    // ─── Editor State & Actions ──────────────────────────────────────────────

    pub(super) fn begin_schedule_editor(
        &mut self,
        id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = id.and_then(|id| self.schedules.store.get(id)).cloned();
        let now = Local::now();
        let default_once = (now + ChronoDuration::hours(1))
            .format("%Y-%m-%d %H:%M")
            .to_string();

        if let Some(task) = existing {
            self.schedule_editor.enabled = task.enabled;
            self.schedule_editor.catch_up = task.catch_up;
            self.schedule_editor.name.update(cx, |i, cx| {
                i.set_value(task.name.clone(), window, cx);
            });
            self.schedule_editor.prompt.update(cx, |i, cx| {
                i.set_value(task.prompt.clone(), window, cx);
            });
            match &task.trigger {
                ScheduleTrigger::Once { at } => {
                    self.schedule_editor.trigger_kind = TriggerKind::Once;
                    self.schedule_editor.once_at.update(cx, |i, cx| {
                        i.set_value(format_local_display(at), window, cx);
                    });
                    self.schedule_editor.interval_minutes.update(cx, |i, cx| {
                        i.set_value("60", window, cx);
                    });
                    self.schedule_editor.time_hhmm.update(cx, |i, cx| {
                        i.set_value("09:00", window, cx);
                    });
                    self.schedule_editor.cron_expr.update(cx, |i, cx| {
                        i.set_value("0 9 * * 1-5", window, cx);
                    });
                }
                ScheduleTrigger::Interval { every_minutes } => {
                    self.schedule_editor.trigger_kind = TriggerKind::Interval;
                    self.schedule_editor.interval_minutes.update(cx, |i, cx| {
                        i.set_value(every_minutes.to_string(), window, cx);
                    });
                    self.schedule_editor.once_at.update(cx, |i, cx| {
                        i.set_value(default_once, window, cx);
                    });
                    self.schedule_editor.time_hhmm.update(cx, |i, cx| {
                        i.set_value("09:00", window, cx);
                    });
                    self.schedule_editor.cron_expr.update(cx, |i, cx| {
                        i.set_value("0 9 * * 1-5", window, cx);
                    });
                }
                ScheduleTrigger::Daily { hour, minute } => {
                    self.schedule_editor.trigger_kind = TriggerKind::Daily;
                    self.schedule_editor.time_hhmm.update(cx, |i, cx| {
                        i.set_value(format!("{hour:02}:{minute:02}"), window, cx);
                    });
                    self.schedule_editor.once_at.update(cx, |i, cx| {
                        i.set_value(default_once, window, cx);
                    });
                    self.schedule_editor.interval_minutes.update(cx, |i, cx| {
                        i.set_value("60", window, cx);
                    });
                    self.schedule_editor.cron_expr.update(cx, |i, cx| {
                        i.set_value("0 9 * * 1-5", window, cx);
                    });
                }
                ScheduleTrigger::Weekly { days, hour, minute } => {
                    self.schedule_editor.trigger_kind = TriggerKind::Weekly;
                    self.schedule_editor.weekdays = days.clone();
                    self.schedule_editor.time_hhmm.update(cx, |i, cx| {
                        i.set_value(format!("{hour:02}:{minute:02}"), window, cx);
                    });
                    self.schedule_editor.once_at.update(cx, |i, cx| {
                        i.set_value(default_once, window, cx);
                    });
                    self.schedule_editor.interval_minutes.update(cx, |i, cx| {
                        i.set_value("60", window, cx);
                    });
                    self.schedule_editor.cron_expr.update(cx, |i, cx| {
                        i.set_value("0 9 * * 1-5", window, cx);
                    });
                }
                ScheduleTrigger::Cron { expression } => {
                    self.schedule_editor.trigger_kind = TriggerKind::Cron;
                    self.schedule_editor.cron_expr.update(cx, |i, cx| {
                        i.set_value(expression.clone(), window, cx);
                    });
                    self.schedule_editor.once_at.update(cx, |i, cx| {
                        i.set_value(default_once, window, cx);
                    });
                    self.schedule_editor.interval_minutes.update(cx, |i, cx| {
                        i.set_value("60", window, cx);
                    });
                    self.schedule_editor.time_hhmm.update(cx, |i, cx| {
                        i.set_value("09:00", window, cx);
                    });
                }
            }
            match &task.target {
                ScheduleTarget::Agent {
                    workspace_id,
                    agent,
                    reuse_session,
                    model,
                } => {
                    self.schedule_editor.target_kind = TargetKind::Agent;
                    self.schedule_editor.workspace_id = workspace_id.clone();
                    self.schedule_editor.agent = *agent;
                    self.schedule_editor.reuse_session = *reuse_session;
                    self.schedule_editor.model.update(cx, |i, cx| {
                        i.set_value(model.clone().unwrap_or_default(), window, cx);
                    });
                }
                ScheduleTarget::Bot {
                    workspace_id,
                    bot_id,
                    reuse_session,
                } => {
                    self.schedule_editor.target_kind = TargetKind::Bot;
                    self.schedule_editor.workspace_id = workspace_id.clone();
                    self.schedule_editor.bot_id = Some(*bot_id);
                    self.schedule_editor.reuse_session = *reuse_session;
                    self.schedule_editor
                        .model
                        .update(cx, |i, cx| i.set_value("", window, cx));
                }
                ScheduleTarget::Session { session_id } => {
                    self.schedule_editor.target_kind = TargetKind::Session;
                    self.schedule_editor.session_id = Some(session_id.clone());
                    self.schedule_editor
                        .model
                        .update(cx, |i, cx| i.set_value("", window, cx));
                }
                ScheduleTarget::Group { group_id } => {
                    self.schedule_editor.target_kind = TargetKind::Group;
                    self.schedule_editor.group_id = Some(*group_id);
                    self.schedule_editor
                        .model
                        .update(cx, |i, cx| i.set_value("", window, cx));
                }
            }
        } else {
            let default_agent = std::iter::once(self.agent)
                .chain(Agent::ALL)
                .find(|agent| self.settings.provider_enabled(*agent))
                .unwrap_or(self.agent);
            let default_ws = self.default_schedule_workspace(None);
            let default_bot = self.view.library.global_bots.first().map(|b| b.id);
            let default_group = self
                .view
                .library
                .ordered_groups()
                .first()
                .map(|(_, _, g)| g.id);
            let default_session = self
                .view
                .library
                .sessions()
                .find(|s| !s.archived && !s.is_group_member())
                .map(|s| s.slug.clone());

            self.schedule_editor.enabled = true;
            self.schedule_editor.catch_up = false;
            self.schedule_editor.trigger_kind = TriggerKind::Daily;
            self.schedule_editor.weekdays = vec![1, 2, 3, 4, 5];
            self.schedule_editor.target_kind = TargetKind::Agent;
            self.schedule_editor.workspace_id = default_ws;
            self.schedule_editor.agent = default_agent;
            self.schedule_editor.bot_id = default_bot;
            self.schedule_editor.session_id = default_session;
            self.schedule_editor.group_id = default_group;
            self.schedule_editor.reuse_session = false;
            self.schedule_editor
                .name
                .update(cx, |i, cx| i.set_value("", window, cx));
            self.schedule_editor
                .once_at
                .update(cx, |i, cx| i.set_value(default_once, window, cx));
            self.schedule_editor
                .interval_minutes
                .update(cx, |i, cx| i.set_value("60", window, cx));
            self.schedule_editor
                .time_hhmm
                .update(cx, |i, cx| i.set_value("09:00", window, cx));
            self.schedule_editor
                .cron_expr
                .update(cx, |i, cx| i.set_value("0 9 * * 1-5", window, cx));
            self.schedule_editor
                .model
                .update(cx, |i, cx| i.set_value("", window, cx));
            self.schedule_editor
                .prompt
                .update(cx, |i, cx| i.set_value("", window, cx));
        }

        self.schedule_editor.name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn save_schedule_editor(
        &mut self,
        id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trigger = match self.schedule_editor.build_trigger(cx) {
            Ok(t) => t,
            Err(err) => {
                self.error = Some(format!("{err:#}"));
                cx.notify();
                return;
            }
        };
        let target = match self.schedule_editor.target_kind {
            TargetKind::Agent => {
                let model = self
                    .schedule_editor
                    .model
                    .read(cx)
                    .value()
                    .trim()
                    .to_owned();
                ScheduleTarget::Agent {
                    workspace_id: self.schedule_editor.workspace_id.clone(),
                    agent: self.schedule_editor.agent,
                    reuse_session: self.schedule_editor.reuse_session,
                    model: (!model.is_empty()).then_some(model),
                }
            }
            TargetKind::Bot => {
                let Some(bot_id) = self.schedule_editor.bot_id else {
                    self.error = Some("请选择要运行的 Bot".into());
                    cx.notify();
                    return;
                };
                ScheduleTarget::Bot {
                    workspace_id: self.schedule_editor.workspace_id.clone(),
                    bot_id,
                    reuse_session: self.schedule_editor.reuse_session,
                }
            }
            TargetKind::Session => {
                let Some(session_id) = self.schedule_editor.session_id.clone() else {
                    self.error = Some("请选择目标会话".into());
                    cx.notify();
                    return;
                };
                ScheduleTarget::Session { session_id }
            }
            TargetKind::Group => {
                let Some(group_id) = self.schedule_editor.group_id else {
                    self.error = Some("请选择目标群聊".into());
                    cx.notify();
                    return;
                };
                ScheduleTarget::Group { group_id }
            }
        };
        if let Err(err) = self.validate_schedule_target(&target, None) {
            self.error = Some(format!("{err:#}"));
            cx.notify();
            return;
        }
        let draft = ScheduleDraft {
            id,
            name: self.schedule_editor.name.read(cx).value().to_string(),
            enabled: self.schedule_editor.enabled,
            trigger,
            target,
            prompt: self.schedule_editor.prompt.read(cx).value().to_string(),
            catch_up: self.schedule_editor.catch_up,
        };
        match self.schedules.store.upsert(draft, Local::now()) {
            Ok(saved) => {
                self.schedule_view.selected = Some(saved.id);
                self.save_schedules(cx);
                let action_msg = if id.is_some() {
                    format!("已更新定时任务「{}」", saved.name)
                } else {
                    format!("已创建定时任务「{}」", saved.name)
                };
                self.close_form(window, cx);
                self.push_notice(notices::NoticeLevel::Success, action_msg, cx);
                cx.notify();
            }
            Err(err) => {
                self.error = Some(format!("{err:#}"));
                cx.notify();
            }
        }
    }

    pub(super) fn delete_schedule_confirmed(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.schedules.store.delete(id) {
            Ok(removed) => {
                if self.schedule_view.selected == Some(id) {
                    self.schedule_view.selected = None;
                }
                self.save_schedules(cx);
                self.close_form(window, cx);
                self.push_notice(
                    notices::NoticeLevel::Success,
                    format!("已删除定时任务「{}」", removed.name),
                    cx,
                );
                cx.notify();
            }
            Err(err) => {
                self.error = Some(format!("{err:#}"));
                cx.notify();
            }
        }
    }

    fn toggle_schedule_enabled(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some(current) = self.schedules.store.get(id).map(|t| t.enabled) else {
            return;
        };
        match self.schedules.store.set_enabled(id, !current, Local::now()) {
            Ok(saved) => {
                self.save_schedules(cx);
                let verb = if saved.enabled {
                    "已启用"
                } else {
                    "已暂停"
                };
                self.push_notice(
                    notices::NoticeLevel::Info,
                    format!("{verb}定时任务「{}」", saved.name),
                    cx,
                );
                cx.notify();
            }
            Err(err) => {
                self.push_notice(notices::NoticeLevel::Error, format!("{err:#}"), cx);
            }
        }
    }

    fn open_schedule_session(&mut self, slug: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, _, session)) = self.view.library.session_workspace(&slug) else {
            self.push_notice(notices::NoticeLevel::Warning, "该会话已不存在", cx);
            return;
        };
        if let Some(schedule_id) = session.schedule_id {
            self.expanded_schedules.insert(schedule_id);
            self.schedule_view.selected = Some(schedule_id);
        }
        self.open_notification_session(slug, window, cx);
    }

    fn open_schedule_group(&mut self, group_id: Uuid, cx: &mut Context<Self>) {
        if self.view.library.group(group_id).is_none() {
            self.push_notice(notices::NoticeLevel::Warning, "该群聊已不存在", cx);
            return;
        }
        self.form = None;
        self.form_backdrop = None;
        self.run(Command::SelectGroup(Some(group_id)), cx);
    }

    pub(super) fn schedule_sessions(
        &self,
        task: &ScheduledTask,
    ) -> Vec<(&Conversation, SessionStatus, Option<&str>)> {
        let mut legacy_slugs: HashSet<&str> = HashSet::new();
        if let Some(last) = task.last_session_id.as_deref() {
            legacy_slugs.insert(last);
        }
        for run in &task.runs {
            if let Some(slug) = run.session_id.as_deref() {
                legacy_slugs.insert(slug);
            }
        }

        struct Entry<'a> {
            project_idx: usize,
            session_idx: usize,
            activity: Option<chrono::DateTime<Local>>,
            session: &'a Conversation,
            status: SessionStatus,
            workspace: Option<&'a str>,
        }
        let mut collected = Vec::new();
        for (project_idx, project) in self.view.library.projects.iter().enumerate() {
            for workspace in &project.workspaces {
                let ws_label = (!project.scratch).then_some(workspace.name.as_str());
                for (session_idx, session) in workspace.sessions.iter().enumerate() {
                    if session.archived || session.is_group_member() {
                        continue;
                    }
                    let belongs = session.schedule_id == Some(task.id)
                        || (session.schedule_id.is_none()
                            && legacy_slugs.contains(session.slug.as_str()));
                    if !belongs {
                        continue;
                    }
                    let status = self.chats.session_status(session);
                    let activity = self
                        .chats
                        .unread_at(&session.slug)
                        .or_else(|| self.chats.last_activity_at(&session.slug));
                    collected.push(Entry {
                        project_idx,
                        session_idx,
                        activity,
                        session,
                        status,
                        workspace: ws_label,
                    });
                }
            }
        }
        collected.sort_by(|a, b| {
            b.activity
                .cmp(&a.activity)
                .then_with(|| b.session_idx.cmp(&a.session_idx))
                .then_with(|| a.project_idx.cmp(&b.project_idx))
        });
        collected
            .into_iter()
            .map(|e| (e.session, e.status, e.workspace))
            .collect()
    }

    pub(super) fn schedule_task_for_session(
        &self,
        session: &Conversation,
    ) -> Option<&ScheduledTask> {
        session
            .schedule_id
            .and_then(|id| self.schedules.store.get(id))
    }

    // ─── Left Sidebar Schedules Section ──────────────────────────────────────

    pub(super) fn sidebar_schedules(
        &self,
        query: &str,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let tasks = self.schedules.store.tasks();
        let searching = !query.trim().is_empty();
        let query_lower = query.trim().to_lowercase();
        let active_slug = if self.form.as_ref().is_some_and(|f| !f.is_modal()) {
            None
        } else {
            self.view.library.session().map(|s| s.slug.as_str())
        };
        let selected_detail_id = matches!(
            self.form,
            Some(Form::Schedules | Form::ScheduleEditor(_) | Form::DeleteSchedule(_))
        )
        .then(|| {
            self.schedule_view
                .selected
                .or_else(|| tasks.first().map(|t| t.id))
        })
        .flatten();
        let busy = self.is_processing();

        let mut cards = Vec::new();
        for task in tasks {
            let sessions = self.schedule_sessions(task);
            let task_matches = query_lower.is_empty()
                || task.name.to_lowercase().contains(&query_lower)
                || task.prompt.to_lowercase().contains(&query_lower)
                || task.trigger.summary().to_lowercase().contains(&query_lower)
                || self
                    .schedule_target_label(&task.target)
                    .to_lowercase()
                    .contains(&query_lower);
            let session_matches = sessions
                .iter()
                .any(|(s, _, _)| s.name.to_lowercase().contains(&query_lower));
            if searching && !task_matches && !session_matches {
                continue;
            }
            cards.push(self.sidebar_schedule_card(
                task,
                &sessions,
                active_slug,
                selected_detail_id == Some(task.id),
                searching && session_matches,
                busy,
                surfaces,
                window,
                cx,
            ));
        }

        if searching && cards.is_empty() {
            return None;
        }

        let theme = cx.theme();
        let header = row()
            .group("sidebar-section-schedules")
            .flex_shrink_0()
            .h(px(30.))
            .justify_between()
            .pl_2()
            .pr(px(7.))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(surfaces.sub)
                    .child("定时任务"),
            )
            .child(
                row()
                    .items_center()
                    .gap_0p5()
                    .flex_shrink_0()
                    .opacity(0.6)
                    .group_hover("sidebar-section-schedules", |s| s.opacity(1.))
                    .child(
                        Button::new("sidebar-new-schedule")
                            .ghost()
                            .small()
                            .size(px(24.))
                            .px_0()
                            .rounded(px(7.))
                            .cursor_pointer()
                            .tooltip("新建定时任务")
                            .accessibility_label("新建定时任务")
                            .child(
                                Icon::new(Asset::Plus)
                                    .with_size(px(14.))
                                    .text_color(surfaces.soft),
                            )
                            .on_click(cx.listener(|s, _, w, cx| {
                                if matches!(s.form, Some(Form::Schedules)) {
                                    s.form_backdrop = Some(Form::Schedules);
                                }
                                s.click(Click::Form(Form::ScheduleEditor(None)), w, cx);
                            })),
                    ),
            );

        let body = if cards.is_empty() {
            col().child(
                row()
                    .id("sidebar-empty-schedule-cta")
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded(px(12.))
                    .bg(surfaces.card.opacity(0.65))
                    .border_1()
                    .border_color(surfaces.line)
                    .cursor_pointer()
                    .hover(|s| {
                        s.border_color(theme.ring.opacity(0.55))
                            .bg(surfaces.over.opacity(0.6))
                    })
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.click(Click::Form(Form::ScheduleEditor(None)), w, cx);
                    }))
                    .child(
                        row()
                            .size(px(28.))
                            .rounded(px(8.))
                            .flex_shrink_0()
                            .justify_center()
                            .bg(theme.primary.opacity(0.11))
                            .child(
                                Icon::new(Asset::Clock)
                                    .with_size(px(14.))
                                    .text_color(theme.primary),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child("创建定时任务"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(surfaces.sub)
                                    .truncate()
                                    .child("默认独立运行，可按需绑定工作区"),
                            ),
                    )
                    .child(
                        Icon::new(Asset::Plus)
                            .with_size(px(13.))
                            .text_color(surfaces.sub),
                    ),
            )
        } else {
            col().gap_1p5().children(cards)
        };

        Some(col().min_w_0().gap_1().child(header).child(body))
    }

    #[allow(clippy::too_many_arguments)]
    fn sidebar_schedule_card(
        &self,
        task: &ScheduledTask,
        sessions: &[(&Conversation, SessionStatus, Option<&str>)],
        active_slug: Option<&str>,
        detail_selected: bool,
        force_expand: bool,
        busy: bool,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let primary = cx.theme().primary;
        let danger = cx.theme().danger;
        let warning = cx.theme().warning;
        let ring = cx.theme().ring;
        let foreground = cx.theme().foreground;
        let id = task.id;
        let key = uuid_key(id);
        let session_active = active_slug
            .is_some_and(|slug| sessions.iter().any(|(session, _, _)| session.slug == slug));
        let is_active = detail_selected || session_active;

        let highlight_status = sessions
            .iter()
            .map(|(_, status, _)| *status)
            .find(|s| {
                matches!(
                    s,
                    SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed
                )
            })
            .or_else(|| {
                sessions
                    .iter()
                    .map(|(_, status, _)| *status)
                    .find(|s| matches!(s, SessionStatus::Running | SessionStatus::Queued))
            })
            .or_else(|| {
                sessions
                    .iter()
                    .map(|(_, status, _)| *status)
                    .find(|s| *s == SessionStatus::Unread)
            });

        let badge_dot_color = if task.last_failed() {
            Some(danger)
        } else {
            match highlight_status {
                Some(SessionStatus::Failed) => Some(danger),
                Some(SessionStatus::Approval | SessionStatus::Question) => Some(warning),
                Some(SessionStatus::Running | SessionStatus::Queued) => Some(primary),
                Some(SessionStatus::Unread) => Some(surfaces.positive),
                _ if task.enabled => Some(surfaces.positive.opacity(0.8)),
                _ => None,
            }
        };

        let (subtitle_text, subtitle_color) = if task.last_failed() {
            ("上次触发失败".to_owned(), danger)
        } else {
            match highlight_status {
                Some(SessionStatus::Approval) => ("待审批".to_owned(), warning),
                Some(SessionStatus::Question) => ("等待回答".to_owned(), warning),
                Some(SessionStatus::Failed) => ("回复异常".to_owned(), danger),
                Some(SessionStatus::Running) => ("运行中…".to_owned(), primary),
                Some(SessionStatus::Queued) => ("排队中".to_owned(), primary),
                Some(SessionStatus::Unread) => ("有新结果".to_owned(), surfaces.positive_badge_fg),
                _ if !task.enabled => ("已暂停".to_owned(), surfaces.soft),
                _ => (task.trigger.summary(), surfaces.sub),
            }
        };

        let card_bg = if is_active {
            surfaces.tint
        } else {
            surfaces.card
        };
        let card_border = if is_active {
            surfaces.accent_edge
        } else {
            surfaces.line
        };

        let avatar = div()
            .relative()
            .size(px(30.))
            .flex_shrink_0()
            .rounded(px(9.))
            .bg(if !task.enabled {
                surfaces.inset
            } else if is_active {
                primary.opacity(0.16)
            } else {
                primary.opacity(0.09)
            })
            .border_1()
            .border_color(if !task.enabled {
                surfaces.line
            } else if is_active {
                primary.opacity(0.32)
            } else {
                primary.opacity(0.18)
            })
            .flex()
            .items_center()
            .justify_center()
            .child(
                Icon::new(Asset::Clock)
                    .with_size(px(15.))
                    .text_color(if task.enabled { primary } else { surfaces.soft }),
            )
            .when_some(badge_dot_color, |d, color| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(-2.))
                        .right(px(-2.))
                        .size(px(9.))
                        .rounded_full()
                        .bg(color)
                        .border(px(1.5))
                        .border_color(card_bg),
                )
            });

        let name_weight = if is_active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        };
        let fg = if task.enabled {
            foreground
        } else {
            surfaces.sub
        };
        let name_label = truncated_label(
            ("sidebar-schedule-name", key),
            task.name.clone(),
            window.rem_size() * 0.875,
            name_weight,
            window,
            cx,
        )
        .text_sm()
        .font_weight(name_weight)
        .text_color(fg);

        let main_click = row()
            .id(("sidebar-schedule-row", key))
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_1()
            .py_0p5()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|s| s.bg(surfaces.over.opacity(0.65)))
            .on_click(cx.listener(move |s, _, w, cx| {
                s.schedule_view.selected = Some(id);
                s.form_backdrop = None;
                s.click(Click::Form(Form::Schedules), w, cx);
            }))
            .child(avatar)
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(name_label)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(subtitle_color)
                            .truncate()
                            .child(subtitle_text),
                    ),
            );

        let has_sessions = !sessions.is_empty();
        let expanded = force_expand
            || (has_sessions && (self.expanded_schedules.contains(&id) || session_active));
        let task_name = task.name.clone();
        let task_enabled = task.enabled;
        let weak = cx.weak_entity();

        let actions = row()
            .items_center()
            .gap_0p5()
            .flex_shrink_0()
            .child(
                Button::new(("sidebar-schedule-run", key))
                    .ghost()
                    .size(px(24.))
                    .px_0()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .tooltip("立即执行一次")
                    .accessibility_label(format!("立即执行「{task_name}」"))
                    .child(
                        Icon::new(Asset::Play)
                            .with_size(px(12.))
                            .text_color(surfaces.soft),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        cx.stop_propagation();
                        if let Err(err) = s.trigger_schedule_now(id, w, cx) {
                            s.push_notice(notices::NoticeLevel::Error, format!("{err:#}"), cx);
                        }
                    })),
            )
            .when(has_sessions, |r| {
                r.child(
                    Button::new(("sidebar-schedule-expand", key))
                        .ghost()
                        .size(px(24.))
                        .px_0()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .tooltip(if expanded {
                            "收起触发会话"
                        } else {
                            "展开触发会话"
                        })
                        .accessibility_label(format!(
                            "{}「{task_name}」的触发会话（{}）",
                            if expanded { "收起" } else { "展开" },
                            sessions.len()
                        ))
                        .child(
                            Icon::new(if expanded {
                                Asset::ChevronDown
                            } else {
                                Asset::ChevronRight
                            })
                            .with_size(px(13.))
                            .text_color(surfaces.soft),
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            if !s.expanded_schedules.remove(&id) {
                                s.expanded_schedules.insert(id);
                            }
                            cx.notify();
                        })),
                )
            });

        let mut card = col()
            .min_w_0()
            .rounded(px(12.))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .p_1p5()
            .gap_1()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                    cx.stop_propagation();
                    let weak = weak.clone();
                    s.show_menu_at(e.position, w, cx, move |menu| {
                        let w1 = weak.clone();
                        let w2 = weak.clone();
                        let w3 = weak.clone();
                        let w4 = weak.clone();
                        menu.item(PopupMenuItem::new("立即执行").on_click(move |_, w, cx| {
                            let _ = w1.update(cx, |s, cx| {
                                if let Err(err) = s.trigger_schedule_now(id, w, cx) {
                                    s.push_notice(
                                        notices::NoticeLevel::Error,
                                        format!("{err:#}"),
                                        cx,
                                    );
                                }
                            });
                        }))
                        .item(
                            PopupMenuItem::new(if task_enabled { "暂停" } else { "启用" })
                                .on_click(move |_, _, cx| {
                                    let _ = w2.update(cx, |s, cx| {
                                        s.toggle_schedule_enabled(id, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("编辑定时任务").on_click(move |_, w, cx| {
                                let _ = w3.update(cx, |s, cx| {
                                    if matches!(s.form, Some(Form::Schedules)) {
                                        s.form_backdrop = Some(Form::Schedules);
                                    }
                                    s.click(Click::Form(Form::ScheduleEditor(Some(id))), w, cx);
                                });
                            }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new("删除定时任务").on_click(move |_, w, cx| {
                                let _ = w4.update(cx, |s, cx| {
                                    if matches!(s.form, Some(Form::Schedules)) {
                                        s.form_backdrop = Some(Form::Schedules);
                                    }
                                    s.click(Click::Form(Form::DeleteSchedule(id)), w, cx);
                                });
                            }),
                        )
                    });
                }),
            )
            .child(
                row()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .child(main_click)
                    .child(actions),
            );

        if expanded && has_sessions {
            let mut list = col()
                .min_w_0()
                .gap(px(2.))
                .pl_2()
                .pt_1()
                .border_t_1()
                .border_color(surfaces.line.opacity(0.7));
            for (idx, (session, status, ws_label)) in sessions.iter().enumerate() {
                let slug = session.slug.clone();
                let slug_click = slug.clone();
                let slug_menu = slug.clone();
                let session_name = session.name.clone();
                let active = active_slug == Some(session.slug.as_str());
                let icon_el: AnyElement = match status {
                    SessionStatus::Running | SessionStatus::Connecting => Spinner::new()
                        .icon(Icon::new(Asset::LoaderCircle))
                        .with_size(px(13.))
                        .color(ring)
                        .into_any_element(),
                    SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
                        Icon::new(Asset::CircleAlert)
                            .with_size(px(13.))
                            .text_color(surfaces.warning)
                            .into_any_element()
                    }
                    SessionStatus::Unread => Icon::new(Asset::CircleCheck)
                        .with_size(px(13.))
                        .text_color(surfaces.positive_badge_fg)
                        .into_any_element(),
                    SessionStatus::Queued => Icon::new(Asset::Clock)
                        .with_size(px(13.))
                        .text_color(surfaces.soft)
                        .into_any_element(),
                    SessionStatus::Ready => Icon::new(Asset::CircleCheck)
                        .with_size(px(13.))
                        .text_color(surfaces.soft)
                        .into_any_element(),
                    SessionStatus::Offline => Icon::new(Asset::CircleDashed)
                        .with_size(px(13.))
                        .text_color(surfaces.soft)
                        .into_any_element(),
                };
                let weak_item = cx.weak_entity();
                list = list.child(
                    row()
                        .id(SharedString::from(format!(
                            "sidebar-schedule-session-{id}-{idx}"
                        )))
                        .h(px(30.))
                        .px_2()
                        .gap_1p5()
                        .items_center()
                        .rounded(px(8.))
                        .cursor_pointer()
                        .when(active, |r| {
                            r.bg(surfaces.over)
                                .border_1()
                                .border_color(surfaces.accent_edge)
                        })
                        .when(!active, |r| r.hover(|s| s.bg(surfaces.over.opacity(0.65))))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.open_schedule_session(slug_click.clone(), w, cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                                cx.stop_propagation();
                                if busy {
                                    return;
                                }
                                let weak = weak_item.clone();
                                let slug = slug_menu.clone();
                                let name = session_name.clone();
                                s.show_menu_at(e.position, w, cx, move |menu| {
                                    let w1 = weak.clone();
                                    let w2 = weak.clone();
                                    let s1 = slug.clone();
                                    let s2 = slug.clone();
                                    let s3 = slug.clone();
                                    menu.item(PopupMenuItem::new("复制会话 ID").on_click(
                                        move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                s1.clone(),
                                            ));
                                        },
                                    ))
                                    .item(PopupMenuItem::new("归档会话").on_click(
                                        move |_, _, cx| {
                                            let _ = w1.update(cx, |s, cx| {
                                                s.run(Command::Archive(s2.clone(), true), cx);
                                            });
                                        },
                                    ))
                                    .separator()
                                    .item(
                                        PopupMenuItem::new("删除会话").on_click(move |_, w, cx| {
                                            let _ = w2.update(cx, |s, cx| {
                                                s.click(
                                                    Click::Form(Form::Delete(
                                                        s3.clone(),
                                                        name.clone(),
                                                    )),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                    )
                                });
                            }),
                        )
                        .child(div().flex_shrink_0().child(icon_el))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if active { foreground } else { surfaces.sub })
                                .truncate()
                                .child(session.name.clone()),
                        )
                        .when_some(*ws_label, |r, ws| {
                            r.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(surfaces.inset)
                                    .text_xs()
                                    .text_color(surfaces.soft)
                                    .child(ws.to_owned()),
                            )
                        }),
                );
            }
            card = card.child(list);
        }

        card
    }

    // ─── Inline Single-Pane Schedule Detail View ─────────────────────────────

    pub(super) fn schedules_view(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let now = Local::now();
        let tasks = self.schedules.store.tasks();

        if tasks.is_empty() {
            return col()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.schedules_empty_state(&surfaces, cx));
        }

        let selected_task = self
            .schedule_view
            .selected
            .and_then(|id| tasks.iter().find(|t| t.id == id))
            .unwrap_or(&tasks[0]);

        self.schedule_detail_pane(selected_task, now, &surfaces, window, cx)
    }

    fn schedules_empty_state(&self, surfaces: &Surfaces, cx: &mut Context<Self>) -> Div {
        col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .py_12()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(52.))
                    .rounded(px(14.))
                    .bg(surfaces.inset)
                    .border_1()
                    .border_color(surfaces.line)
                    .child(
                        Icon::new(Asset::Clock)
                            .with_size(px(24.))
                            .text_color(surfaces.soft),
                    ),
            )
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child("还没有定时任务"),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_center()
                    .text_sm()
                    .text_color(surfaces.sub)
                    .child("默认独立运行、不占用项目工作区标签栏；需要操作仓库时也可按需绑定工作区。支持一次性、固定间隔、每天、每周和 Cron。"),
            )
            .child(
                Button::new("schedule-empty-create")
                    .primary()
                    .h(px(34.))
                    .mt_1()
                    .icon(Icon::new(Asset::Plus).with_size(px(14.)))
                    .label("新建第一个定时任务")
                    .cursor_pointer()
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.form_backdrop = Some(Form::Schedules);
                        s.click(Click::Form(Form::ScheduleEditor(None)), w, cx);
                    })),
            )
    }

    fn schedule_detail_pane(
        &self,
        task: &ScheduledTask,
        now: chrono::DateTime<Local>,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = task.id;
        let key = uuid_key(id);
        let next_display = match (task.enabled, task.next_run_at.as_deref()) {
            (false, _) => "已暂停".to_owned(),
            (true, Some(next)) => {
                format!(
                    "{}（{}）",
                    format_local_display(next),
                    format_relative_next(next, now)
                )
            }
            (true, None) => "无后续计划".to_owned(),
        };
        let last_display = task
            .last_run_at
            .as_deref()
            .map(format_local_display)
            .unwrap_or_else(|| "尚未执行".into());
        let (workspace_binding, reuse_label) = match &task.target {
            ScheduleTarget::Agent {
                workspace_id,
                reuse_session,
                ..
            }
            | ScheduleTarget::Bot {
                workspace_id,
                reuse_session,
                ..
            } => (
                if workspace_id == "scratch" {
                    "不绑定工作区（独立运行）".into()
                } else {
                    self.workspace_display_label(workspace_id)
                },
                Some(if *reuse_session {
                    "复用固定会话"
                } else {
                    "每次新建独立会话"
                }),
            ),
            ScheduleTarget::Session { .. } => ("跟随目标会话所在工作区".into(), None),
            ScheduleTarget::Group { .. } => ("跟随目标群聊所在工作区".into(), None),
        };

        let header = row()
            .items_start()
            .justify_between()
            .gap_3()
            .pb_3()
            .border_b_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .items_center()
                    .gap_2p5()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(36.))
                            .flex_shrink_0()
                            .rounded(px(10.))
                            .bg(surfaces.tint)
                            .border_1()
                            .border_color(surfaces.accent_edge)
                            .child(
                                Icon::new(Asset::Clock)
                                    .with_size(px(18.))
                                    .text_color(cx.theme().ring),
                            ),
                    )
                    .child(
                        col()
                            .gap_0p5()
                            .min_w_0()
                            .flex_1()
                            .child(
                                row()
                                    .items_center()
                                    .gap_2()
                                    .child(truncated_label(
                                        ("schedule-detail-name", key),
                                        task.name.clone(),
                                        px(16.),
                                        FontWeight::SEMIBOLD,
                                        window,
                                        cx,
                                    ))
                                    .child(
                                        div()
                                            .px_2()
                                            .py(px(2.))
                                            .rounded_full()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .bg(if task.enabled {
                                                surfaces.positive.opacity(0.14)
                                            } else {
                                                surfaces.inset
                                            })
                                            .text_color(if task.enabled {
                                                surfaces.positive_badge_fg
                                            } else {
                                                surfaces.sub
                                            })
                                            .child(if task.enabled {
                                                "已启用"
                                            } else {
                                                "已暂停"
                                            }),
                                    ),
                            )
                            .child(hint(self.schedule_target_label(&task.target), cx)),
                    ),
            )
            .child(
                row()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .child(
                        Button::new(("schedule-detail-run", key))
                            .primary()
                            .small()
                            .icon(Icon::new(Asset::Play).with_size(px(13.)))
                            .label("立即执行")
                            .cursor_pointer()
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if let Err(err) = s.trigger_schedule_now(id, w, cx) {
                                    s.push_notice(
                                        notices::NoticeLevel::Error,
                                        format!("{err:#}"),
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        Button::new(("schedule-detail-toggle", key))
                            .small()
                            .label(if task.enabled { "暂停" } else { "启用" })
                            .cursor_pointer()
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.toggle_schedule_enabled(id, cx);
                            })),
                    )
                    .child(
                        Button::new(("schedule-detail-edit", key))
                            .small()
                            .icon(Icon::new(Asset::Pencil).with_size(px(13.)))
                            .label("编辑")
                            .cursor_pointer()
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.form_backdrop = Some(Form::Schedules);
                                s.click(Click::Form(Form::ScheduleEditor(Some(id))), w, cx);
                            })),
                    )
                    .child(
                        Button::new(("schedule-detail-delete", key))
                            .ghost()
                            .small()
                            .tooltip("删除定时任务")
                            .accessibility_label(format!("删除「{}」", task.name))
                            .cursor_pointer()
                            .child(
                                Icon::new(Asset::Trash)
                                    .with_size(px(14.))
                                    .text_color(cx.theme().danger),
                            )
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.form_backdrop = Some(Form::Schedules);
                                s.click(Click::Form(Form::DeleteSchedule(id)), w, cx);
                            })),
                    ),
            );

        let meta_row = |label: &'static str, value: String| {
            row()
                .items_center()
                .justify_between()
                .gap_3()
                .py_1()
                .child(div().text_xs().text_color(surfaces.sub).child(label))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(value),
                )
        };

        let config_card = col()
            .gap_1()
            .p_3()
            .rounded(px(12.))
            .bg(surfaces.inset)
            .border_1()
            .border_color(surfaces.line)
            .child(meta_row("触发规则", task.trigger.summary()))
            .child(meta_row("下次执行", next_display))
            .child(meta_row("上次执行", last_display))
            .child(meta_row("运行工作区", workspace_binding))
            .when_some(reuse_label, |c, label| {
                c.child(meta_row("会话策略", label.into()))
            })
            .child(meta_row(
                "错过补跑",
                if task.catch_up {
                    "开启（错过后下次打开补跑一次）".into()
                } else {
                    "关闭（跳过过期计划）".into()
                },
            ));

        let prompt_body = if task.prompt.trim().is_empty() {
            "（留空，执行时沿用 Bot 默认提示词）".to_owned()
        } else {
            task.prompt.clone()
        };
        let prompt_card = col()
            .gap_1p5()
            .p_3()
            .rounded(px(12.))
            .bg(surfaces.card)
            .border_1()
            .border_color(surfaces.line)
            .child(hint("任务提示词", cx))
            .child(
                div()
                    .text_sm()
                    .text_color(if task.prompt.trim().is_empty() {
                        surfaces.soft
                    } else {
                        cx.theme().foreground
                    })
                    .child(prompt_body),
            );

        let runs_section =
            col()
                .gap_2()
                .child(
                    row()
                        .items_center()
                        .justify_between()
                        .child(hint("最近执行记录", cx))
                        .child(
                            div()
                                .text_xs()
                                .text_color(surfaces.soft)
                                .child(format!("共保留 {} 条", task.runs.len())),
                        ),
                )
                .child(if task.runs.is_empty() {
                    div()
                        .p_4()
                        .rounded(px(12.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .text_xs()
                        .text_color(surfaces.soft)
                        .child("暂无执行记录。可点击右上角「立即执行」测试此任务。")
                } else {
                    col().gap_2().children(task.runs.iter().map(|run| {
                        let (icon, color) = match run.status {
                            RunStatus::Launched => (Asset::CircleCheck, surfaces.positive_badge_fg),
                            RunStatus::Skipped => (Asset::CircleDashed, surfaces.sub),
                            RunStatus::Failed => (Asset::CircleAlert, cx.theme().danger),
                        };
                        let session_target = run.session_id.clone();
                        let group_target = run.group_id;
                        let run_key = uuid_key(run.id);
                        row()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .p_2p5()
                            .rounded(px(10.))
                            .bg(surfaces.card)
                            .border_1()
                            .border_color(surfaces.line)
                            .child(
                                row()
                                    .items_start()
                                    .gap_2()
                                    .min_w_0()
                                    .flex_1()
                                    .child(div().pt(px(2.)).flex_shrink_0().child(
                                        Icon::new(icon).with_size(px(14.)).text_color(color),
                                    ))
                                    .child(
                                        col()
                                            .gap_0p5()
                                            .min_w_0()
                                            .flex_1()
                                            .child(
                                                row()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(color)
                                                            .child(run.status.label()),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(surfaces.soft)
                                                            .child(run.source.label()),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(surfaces.soft)
                                                            .child(format_local_display(
                                                                &run.started_at,
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(cx.theme().foreground)
                                                    .child(run.detail.clone()),
                                            ),
                                    ),
                            )
                            .when_some(session_target, |r, slug| {
                                r.child(
                                    Button::new(("schedule-run-open-session", run_key))
                                        .ghost()
                                        .small()
                                        .icon(Icon::new(Asset::ArrowUpRight).with_size(px(13.)))
                                        .label("查看会话")
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.open_schedule_session(slug.clone(), w, cx);
                                        })),
                                )
                            })
                            .when(run.session_id.is_none(), |r| {
                                r.when_some(group_target, |r, gid| {
                                    r.child(
                                        Button::new(("schedule-run-open-group", run_key))
                                            .ghost()
                                            .small()
                                            .icon(Icon::new(Asset::ArrowUpRight).with_size(px(13.)))
                                            .label("打开群聊")
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                s.open_schedule_group(gid, cx);
                                            })),
                                    )
                                })
                            })
                    }))
                });

        col().flex_1().min_h_0().w_full().child(header).child(
            scroll_edges::VerticalScroll::new(
                col()
                    .id(("schedule-detail-scroll", key))
                    .gap_3()
                    .pt_3()
                    .pb_6()
                    .child(config_card)
                    .child(prompt_card)
                    .child(runs_section),
            )
            .flex_1()
            .scrollbar(),
        )
    }

    // ─── Modal Schedule Editor Form ──────────────────────────────────────────

    pub(super) fn schedule_editor_form(
        &self,
        editing: Option<Uuid>,
        cx: &mut Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let editor = &self.schedule_editor;

        let trigger_preview = match editor.build_trigger(cx) {
            Ok(trigger) => match trigger.next_after(Local::now()) {
                Ok(Some(dt)) => (
                    true,
                    format!(
                        "下次执行：{}（{}）",
                        dt.format("%Y-%m-%d %H:%M"),
                        format_relative_next(&dt.to_rfc3339(), Local::now())
                    ),
                ),
                Ok(None) => (false, "触发时间已早于当前时间，请调整为未来时间".into()),
                Err(err) => (false, format!("{err:#}")),
            },
            Err(err) => (false, format!("{err:#}")),
        };

        let trigger_tabs = segment_group(cx).self_start().flex_wrap().children(
            TriggerKind::ALL.into_iter().enumerate().map(|(idx, kind)| {
                let active = editor.trigger_kind == kind;
                segment_pill_item(
                    ("schedule-trigger-kind", idx),
                    kind.label(),
                    None,
                    active,
                    false,
                    format!("触发计划 · {}", kind.label()),
                    cx,
                )
                .when(!active, |d| {
                    d.on_click(cx.listener(move |s, _, _, cx| {
                        s.schedule_editor.trigger_kind = kind;
                        cx.notify();
                    }))
                })
            }),
        );

        let trigger_controls = match editor.trigger_kind {
            TriggerKind::Once => {
                let presets = [
                    ("10 分钟后", ChronoDuration::minutes(10)),
                    ("1 小时后", ChronoDuration::hours(1)),
                    ("明天 09:00", ChronoDuration::zero()),
                ];
                col()
                    .gap_2()
                    .child(
                        Input::new(&editor.once_at)
                            .h(px(ACTION_HEIGHT))
                            .aria_label("一次性触发时间"),
                    )
                    .child(
                        row()
                            .gap_1p5()
                            .flex_wrap()
                            .children(presets.into_iter().enumerate().map(
                                |(idx, (label, delta))| {
                                    Button::new(("schedule-once-preset", idx))
                                        .small()
                                        .label(label)
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            let now = Local::now();
                                            let text = if delta.is_zero() {
                                                let tomorrow = now
                                                    .date_naive()
                                                    .succ_opt()
                                                    .unwrap_or(now.date_naive());
                                                format!("{} 09:00", tomorrow.format("%Y-%m-%d"))
                                            } else {
                                                (now + delta).format("%Y-%m-%d %H:%M").to_string()
                                            };
                                            s.schedule_editor
                                                .once_at
                                                .update(cx, |i, cx| i.set_value(text, w, cx));
                                        }))
                                },
                            )),
                    )
            }
            TriggerKind::Interval => {
                let presets = [
                    ("15 分钟", "15"),
                    ("30 分钟", "30"),
                    ("1 小时", "60"),
                    ("6 小时", "360"),
                ];
                col()
                    .gap_2()
                    .child(
                        Input::new(&editor.interval_minutes)
                            .h(px(ACTION_HEIGHT))
                            .aria_label("固定间隔分钟数"),
                    )
                    .child(row().gap_1p5().flex_wrap().children(
                        presets.into_iter().enumerate().map(|(idx, (label, val))| {
                            Button::new(("schedule-interval-preset", idx))
                                .small()
                                .label(label)
                                .cursor_pointer()
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.schedule_editor
                                        .interval_minutes
                                        .update(cx, |i, cx| i.set_value(val, w, cx));
                                }))
                        }),
                    ))
            }
            TriggerKind::Daily => {
                let presets = [
                    ("09:00", "09:00"),
                    ("12:00", "12:00"),
                    ("18:00", "18:00"),
                    ("22:00", "22:00"),
                ];
                col()
                    .gap_2()
                    .child(
                        Input::new(&editor.time_hhmm)
                            .h(px(ACTION_HEIGHT))
                            .aria_label("每天触发时间"),
                    )
                    .child(row().gap_1p5().flex_wrap().children(
                        presets.into_iter().enumerate().map(|(idx, (label, val))| {
                            Button::new(("schedule-daily-preset", idx))
                                .small()
                                .label(label)
                                .cursor_pointer()
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.schedule_editor
                                        .time_hhmm
                                        .update(cx, |i, cx| i.set_value(val, w, cx));
                                }))
                        }),
                    ))
            }
            TriggerKind::Weekly => {
                let days = [
                    (1u8, "周一"),
                    (2, "周二"),
                    (3, "周三"),
                    (4, "周四"),
                    (5, "周五"),
                    (6, "周六"),
                    (7, "周日"),
                ];
                col()
                    .gap_2()
                    .child(segment_group(cx).self_start().flex_wrap().children(
                        days.into_iter().map(|(day, label)| {
                            let active = editor.weekdays.contains(&day);
                            segment_pill_item(
                                ("schedule-weekday", usize::from(day)),
                                label,
                                None,
                                active,
                                false,
                                format!("每周触发 · {label}"),
                                cx,
                            )
                            .cursor_pointer()
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    if let Some(pos) =
                                        s.schedule_editor.weekdays.iter().position(|d| *d == day)
                                    {
                                        s.schedule_editor.weekdays.remove(pos);
                                    } else {
                                        s.schedule_editor.weekdays.push(day);
                                        s.schedule_editor.weekdays.sort_unstable();
                                    }
                                    cx.notify();
                                },
                            ))
                        }),
                    ))
                    .child(
                        Input::new(&editor.time_hhmm)
                            .h(px(ACTION_HEIGHT))
                            .aria_label("每周触发时间"),
                    )
            }
            TriggerKind::Cron => {
                let presets = [
                    ("工作日 09:00", "0 9 * * 1-5"),
                    ("每小时整点", "0 * * * *"),
                    ("每周一 10:00", "0 10 * * 1"),
                    ("每月 1 号 09:00", "0 9 1 * *"),
                ];
                col()
                    .gap_2()
                    .child(
                        Input::new(&editor.cron_expr)
                            .h(px(ACTION_HEIGHT))
                            .aria_label("Cron 表达式"),
                    )
                    .child(row().gap_1p5().flex_wrap().children(
                        presets.into_iter().enumerate().map(|(idx, (label, expr))| {
                            Button::new(("schedule-cron-preset", idx))
                                .small()
                                .label(label)
                                .cursor_pointer()
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.schedule_editor
                                        .cron_expr
                                        .update(cx, |i, cx| i.set_value(expr, w, cx));
                                }))
                        }),
                    ))
            }
        };

        let target_tabs = segment_group(cx).self_start().flex_wrap().children(
            TargetKind::ALL.into_iter().enumerate().map(|(idx, kind)| {
                let active = editor.target_kind == kind;
                let icon = match kind {
                    TargetKind::Agent => Icon::new(Asset::Sparkles),
                    TargetKind::Bot => Icon::new(Asset::Bot),
                    TargetKind::Session => Icon::new(Asset::MessageSquare),
                    TargetKind::Group => Icon::new(Asset::BotMessageSquare),
                };
                segment_pill_item(
                    ("schedule-target-kind", idx),
                    kind.label(),
                    Some(icon),
                    active,
                    false,
                    format!("执行目标 · {}", kind.label()),
                    cx,
                )
                .when(!active, |d| {
                    d.on_click(cx.listener(move |s, _, _, cx| {
                        s.schedule_editor.target_kind = kind;
                        cx.notify();
                    }))
                })
            }),
        );

        let target_controls = match editor.target_kind {
            TargetKind::Agent => {
                let agent_pills = segment_group(cx).self_start().flex_wrap().children(
                    Agent::ALL.into_iter().enumerate().map(|(idx, agent)| {
                        let active = editor.agent == agent;
                        let enabled = self.settings.provider_enabled(agent);
                        let disabled = !enabled && !active;
                        segment_pill_item(
                            ("schedule-agent", idx),
                            agent.name(),
                            Some(agent_icon(agent, cx)),
                            active,
                            disabled,
                            format!("定时任务智能体 · {}", agent.name()),
                            cx,
                        )
                        .when(!disabled && !active, |d| {
                            d.on_click(cx.listener(move |s, _, w, cx| {
                                s.schedule_editor.agent = agent;
                                s.schedule_editor
                                    .model
                                    .update(cx, |i, cx| i.set_value("", w, cx));
                                cx.notify();
                            }))
                        })
                    }),
                );
                col()
                    .gap_2p5()
                    .child(self.schedule_workspace_picker(cx))
                    .child(col().gap_1p5().child(hint("智能体", cx)).child(agent_pills))
                    .child(self.schedule_model_field(cx))
                    .child(
                        Checkbox::new("schedule-agent-reuse")
                            .label("每次触发复用同一个会话（否则每次新建会话）")
                            .checked(editor.reuse_session)
                            .on_change(cx.listener(|s, checked, _, cx| {
                                s.schedule_editor.reuse_session = *checked;
                                cx.notify();
                            })),
                    )
            }
            TargetKind::Bot => col()
                .gap_2p5()
                .child(self.schedule_bot_picker(cx))
                .child(self.schedule_workspace_picker(cx))
                .child(
                    Checkbox::new("schedule-bot-reuse")
                        .label("每次触发复用同一个会话（否则每次新建会话）")
                        .checked(editor.reuse_session)
                        .on_change(cx.listener(|s, checked, _, cx| {
                            s.schedule_editor.reuse_session = *checked;
                            cx.notify();
                        })),
                ),
            TargetKind::Session => self.schedule_session_picker(cx),
            TargetKind::Group => self.schedule_group_picker(cx),
        };

        let prompt_hint = if editor.target_kind == TargetKind::Bot {
            "任务提示词（留空则沿用 Bot 默认提示词）"
        } else {
            "任务提示词"
        };

        col()
            .gap_3()
            .px_5()
            .py_4()
            .child(div().pr_8().child(heading(if editing.is_some() {
                "编辑定时任务"
            } else {
                "新建定时任务"
            })))
            .child(
                col().gap_1p5().child(hint("任务名称", cx)).child(
                    Input::new(&editor.name)
                        .h(px(ACTION_HEIGHT))
                        .aria_label("任务名称"),
                ),
            )
            .child(
                col()
                    .gap_2()
                    .child(hint("触发计划", cx))
                    .child(trigger_tabs)
                    .child(trigger_controls)
                    .child(
                        div()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(8.))
                            .bg(if trigger_preview.0 {
                                surfaces.inset
                            } else {
                                cx.theme().danger.opacity(0.1)
                            })
                            .text_xs()
                            .text_color(if trigger_preview.0 {
                                surfaces.sub
                            } else {
                                cx.theme().danger
                            })
                            .child(trigger_preview.1),
                    ),
            )
            .child(
                col()
                    .gap_2()
                    .child(hint("执行目标", cx))
                    .child(target_tabs)
                    .child(target_controls),
            )
            .child(
                col().gap_1p5().child(hint(prompt_hint, cx)).child(
                    Textarea::new(&editor.prompt)
                        .aria_label("任务提示词")
                        .min_h(px(90.)),
                ),
            )
            .child(
                row()
                    .items_center()
                    .gap_4()
                    .flex_wrap()
                    .child(
                        Checkbox::new("schedule-enabled")
                            .label("启用此定时任务")
                            .checked(editor.enabled)
                            .on_change(cx.listener(|s, checked, _, cx| {
                                s.schedule_editor.enabled = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("schedule-catch-up")
                            .label("错过计划时下次打开补跑一次")
                            .checked(editor.catch_up)
                            .on_change(cx.listener(|s, checked, _, cx| {
                                s.schedule_editor.catch_up = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                row()
                    .justify_end()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(surfaces.line)
                    .child(
                        Button::new("schedule-cancel")
                            .ghost()
                            .h(px(ACTION_HEIGHT))
                            .label("取消")
                            .cursor_pointer()
                            .on_click(cx.listener(|s, _, w, cx| s.click(Click::Cancel, w, cx))),
                    )
                    .child(
                        Button::new("schedule-save")
                            .primary()
                            .h(px(ACTION_HEIGHT))
                            .label(if editing.is_some() {
                                "保存修改"
                            } else {
                                "创建定时任务"
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|s, _, w, cx| s.click(Click::Save, w, cx))),
                    ),
            )
    }

    fn schedule_model_field(&self, cx: &Context<Self>) -> Div {
        let model = self.schedule_editor.model.clone();
        let agent = self.schedule_editor.agent;
        let choices = self
            .ui_state
            .known_models
            .get(settings::provider_config_key(agent))
            .cloned()
            .unwrap_or_default();
        let loading = agent == Agent::CodexChat && self.settings.codex_models_probing;
        let menu = Button::new("schedule-choose-model")
            .h(px(ACTION_HEIGHT))
            .label(if loading {
                "读取中…"
            } else {
                "选择模型"
            })
            .accessibility_label("选择定时任务模型")
            .dropdown_caret(true)
            .disabled(self.is_processing() || loading)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                menu = menu.scrollable(true).max_h(px(260.));
                let current = model.read(cx).value();
                let input = model.clone();
                menu = menu.item(
                    PopupMenuItem::new("跟随默认模型")
                        .checked(current.is_empty())
                        .on_click(move |_, w, cx| input.update(cx, |i, cx| i.set_value("", w, cx))),
                );
                if choices.is_empty() {
                    return menu.label("连接此智能体后可选择模型，也可直接输入 ID");
                }
                for choice in &choices {
                    let input = model.clone();
                    let value = choice.value.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.name.clone())
                            .checked(current.eq_ignore_ascii_case(&value))
                            .on_click(move |_, w, cx| {
                                input.update(cx, |i, cx| i.set_value(value.clone(), w, cx))
                            }),
                    );
                }
                menu
            });
        col().gap_1p5().child(hint("模型（可选）", cx)).child(
            row()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.schedule_editor.model)
                            .h(px(ACTION_HEIGHT))
                            .aria_label("指定模型"),
                    ),
                )
                .child(menu),
        )
    }

    fn schedule_workspace_picker(&self, cx: &Context<Self>) -> Div {
        let current = self.schedule_editor.workspace_id.clone();
        let current_label = if current == "scratch" {
            "不绑定工作区（独立运行）".into()
        } else {
            self.workspace_display_label(&current)
        };
        let mut options: Vec<(String, String)> =
            vec![("scratch".into(), "不绑定工作区（独立运行）".into())];
        for project in self.view.library.projects.iter().filter(|p| !p.scratch) {
            for ws in &project.workspaces {
                options.push((ws.id.clone(), format!("{} / {}", project.name(), ws.name)));
            }
        }
        let weak = cx.weak_entity();
        col().gap_1p5().child(hint("绑定工作区（可选）", cx)).child(
            Button::new("schedule-workspace-picker")
                .w_full()
                .h(px(ACTION_HEIGHT))
                .dropdown_caret(true)
                .label(current_label)
                .accessibility_label("选择定时任务工作区")
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                    menu = menu.scrollable(true).max_h(px(260.));
                    for (id, label) in &options {
                        let weak = weak.clone();
                        let id_clone = id.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(current == *id)
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.schedule_editor.workspace_id = id_clone.clone();
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    menu
                }),
        )
    }

    fn schedule_bot_picker(&self, cx: &Context<Self>) -> Div {
        let current = self.schedule_editor.bot_id;
        let current_label = current
            .and_then(|id| self.view.library.global_bot(id))
            .map(|b| format!("{}（{}）", b.name, b.agent.name()))
            .unwrap_or_else(|| "请选择 Bot".into());
        let bots: Vec<(Uuid, String)> = self
            .view
            .library
            .global_bots
            .iter()
            .map(|b| (b.id, format!("{}（{}）", b.name, b.agent.name())))
            .collect();
        let weak = cx.weak_entity();
        col().gap_1p5().child(hint("目标 Bot", cx)).child(
            Button::new("schedule-bot-picker")
                .w_full()
                .h(px(ACTION_HEIGHT))
                .dropdown_caret(true)
                .label(current_label)
                .accessibility_label("选择定时任务 Bot")
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                    menu = menu.scrollable(true).max_h(px(260.));
                    if bots.is_empty() {
                        return menu.label("暂无全局 Bot，请先在左栏创建 Bot");
                    }
                    for (id, label) in &bots {
                        let weak = weak.clone();
                        let id = *id;
                        menu = menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(current == Some(id))
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.schedule_editor.bot_id = Some(id);
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    menu
                }),
        )
    }

    fn schedule_session_picker(&self, cx: &Context<Self>) -> Div {
        let current = self.schedule_editor.session_id.clone();
        let current_label = current
            .as_deref()
            .and_then(|slug| self.view.library.session_workspace(slug))
            .map(|(p, ws, s)| {
                if p.scratch {
                    format!("对话 · {}", s.name)
                } else {
                    format!("{} / {} · {}", p.name(), ws.name, s.name)
                }
            })
            .unwrap_or_else(|| "请选择已有会话".into());
        let sessions: Vec<(String, String)> = self
            .view
            .library
            .projects
            .iter()
            .flat_map(|p| {
                p.workspaces.iter().flat_map(move |ws| {
                    ws.sessions
                        .iter()
                        .filter(|s| !s.archived && !s.is_group_member())
                        .map(move |s| {
                            let label = if p.scratch {
                                format!("对话 · {}", s.name)
                            } else {
                                format!("{} / {} · {}", p.name(), ws.name, s.name)
                            };
                            (s.slug.clone(), label)
                        })
                })
            })
            .collect();
        let weak = cx.weak_entity();
        col().gap_1p5().child(hint("目标会话", cx)).child(
            Button::new("schedule-session-picker")
                .w_full()
                .h(px(ACTION_HEIGHT))
                .dropdown_caret(true)
                .label(current_label)
                .accessibility_label("选择目标会话")
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                    menu = menu.scrollable(true).max_h(px(260.));
                    if sessions.is_empty() {
                        return menu.label("暂无可用会话");
                    }
                    for (slug, label) in &sessions {
                        let weak = weak.clone();
                        let slug_clone = slug.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(current.as_deref() == Some(slug.as_str()))
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.schedule_editor.session_id = Some(slug_clone.clone());
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    menu
                }),
        )
    }

    fn schedule_group_picker(&self, cx: &Context<Self>) -> Div {
        let current = self.schedule_editor.group_id;
        let current_label = current
            .and_then(|id| self.view.library.group(id))
            .map(|(ws, g)| format!("{} · {}", g.name, self.workspace_display_label(&ws.id)))
            .unwrap_or_else(|| "请选择目标群聊".into());
        let groups: Vec<(Uuid, String)> = self
            .view
            .library
            .ordered_groups()
            .into_iter()
            .map(|(p, ws, g)| {
                let loc = if p.scratch {
                    "独立对话".to_owned()
                } else {
                    format!("{} / {}", p.name(), ws.name)
                };
                (g.id, format!("{} · {loc}", g.name))
            })
            .collect();
        let weak = cx.weak_entity();
        col().gap_1p5().child(hint("目标群聊", cx)).child(
            Button::new("schedule-group-picker")
                .w_full()
                .h(px(ACTION_HEIGHT))
                .dropdown_caret(true)
                .label(current_label)
                .accessibility_label("选择目标群聊")
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                    menu = menu.scrollable(true).max_h(px(260.));
                    if groups.is_empty() {
                        return menu.label("暂无群聊，请先在左栏创建群聊");
                    }
                    for (id, label) in &groups {
                        let weak = weak.clone();
                        let id = *id;
                        menu = menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(current == Some(id))
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.schedule_editor.group_id = Some(id);
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    menu
                }),
        )
    }
}

fn uuid_key(id: Uuid) -> u64 {
    let raw = id.as_u128();
    (raw as u64) ^ ((raw >> 64) as u64)
}

struct DispatchedSchedule {
    session_id: Option<String>,
    group_id: Option<Uuid>,
    round_id: Option<Uuid>,
    message_id: Option<String>,
    update_last_session: Option<String>,
    detail: String,
    uses_backend: bool,
}

fn build_cli_trigger(
    once: Option<String>,
    every: Option<u32>,
    daily: Option<String>,
    weekly: Option<String>,
    cron: Option<String>,
    existing: Option<&ScheduleTrigger>,
) -> Result<ScheduleTrigger> {
    let count = usize::from(once.is_some())
        + usize::from(every.is_some())
        + usize::from(daily.is_some())
        + usize::from(weekly.is_some())
        + usize::from(cron.is_some());
    ensure!(
        count <= 1,
        "--once、--every、--daily、--weekly 和 --cron 只能指定其中一项"
    );
    if let Some(at) = once {
        let dt = parse_local_datetime(&at)?;
        return Ok(ScheduleTrigger::Once {
            at: dt.to_rfc3339(),
        });
    }
    if let Some(every_minutes) = every {
        return ScheduleTrigger::Interval { every_minutes }.normalize();
    }
    if let Some(hhmm) = daily {
        let (hour, minute) = parse_hhmm(&hhmm)?;
        return Ok(ScheduleTrigger::Daily { hour, minute });
    }
    if let Some(spec) = weekly {
        let (days_str, time_str) = spec.split_once('@').with_context(|| {
            format!("--weekly 格式应为「星期@HH:MM」，例如 1,3,5@09:30（实际为「{spec}」）")
        })?;
        let days = parse_weekdays(days_str)?;
        let (hour, minute) = parse_hhmm(time_str)?;
        return ScheduleTrigger::Weekly { days, hour, minute }.normalize();
    }
    if let Some(expression) = cron {
        return ScheduleTrigger::Cron { expression }.normalize();
    }
    existing
        .cloned()
        .context("请指定触发规则：--once、--every、--daily、--weekly 或 --cron")
}

fn resolve_default_schedule_workspace(
    library: &crate::store::Library,
    sender: Option<&str>,
) -> String {
    if let Some(slug) = sender
        && let Some((_, workspace, _)) = library.session_workspace(slug)
    {
        return workspace.id.clone();
    }
    "scratch".into()
}

fn can_reuse_scheduled_bot_session(
    workspace: &crate::store::WorkArea,
    session: &Conversation,
    workspace_id: &str,
    bot: &crate::store::Bot,
) -> bool {
    workspace.id == workspace_id
        && !session.archived
        && session.bot_id == Some(bot.id)
        && session.agent == bot.agent
}

fn can_reuse_scheduled_agent_session(
    workspace: &crate::store::WorkArea,
    session: &Conversation,
    workspace_id: &str,
    agent: Agent,
) -> bool {
    workspace.id == workspace_id
        && !session.archived
        && session.bot_id.is_none()
        && session.agent == agent
}

fn scheduled_bot_config(
    bot: &crate::store::Bot,
    defaults: &settings::ChatDefaults,
) -> ScheduledSessionConfig {
    let model = bot
        .defaults
        .model
        .as_deref()
        .or_else(|| defaults.default_model(bot.agent))
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    let effort = if bot.defaults.effort != settings::DefaultThoughtLevel::Auto {
        bot.defaults.effort
    } else {
        defaults.default_thought_level
    };
    ScheduledSessionConfig {
        model,
        effort,
        fast: bot.defaults.fast,
        full_access: true,
    }
}

fn scheduled_agent_config(
    agent: Agent,
    model_override: Option<&str>,
    defaults: &settings::ChatDefaults,
) -> ScheduledSessionConfig {
    let model = model_override
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .or_else(|| {
            defaults
                .default_model(agent)
                .map(str::trim)
                .filter(|m| !m.is_empty())
        })
        .map(str::to_owned);
    ScheduledSessionConfig {
        model,
        effort: defaults.default_thought_level,
        fast: None,
        full_access: defaults.default_full_access,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_cli_schedule_target(
    library: &crate::store::Library,
    workspace: Option<String>,
    agent: Option<cli::ProviderName>,
    model: Option<String>,
    bot: Option<Uuid>,
    session: Option<String>,
    group: Option<Uuid>,
    reuse_session: Option<bool>,
    existing: Option<&ScheduleTarget>,
    sender: Option<&str>,
) -> Result<ScheduleTarget> {
    let count = usize::from(agent.is_some())
        + usize::from(bot.is_some())
        + usize::from(session.is_some())
        + usize::from(group.is_some());
    ensure!(
        count <= 1,
        "--agent、--bot、--session 和 --group 只能指定其中一项"
    );
    let workspace = workspace
        .map(|ws| ws.trim().to_owned())
        .filter(|ws| !ws.is_empty());
    if let Some(agent) = agent {
        let ws = workspace.unwrap_or_else(|| resolve_default_schedule_workspace(library, sender));
        return Ok(ScheduleTarget::Agent {
            workspace_id: ws,
            agent: Agent::from(agent),
            reuse_session: reuse_session.unwrap_or(false),
            model: model.map(|m| m.trim().to_owned()).filter(|m| !m.is_empty()),
        });
    }
    if let Some(bot_id) = bot {
        let ws = workspace.unwrap_or_else(|| resolve_default_schedule_workspace(library, sender));
        return Ok(ScheduleTarget::Bot {
            workspace_id: ws,
            bot_id,
            reuse_session: reuse_session.unwrap_or(false),
        });
    }
    if let Some(session_id) = session {
        return Ok(ScheduleTarget::Session { session_id });
    }
    if let Some(group_id) = group {
        return Ok(ScheduleTarget::Group { group_id });
    }
    if let Some(prev) = existing {
        let mut next = prev.clone();
        match &mut next {
            ScheduleTarget::Agent {
                workspace_id,
                reuse_session: r,
                model: m,
                ..
            } => {
                if let Some(ws) = workspace {
                    *workspace_id = ws;
                }
                if let Some(reuse) = reuse_session {
                    *r = reuse;
                }
                if let Some(model) = model {
                    let trimmed = model.trim();
                    *m = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                }
            }
            ScheduleTarget::Bot {
                workspace_id,
                reuse_session: r,
                ..
            } => {
                if let Some(ws) = workspace {
                    *workspace_id = ws;
                }
                if let Some(reuse) = reuse_session {
                    *r = reuse;
                }
            }
            ScheduleTarget::Session { .. } | ScheduleTarget::Group { .. } => {}
        }
        return Ok(next);
    }
    bail!("请指定执行目标：--agent、--bot、--session 或 --group")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Checkout, Store};

    #[::core::prelude::v1::test]
    fn default_schedule_workspace_uses_sender_workspace_for_hosted_calls_and_preserves_user_default()
    -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().join("data");
        let proj = temp.path().join("proj");
        std::fs::create_dir(&proj)?;

        let mut store = Store::open(data)?;
        store.create_session(
            "scratch",
            "scratch-sender".into(),
            "独立会话".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;
        store.add_with_name(&proj, Some("示例项目".into()))?;
        let p = store.library.selected.unwrap();
        store.create_workspace(p, "工作区A".into(), Checkout::Project)?;
        let ws_a = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws_a,
            "ws-a-sender".into(),
            "A 会话".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;
        store.create_workspace(p, "工作区B".into(), Checkout::Project)?;
        let ws_b = store.library.workspace().unwrap().id.clone();
        assert_ne!(ws_a, ws_b);

        // Hosted sender in workspace A (even though UI currently selects workspace B)
        let bot_id = Uuid::new_v4();
        let agent_target = build_cli_schedule_target(
            &store.library,
            None,
            Some(cli::ProviderName::Codex),
            Some("gpt-5".into()),
            None,
            None,
            None,
            Some(true),
            None,
            Some("ws-a-sender"),
        )?;
        assert_eq!(
            agent_target,
            ScheduleTarget::Agent {
                workspace_id: ws_a.clone(),
                agent: Agent::CodexChat,
                reuse_session: true,
                model: Some("gpt-5".into()),
            }
        );

        let bot_target = build_cli_schedule_target(
            &store.library,
            Some("   ".into()),
            None,
            None,
            Some(bot_id),
            None,
            None,
            Some(false),
            None,
            Some("ws-a-sender"),
        )?;
        assert_eq!(
            bot_target,
            ScheduleTarget::Bot {
                workspace_id: ws_a.clone(),
                bot_id,
                reuse_session: false,
            }
        );

        // Explicit workspace overrides sender workspace
        let explicit_target = build_cli_schedule_target(
            &store.library,
            Some(ws_b.clone()),
            Some(cli::ProviderName::Codex),
            None,
            None,
            None,
            None,
            None,
            None,
            Some("ws-a-sender"),
        )?;
        assert_eq!(
            explicit_target,
            ScheduleTarget::Agent {
                workspace_id: ws_b,
                agent: Agent::CodexChat,
                reuse_session: false,
                model: None,
            }
        );

        // Hosted sender in scratch resolves to scratch
        assert_eq!(
            resolve_default_schedule_workspace(&store.library, Some("scratch-sender")),
            "scratch"
        );

        // Ordinary user (sender = None) keeps existing default ("scratch")
        assert_eq!(
            resolve_default_schedule_workspace(&store.library, None),
            "scratch"
        );
        let user_bot = build_cli_schedule_target(
            &store.library,
            None,
            None,
            None,
            Some(bot_id),
            None,
            None,
            None,
            None,
            None,
        )?;
        assert_eq!(
            user_bot,
            ScheduleTarget::Bot {
                workspace_id: "scratch".into(),
                bot_id,
                reuse_session: false,
            }
        );

        // Unknown sender safely falls back to scratch
        assert_eq!(
            resolve_default_schedule_workspace(&store.library, Some("missing-session")),
            "scratch"
        );

        Ok(())
    }

    #[::core::prelude::v1::test]
    fn reused_schedule_session_checks_agent_bot_and_resolves_updated_configs() -> Result<()> {
        use crate::store::{Bot, BotDefaults, DefaultThoughtLevel};

        let temp = tempfile::tempdir()?;
        let mut store = Store::open(temp.path().join("data"))?;
        let bot_id = Uuid::new_v4();
        let mut bot = Bot {
            id: bot_id,
            name: "巡检助手".into(),
            agent: Agent::CodexChat,
            prompt: "巡检".into(),
            defaults: BotDefaults {
                model: Some("gpt-5.2".into()),
                effort: DefaultThoughtLevel::High,
                fast: Some(true),
                skills: None,
                tools: None,
            },
        };
        store.save_global_bot(bot.clone())?;
        store.run_global_bot(
            "scratch",
            bot_id,
            "sched-bot-1".into(),
            SessionLaunch::Background,
        )?;
        store.create_session(
            "scratch",
            "sched-agent-1".into(),
            "Agent 任务".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;

        let (_, bot_ws, bot_sess) = store.library.session_workspace("sched-bot-1").unwrap();
        assert!(can_reuse_scheduled_bot_session(
            bot_ws, bot_sess, "scratch", &bot
        ));
        // If Bot changed provider/agent, old session must NOT be reused
        bot.agent = Agent::AntigravityChat;
        assert!(!can_reuse_scheduled_bot_session(
            bot_ws, bot_sess, "scratch", &bot
        ));
        // Agent target must NOT reuse a Bot session
        assert!(!can_reuse_scheduled_agent_session(
            bot_ws,
            bot_sess,
            "scratch",
            Agent::CodexChat
        ));

        let (_, agent_ws, agent_sess) = store.library.session_workspace("sched-agent-1").unwrap();
        assert!(can_reuse_scheduled_agent_session(
            agent_ws,
            agent_sess,
            "scratch",
            Agent::CodexChat
        ));
        assert!(!can_reuse_scheduled_agent_session(
            agent_ws,
            agent_sess,
            "scratch",
            Agent::AntigravityChat
        ));

        // Config resolution merges explicit overrides with ChatDefaults
        let mut defaults = settings::ChatDefaults::default();
        defaults.default_models.insert(
            settings::provider_config_key(Agent::CodexChat).to_owned(),
            "default-codex".into(),
        );
        defaults.default_thought_level = DefaultThoughtLevel::Medium;
        defaults.default_full_access = true;

        bot.agent = Agent::CodexChat;
        assert_eq!(
            scheduled_bot_config(&bot, &defaults),
            ScheduledSessionConfig {
                model: Some("gpt-5.2".into()),
                effort: DefaultThoughtLevel::High,
                fast: Some(true),
                full_access: true,
            }
        );

        bot.defaults.model = None;
        bot.defaults.effort = DefaultThoughtLevel::Auto;
        bot.defaults.fast = Some(false);
        assert_eq!(
            scheduled_bot_config(&bot, &defaults),
            ScheduledSessionConfig {
                model: Some("default-codex".into()),
                effort: DefaultThoughtLevel::Medium,
                fast: Some(false),
                full_access: true,
            }
        );

        assert_eq!(
            scheduled_agent_config(Agent::CodexChat, Some("  gpt-5.3  "), &defaults),
            ScheduledSessionConfig {
                model: Some("gpt-5.3".into()),
                effort: DefaultThoughtLevel::Medium,
                fast: None,
                full_access: true,
            }
        );
        assert_eq!(
            scheduled_agent_config(Agent::CodexChat, None, &defaults),
            ScheduledSessionConfig {
                model: Some("default-codex".into()),
                effort: DefaultThoughtLevel::Medium,
                fast: None,
                full_access: true,
            }
        );

        Ok(())
    }
}
