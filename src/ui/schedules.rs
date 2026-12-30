use super::acp_chat::{SessionStatus, segment_group, segment_pill_item};
use super::navigation::{
    format_short_time, shows_session_status_icon, sidebar_reveal_panel, sidebar_reveal_progress,
    status_icon,
};
use super::*;
use crate::{
    agent::Agent,
    schedule::{
        RunStatus, ScheduleDraft, ScheduleTarget, ScheduleTrigger, ScheduledTask,
        format_local_display, format_relative_next, parse_hhmm,
    },
    schedule_commands::{self, Outcome},
    store::Conversation,
};
use anyhow::{Context as _, Result};
use chrono::{Duration as ChronoDuration, Local};
use gpui::{assets::IconName as Asset, component::checkbox::Checkbox};
use serde_json::Value;
use std::collections::HashSet;
use yi_engine::cli;

mod runtime;
pub(super) use runtime::ScheduleUi;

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
            Self::Once => t("Once", "一次性"),
            Self::Interval => t("Interval", "固定间隔"),
            Self::Daily => t("Daily", "每天"),
            Self::Weekly => t("Weekly", "每周"),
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
            Self::Agent => t("Agent", "智能体"),
            Self::Bot => "Bot",
            Self::Session => t("Existing Session", "已有会话"),
            Self::Group => t("Group Chat", "群聊"),
        }
    }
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
            InputState::new(window, cx).placeholder(t(
                "e.g. Daily code audit, Weekday morning brief",
                "例如：每日代码巡检、工作日晨报汇总",
            ))
        });
        let once_at = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "YYYY-MM-DD HH:MM, e.g. 2026-12-20 09:00",
                "YYYY-MM-DD HH:MM，例如 2026-12-20 09:00",
            ))
        });
        let interval_minutes = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "Minutes (1 - 10080), e.g. 60",
                "分钟数（1 - 10080），例如 60",
            ))
        });
        let time_hhmm = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("HH:MM, e.g. 09:00", "HH:MM，例如 09:00"))
        });
        let cron_expr = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "min hour day month weekday, e.g. 0 9 * * 1-5",
                "分 时 日 月 周，例如 0 9 * * 1-5",
            ))
        });
        let model = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("Leave blank to use default model", "留空跟随默认模型"))
        });
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder(t(
                    "Task prompt sent to the agent, Bot, or group chat on schedule…",
                    "定时触发时发送给智能体、Bot 或群聊的任务指令…",
                ))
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
        Ok(match self.trigger_kind {
            TriggerKind::Once => ScheduleTrigger::Once {
                at: self.once_at.read(cx).value().to_string(),
            },
            TriggerKind::Interval => {
                let text = self.interval_minutes.read(cx).value();
                let every_minutes: u32 = text.trim().parse().with_context(|| {
                    tf!(
                        "Please enter a valid interval in minutes: \"{}\"",
                        "请输入有效的间隔分钟数：「{}」",
                        text.trim()
                    )
                })?;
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
        })
    }
}

impl Workspace {
    pub(super) fn handle_cli_schedule_action(
        &mut self,
        action: cli::Schedule,
        sender: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        let outcome = self.execute_schedule(action, sender, window, cx)?;
        Ok(outcome.response(&self.schedules.store, &self.view.library))
    }

    fn execute_schedule(
        &mut self,
        action: cli::Schedule,
        sender: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        let outcome = schedule_commands::execute(
            &mut self.schedules.store,
            &self.view.library,
            |agent| self.settings.provider_enabled(agent),
            action,
            sender,
        )?;
        match &outcome {
            Outcome::Read(_) => {}
            Outcome::Run { .. } => self.tick_schedules(window, cx),
            Outcome::Deleted(task) => {
                if self.schedule_view.selected == Some(task.id) {
                    self.schedule_view.selected = None;
                }
                self.collapsed_schedules.remove(&task.id);
                self.tick_schedules(window, cx);
                cx.notify();
            }
            Outcome::Saved(_) | Outcome::Toggled(_) => {
                self.arm_schedule_timer(window, cx);
                cx.notify();
            }
        }
        Ok(outcome)
    }

    fn trigger_schedule_now(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.execute_schedule(cli::Schedule::Run { id }, None, window, cx)?;
        Ok(())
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
            let default_ws =
                schedule_commands::resolve_default_schedule_workspace(&self.view.library, None);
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
                    self.error = Some(t("Please select a Bot to run", "请选择要运行的 Bot").into());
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
                    self.error = Some(t("Please select a target session", "请选择目标会话").into());
                    cx.notify();
                    return;
                };
                ScheduleTarget::Session { session_id }
            }
            TargetKind::Group => {
                let Some(group_id) = self.schedule_editor.group_id else {
                    self.error =
                        Some(t("Please select a target group chat", "请选择目标群聊").into());
                    cx.notify();
                    return;
                };
                ScheduleTarget::Group { group_id }
            }
        };
        let draft = ScheduleDraft {
            id,
            delegated: false,
            name: self.schedule_editor.name.read(cx).value().to_string(),
            enabled: self.schedule_editor.enabled,
            trigger,
            target,
            prompt: self.schedule_editor.prompt.read(cx).value().to_string(),
            catch_up: self.schedule_editor.catch_up,
        };
        match schedule_commands::save(
            &mut self.schedules.store,
            &self.view.library,
            |agent| self.settings.provider_enabled(agent),
            draft,
            None,
        ) {
            Ok(saved) => {
                self.arm_schedule_timer(window, cx);
                self.schedule_view.selected = Some(saved.id);
                let action_msg = if id.is_some() {
                    tf!(
                        "Updated scheduled task \"{}\"",
                        "已更新定时任务「{}」",
                        saved.name
                    )
                } else {
                    tf!(
                        "Created scheduled task \"{}\"",
                        "已创建定时任务「{}」",
                        saved.name
                    )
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
        match self.execute_schedule(
            cli::Schedule::Delete { id, confirm: true },
            None,
            window,
            cx,
        ) {
            Ok(Outcome::Deleted(removed)) => {
                self.close_form(window, cx);
                self.push_notice(
                    notices::NoticeLevel::Success,
                    tf!(
                        "Deleted scheduled task \"{}\"",
                        "已删除定时任务「{}」",
                        removed.name
                    ),
                    cx,
                );
            }
            Ok(_) => unreachable!(),
            Err(err) => {
                self.error = Some(format!("{err:#}"));
                cx.notify();
            }
        }
    }

    fn toggle_schedule_enabled(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.schedules.store.get(id).map(|t| t.enabled) else {
            return;
        };
        let action = if current {
            cli::Schedule::Disable { id }
        } else {
            cli::Schedule::Enable { id }
        };
        match self.execute_schedule(action, None, window, cx) {
            Ok(Outcome::Toggled(saved)) => {
                let notice = if saved.enabled {
                    tf!(
                        "Enabled scheduled task \"{}\"",
                        "已启用定时任务「{}」",
                        saved.name
                    )
                } else {
                    tf!(
                        "Paused scheduled task \"{}\"",
                        "已暂停定时任务「{}」",
                        saved.name
                    )
                };
                self.push_notice(notices::NoticeLevel::Info, notice, cx);
            }
            Ok(_) => unreachable!(),
            Err(err) => {
                self.push_notice(notices::NoticeLevel::Error, format!("{err:#}"), cx);
            }
        }
    }

    pub(super) fn open_schedule_session(
        &mut self,
        slug: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, _, session)) = self.view.library.session_workspace(&slug) else {
            self.push_notice(
                notices::NoticeLevel::Warning,
                t("This session no longer exists", "该会话已不存在"),
                cx,
            );
            return;
        };
        if let Some(schedule_id) = session.schedule_id {
            self.collapsed_schedules.remove(&schedule_id);
            self.schedule_view.selected = Some(schedule_id);
        }
        self.open_notification_session(slug, window, cx);
    }

    fn open_schedule_group(&mut self, group_id: Uuid, cx: &mut Context<Self>) {
        if self.view.library.group(group_id).is_none() {
            self.push_notice(
                notices::NoticeLevel::Warning,
                t("This group chat no longer exists", "该群聊已不存在"),
                cx,
            );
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
        let active_slug = if self.in_schedule_view() {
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

        let mut cards = Vec::new();
        for task in tasks {
            let sessions = self.schedule_sessions(task);
            let task_matches = query_lower.is_empty()
                || task.name.to_lowercase().contains(&query_lower)
                || task.prompt.to_lowercase().contains(&query_lower)
                || task.trigger.summary().to_lowercase().contains(&query_lower)
                || self
                    .view
                    .library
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
                    .child(t("Schedules", "定时任务")),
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
                            .tooltip(t("New Scheduled Task", "新建定时任务"))
                            .accessibility_label(t("New Scheduled Task", "新建定时任务"))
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
                                    .child(t("Create Scheduled Task", "创建定时任务")),
                            )
                            .child(div().text_xs().text_color(surfaces.sub).truncate().child(t(
                                "Runs standalone by default; optionally bind a workspace",
                                "默认独立运行，可按需绑定工作区",
                            ))),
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
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let primary = cx.theme().primary;
        let danger = cx.theme().danger;
        let warning = cx.theme().warning;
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
            (t("Last trigger failed", "上次触发失败").to_owned(), danger)
        } else {
            match highlight_status {
                Some(SessionStatus::Approval) => {
                    (t("Pending Approval", "待审批").to_owned(), warning)
                }
                Some(SessionStatus::Question) => (t("Needs Input", "等待回答").to_owned(), warning),
                Some(SessionStatus::Failed) => (t("Reply Failed", "回复异常").to_owned(), danger),
                Some(SessionStatus::Running) => (t("Running…", "运行中…").to_owned(), primary),
                Some(SessionStatus::Queued) => (t("Queued", "排队中").to_owned(), primary),
                Some(SessionStatus::Unread) => (
                    t("New Results", "有新结果").to_owned(),
                    surfaces.positive_badge_fg,
                ),
                _ if !task.enabled => (t("Paused", "已暂停").to_owned(), surfaces.soft),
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
        let expanded =
            schedule_card_expanded(&self.collapsed_schedules, id, has_sessions, force_expand);
        let latest_time = sessions.first().and_then(|(session, _, _)| {
            self.chats
                .unread_at(&session.slug)
                .or_else(|| self.chats.last_activity_at(&session.slug))
                .map(format_short_time)
        });
        let task_name = task.name.clone();
        let task_enabled = task.enabled;
        let weak = cx.weak_entity();
        let header_group = SharedString::from(format!("schedule-card-header-{id}"));

        let run_button = Button::new(("sidebar-schedule-run", key))
            .ghost()
            .focus_ring(false)
            .xsmall()
            .size(px(24.))
            .rounded(px(7.))
            .icon(Asset::Play)
            .tooltip(t("Run now", "立即执行一次"))
            .accessibility_label(tf!("Run \"{task_name}\" now", "立即执行「{task_name}」"))
            .on_click(cx.listener(move |s, _, w, cx| {
                cx.stop_propagation();
                if let Err(err) = s.trigger_schedule_now(id, w, cx) {
                    s.push_notice(notices::NoticeLevel::Error, format!("{err:#}"), cx);
                }
            }));

        let mut card = col()
            .w_full()
            .min_w_0()
            .rounded(px(12.))
            .border_1()
            .border_color(card_border)
            .bg(card_bg)
            .overflow_hidden()
            .child(
                row()
                    .group(header_group.clone())
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .px_1p5()
                    .py_1p5()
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
                                menu.item(
                                    PopupMenuItem::new(t("Run Now", "立即执行"))
                                        .icon(Asset::Play)
                                        .on_click(move |_, w, cx| {
                                            let _ = w1.update(cx, |s, cx| {
                                                if let Err(err) = s.trigger_schedule_now(id, w, cx)
                                                {
                                                    s.push_notice(
                                                        notices::NoticeLevel::Error,
                                                        format!("{err:#}"),
                                                        cx,
                                                    );
                                                }
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(if task_enabled {
                                        t("Pause", "暂停")
                                    } else {
                                        t("Enable", "启用")
                                    })
                                    .icon(if task_enabled {
                                        Asset::Pause
                                    } else {
                                        Asset::Power
                                    })
                                    .on_click(
                                        move |_, w, cx| {
                                            let _ = w2.update(cx, |s, cx| {
                                                s.toggle_schedule_enabled(id, w, cx);
                                            });
                                        },
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(t("Edit Scheduled Task", "编辑定时任务"))
                                        .icon(Asset::Pencil)
                                        .on_click(move |_, w, cx| {
                                            let _ = w3.update(cx, |s, cx| {
                                                if matches!(s.form, Some(Form::Schedules)) {
                                                    s.form_backdrop = Some(Form::Schedules);
                                                }
                                                s.click(
                                                    Click::Form(Form::ScheduleEditor(Some(id))),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                                .separator()
                                .item(
                                    PopupMenuItem::new(t("Delete Scheduled Task", "删除定时任务"))
                                        .icon(Asset::Trash)
                                        .on_click(move |_, w, cx| {
                                            let _ = w4.update(cx, |s, cx| {
                                                if matches!(s.form, Some(Form::Schedules)) {
                                                    s.form_backdrop = Some(Form::Schedules);
                                                }
                                                s.click(
                                                    Click::Form(Form::DeleteSchedule(id)),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                            });
                        }),
                    )
                    .child(main_click)
                    .child(
                        row()
                            .items_center()
                            .flex_shrink_0()
                            .opacity(0.)
                            .group_hover(header_group, |s| s.opacity(1.))
                            .child(run_button),
                    ),
            );

        if has_sessions {
            let reveal_id: ElementId =
                SharedString::from(format!("schedule-sessions-reveal-{id}")).into();
            let reveal_progress = sidebar_reveal_progress(reveal_id.clone(), expanded, window, cx);
            let hover_fg = foreground;
            let active_fg = primary;
            let toggle = row()
                .id(SharedString::from(format!(
                    "sidebar-schedule-sessions-{id}"
                )))
                .w_full()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1()
                .border_t_1()
                .border_color(surfaces.line.opacity(0.65))
                .cursor_pointer()
                .text_xs()
                .text_color(surfaces.sub)
                .hover(move |s| s.bg(surfaces.over.opacity(0.5)).text_color(hover_fg))
                .on_click(cx.listener(move |s, _, _, cx| {
                    cx.stop_propagation();
                    if !s.collapsed_schedules.insert(id) {
                        s.collapsed_schedules.remove(&id);
                    }
                    cx.notify();
                }))
                .child(
                    Icon::new(Asset::ChevronRight)
                        .rotate(percentage(reveal_progress * 0.25))
                        .with_size(px(11.))
                        .flex_shrink_0(),
                )
                .child(div().flex_1().min_w_0().truncate().child(if is_zh() {
                    format!("{} 个会话", sessions.len())
                } else if sessions.len() == 1 {
                    "1 session".to_owned()
                } else {
                    format!("{} sessions", sessions.len())
                }))
                .when_some(latest_time.filter(|_| !expanded), |d, time| {
                    d.child(div().flex_shrink_0().text_xs().child(time))
                });
            card = card.child(toggle);

            if expanded || reveal_progress > 0. {
                let session_font_size = window.rem_size() * 0.75;
                let mut session_rows = Vec::with_capacity(sessions.len());
                for (session, status, ws_label) in sessions.iter() {
                    let selected = active_slug == Some(session.slug.as_str());
                    let slug = session.slug.clone();
                    let session_time = self
                        .chats
                        .unread_at(&session.slug)
                        .or_else(|| self.chats.last_activity_at(&session.slug))
                        .map(format_short_time);
                    let icon: AnyElement = if shows_session_status_icon(*status) {
                        status_icon(*status, px(13.), cx)
                    } else {
                        Icon::new(Asset::MessageSquare)
                            .with_size(px(12.))
                            .text_color(if selected { active_fg } else { surfaces.sub })
                            .into_any_element()
                    };
                    let session_weight = if selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    };
                    let session_text = truncated_label(
                        SharedString::from(format!("schedule-session-label-{slug}")),
                        session.name.clone(),
                        session_font_size,
                        session_weight,
                        window,
                        cx,
                    )
                    .flex_1()
                    .text_xs()
                    .text_color(if selected {
                        hover_fg
                    } else {
                        surfaces.soft
                    });
                    let ws_pill = ws_label.map(|ws| {
                        div()
                            .flex_shrink_0()
                            .max_w(relative(0.45))
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(5.))
                            .bg(surfaces.on)
                            .border_1()
                            .border_color(surfaces.line)
                            .text_size(px(11.))
                            .line_height(px(16.))
                            .text_color(surfaces.sub)
                            .child(truncated_label(
                                SharedString::from(format!("schedule-session-ws-{slug}")),
                                ws.to_owned(),
                                px(11.),
                                FontWeight::NORMAL,
                                window,
                                cx,
                            ))
                    });
                    session_rows.push(
                        div()
                            .relative()
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener({
                                    let slug = slug.clone();
                                    move |s, event, w, cx| {
                                        s.show_session_menu(&slug, false, event, w, cx)
                                    }
                                }),
                            )
                            .child(
                                row()
                                    .id(SharedString::from(format!("schedule-session-row-{slug}")))
                                    .w_full()
                                    .min_w_0()
                                    .h(px(28.))
                                    .px_2()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded(px(7.))
                                    .cursor_pointer()
                                    .when(selected, |r| {
                                        r.bg(surfaces.over.opacity(0.9))
                                            .font_weight(FontWeight::MEDIUM)
                                    })
                                    .hover(|s| s.bg(surfaces.over.opacity(0.65)))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        cx.stop_propagation();
                                        s.open_schedule_session(slug.clone(), w, cx);
                                    }))
                                    .child(
                                        row()
                                            .size(px(14.))
                                            .flex_shrink_0()
                                            .justify_center()
                                            .child(icon),
                                    )
                                    .child(session_text)
                                    .when_some(ws_pill, |d, pill| d.child(pill))
                                    .when_some(
                                        session_time.filter(|_| ws_label.is_none()),
                                        |d, time| {
                                            d.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .text_color(surfaces.sub)
                                                    .child(time),
                                            )
                                        },
                                    ),
                            ),
                    );
                }
                card = card.child(sidebar_reveal_panel(
                    reveal_id,
                    reveal_progress,
                    col().px_1p5().pb_1p5().gap_0p5().children(session_rows),
                    window,
                    cx,
                ));
            }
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
                    .child(t("No scheduled tasks yet", "还没有定时任务")),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_center()
                    .text_sm()
                    .text_color(surfaces.sub)
                    .child(t(
                        "Runs standalone by default without cluttering project workspace tabs; bind a workspace when repository access is needed. Supports one-time, interval, daily, weekly, and Cron schedules.",
                        "默认独立运行、不占用项目工作区标签栏；需要操作仓库时也可按需绑定工作区。支持一次性、固定间隔、每天、每周和 Cron。",
                    )),
            )
            .child(
                Button::new("schedule-empty-create")
                    .primary()
                    .h(px(34.))
                    .mt_1()
                    .icon(Icon::new(Asset::Plus).with_size(px(14.)))
                    .label(t("Create First Scheduled Task", "新建第一个定时任务"))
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
            (false, _) => t("Paused", "已暂停").to_owned(),
            (true, Some(next)) => tf!(
                "{} ({})",
                "{}（{}）",
                format_local_display(next),
                format_relative_next(next, now)
            ),
            (true, None) => t("No upcoming runs", "无后续计划").to_owned(),
        };
        let last_display = task
            .last_run_at
            .as_deref()
            .map(format_local_display)
            .unwrap_or_else(|| t("Never run", "尚未执行").into());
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
                    t("Unbound (standalone)", "不绑定工作区（独立运行）").into()
                } else {
                    self.view.library.workspace_display_label(workspace_id)
                },
                Some(if *reuse_session {
                    t("Reuse a dedicated session", "复用固定会话")
                } else {
                    t("New session each run", "每次新建独立会话")
                }),
            ),
            ScheduleTarget::Session { .. } => (
                t(
                    "Follow target session's workspace",
                    "跟随目标会话所在工作区",
                )
                .into(),
                None,
            ),
            ScheduleTarget::Group { .. } => (
                t(
                    "Follow target group chat's workspace",
                    "跟随目标群聊所在工作区",
                )
                .into(),
                None,
            ),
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
                                                t("Enabled", "已启用")
                                            } else {
                                                t("Paused", "已暂停")
                                            }),
                                    ),
                            )
                            .child(hint(
                                self.view.library.schedule_target_label(&task.target),
                                cx,
                            )),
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
                            .label(t("Run Now", "立即执行"))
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
                            .label(if task.enabled {
                                t("Pause", "暂停")
                            } else {
                                t("Enable", "启用")
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.toggle_schedule_enabled(id, w, cx);
                            })),
                    )
                    .child(
                        Button::new(("schedule-detail-edit", key))
                            .small()
                            .icon(Icon::new(Asset::Pencil).with_size(px(13.)))
                            .label(t("Edit", "编辑"))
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
                            .tooltip(t("Delete Scheduled Task", "删除定时任务"))
                            .accessibility_label(tf!("Delete \"{}\"", "删除「{}」", task.name))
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
            .child(meta_row(t("Schedule", "触发规则"), task.trigger.summary()))
            .child(meta_row(t("Next Run", "下次执行"), next_display))
            .child(meta_row(t("Last Run", "上次执行"), last_display))
            .child(meta_row(t("Workspace", "运行工作区"), workspace_binding))
            .when_some(reuse_label, |c, label| {
                c.child(meta_row(t("Session Policy", "会话策略"), label.into()))
            })
            .child(meta_row(
                t("Catch-up", "错过补跑"),
                if task.catch_up {
                    t(
                        "On (run once on next launch if missed)",
                        "开启（错过后下次打开补跑一次）",
                    )
                    .into()
                } else {
                    t("Off (skip missed runs)", "关闭（跳过过期计划）").into()
                },
            ));

        let prompt_body = if task.prompt.trim().is_empty() {
            t(
                "(Empty — uses Bot's default prompt)",
                "（留空，执行时沿用 Bot 默认提示词）",
            )
            .to_owned()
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
            .child(hint(t("Task Prompt", "任务提示词"), cx))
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
                        .child(hint(t("Recent Runs", "最近执行记录"), cx))
                        .child(div().text_xs().text_color(surfaces.soft).child(tf!(
                            "{} retained",
                            "共保留 {} 条",
                            task.runs.len()
                        ))),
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
                        .child(t(
                            "No runs yet. Click \"Run Now\" above to test this task.",
                            "暂无执行记录。可点击右上角「立即执行」测试此任务。",
                        ))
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
                                        .label(t("Open Session", "查看会话"))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.collapsed_schedules.remove(&id);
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
                                            .label(t("Open Group Chat", "打开群聊"))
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

        let trigger_preview = match editor
            .build_trigger(cx)
            .and_then(ScheduleTrigger::normalize)
        {
            Ok(_) if !editor.enabled => (true, t("Paused", "已暂停").into()),
            Ok(trigger) => match trigger.next_after(Local::now()) {
                Ok(Some(dt)) => (
                    true,
                    tf!(
                        "Next run: {} ({})",
                        "下次执行：{}（{}）",
                        dt.format("%Y-%m-%d %H:%M"),
                        format_relative_next(&dt.to_rfc3339(), Local::now())
                    ),
                ),
                Ok(None) => (
                    false,
                    t(
                        "Trigger time is in the past; please choose a future time",
                        "触发时间已早于当前时间，请调整为未来时间",
                    )
                    .into(),
                ),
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
                    tf!("Schedule · {}", "触发计划 · {}", kind.label()),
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
                    (t("In 10 min", "10 分钟后"), ChronoDuration::minutes(10)),
                    (t("In 1 hour", "1 小时后"), ChronoDuration::hours(1)),
                    (t("Tomorrow 09:00", "明天 09:00"), ChronoDuration::zero()),
                ];
                col()
                    .gap_2()
                    .child(
                        Input::new(&editor.once_at)
                            .h(px(ACTION_HEIGHT))
                            .aria_label(t("One-time trigger date & time", "一次性触发时间")),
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
                    (t("15 min", "15 分钟"), "15"),
                    (t("30 min", "30 分钟"), "30"),
                    (t("1 hour", "1 小时"), "60"),
                    (t("6 hours", "6 小时"), "360"),
                ];
                col()
                    .gap_2()
                    .child(
                        Input::new(&editor.interval_minutes)
                            .h(px(ACTION_HEIGHT))
                            .aria_label(t("Interval in minutes", "固定间隔分钟数")),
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
                            .aria_label(t("Daily trigger time", "每天触发时间")),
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
                    (1u8, t("Mon", "周一")),
                    (2, t("Tue", "周二")),
                    (3, t("Wed", "周三")),
                    (4, t("Thu", "周四")),
                    (5, t("Fri", "周五")),
                    (6, t("Sat", "周六")),
                    (7, t("Sun", "周日")),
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
                                tf!("Weekly trigger · {label}", "每周触发 · {label}"),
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
                            .aria_label(t("Weekly trigger time", "每周触发时间")),
                    )
            }
            TriggerKind::Cron => {
                let presets = [
                    (t("Weekdays 09:00", "工作日 09:00"), "0 9 * * 1-5"),
                    (t("Every hour", "每小时整点"), "0 * * * *"),
                    (t("Mondays 10:00", "每周一 10:00"), "0 10 * * 1"),
                    (t("1st of month 09:00", "每月 1 号 09:00"), "0 9 1 * *"),
                ];
                col()
                    .gap_2()
                    .child(
                        Input::new(&editor.cron_expr)
                            .h(px(ACTION_HEIGHT))
                            .aria_label(t("Cron expression", "Cron 表达式")),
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
                    tf!("Target · {}", "执行目标 · {}", kind.label()),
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
                            tf!(
                                "Scheduled task agent · {}",
                                "定时任务智能体 · {}",
                                agent.name()
                            ),
                            cx,
                        )
                        .px(px(9.))
                        .gap(px(5.))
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
                    .child(
                        col()
                            .gap_1p5()
                            .child(hint(t("Agent", "智能体"), cx))
                            .child(agent_pills),
                    )
                    .child(self.schedule_model_field(cx))
                    .child(
                        Checkbox::new("schedule-agent-reuse")
                            .label(t(
                                "Reuse the same session each run (otherwise create a new one)",
                                "每次触发复用同一个会话（否则每次新建会话）",
                            ))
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
                        .label(t(
                            "Reuse the same session each run (otherwise create a new one)",
                            "每次触发复用同一个会话（否则每次新建会话）",
                        ))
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
            t(
                "Task Prompt (leave blank to use Bot's default prompt)",
                "任务提示词（留空则沿用 Bot 默认提示词）",
            )
        } else {
            t("Task Prompt", "任务提示词")
        };

        col()
            .gap_3()
            .px_5()
            .py_4()
            .child(div().pr_8().child(heading(if editing.is_some() {
                t("Edit Scheduled Task", "编辑定时任务")
            } else {
                t("New Scheduled Task", "新建定时任务")
            })))
            .child(
                col()
                    .gap_1p5()
                    .child(hint(t("Task Name", "任务名称"), cx))
                    .child(
                        Input::new(&editor.name)
                            .h(px(ACTION_HEIGHT))
                            .aria_label(t("Task Name", "任务名称")),
                    ),
            )
            .child(
                col()
                    .gap_2()
                    .child(hint(t("Schedule", "触发计划"), cx))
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
                    .child(hint(t("Target", "执行目标"), cx))
                    .child(target_tabs)
                    .child(target_controls),
            )
            .child(
                col().gap_1p5().child(hint(prompt_hint, cx)).child(
                    Textarea::new(&editor.prompt)
                        .aria_label(t("Task Prompt", "任务提示词"))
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
                            .label(t("Enable this scheduled task", "启用此定时任务"))
                            .checked(editor.enabled)
                            .on_change(cx.listener(|s, checked, _, cx| {
                                s.schedule_editor.enabled = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("schedule-catch-up")
                            .label(t(
                                "Run once on next launch if missed",
                                "错过计划时下次打开补跑一次",
                            ))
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
                            .h(px(ACTION_HEIGHT))
                            .label(t("Cancel", "取消"))
                            .cursor_pointer()
                            .on_click(cx.listener(|s, _, w, cx| s.click(Click::Cancel, w, cx))),
                    )
                    .child(
                        Button::new("schedule-save")
                            .primary()
                            .h(px(ACTION_HEIGHT))
                            .label(if editing.is_some() {
                                t("Save Changes", "保存修改")
                            } else {
                                t("Create Task", "创建定时任务")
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
                t("Loading…", "读取中…")
            } else {
                t("Select Model", "选择模型")
            })
            .accessibility_label(t("Select scheduled task model", "选择定时任务模型"))
            .dropdown_caret(true)
            .disabled(self.is_processing() || loading)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                menu = menu.scrollable(true).max_h(px(260.));
                let current = model.read(cx).value();
                let input = model.clone();
                menu = menu.item(
                    PopupMenuItem::new(t("Use default model", "跟随默认模型"))
                        .checked(current.is_empty())
                        .on_click(move |_, w, cx| input.update(cx, |i, cx| i.set_value("", w, cx))),
                );
                if choices.is_empty() {
                    return menu.label(t(
                        "Connect this agent to select a model, or enter a model ID directly",
                        "连接此智能体后可选择模型，也可直接输入 ID",
                    ));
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
        col()
            .gap_1p5()
            .child(hint(t("Model (optional)", "模型（可选）"), cx))
            .child(
                row()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.schedule_editor.model)
                                .h(px(ACTION_HEIGHT))
                                .aria_label(t("Model override", "指定模型")),
                        ),
                    )
                    .child(menu),
            )
    }

    fn schedule_workspace_picker(&self, cx: &Context<Self>) -> Div {
        let current = self.schedule_editor.workspace_id.clone();
        let current_label = if current == "scratch" {
            t("Unbound (standalone)", "不绑定工作区（独立运行）").into()
        } else {
            self.view.library.workspace_display_label(&current)
        };
        let mut options: Vec<(String, String)> = vec![(
            "scratch".into(),
            t("Unbound (standalone)", "不绑定工作区（独立运行）").into(),
        )];
        for project in self.view.library.projects.iter().filter(|p| !p.scratch) {
            for ws in &project.workspaces {
                options.push((ws.id.clone(), format!("{} / {}", project.name(), ws.name)));
            }
        }
        let weak = cx.weak_entity();
        col()
            .gap_1p5()
            .child(hint(t("Workspace (optional)", "绑定工作区（可选）"), cx))
            .child(
                Button::new("schedule-workspace-picker")
                    .w_full()
                    .h(px(ACTION_HEIGHT))
                    .dropdown_caret(true)
                    .label(current_label)
                    .accessibility_label(t("Select scheduled task workspace", "选择定时任务工作区"))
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
            .map(|b| tf!("{} ({})", "{}（{}）", b.name, b.agent.name()))
            .unwrap_or_else(|| t("Select a Bot", "请选择 Bot").into());
        let bots: Vec<(Uuid, String)> = self
            .view
            .library
            .global_bots
            .iter()
            .map(|b| (b.id, tf!("{} ({})", "{}（{}）", b.name, b.agent.name())))
            .collect();
        let weak = cx.weak_entity();
        col()
            .gap_1p5()
            .child(hint(t("Target Bot", "目标 Bot"), cx))
            .child(
                Button::new("schedule-bot-picker")
                    .w_full()
                    .h(px(ACTION_HEIGHT))
                    .dropdown_caret(true)
                    .label(current_label)
                    .accessibility_label(t("Select scheduled task Bot", "选择定时任务 Bot"))
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                        menu = menu.scrollable(true).max_h(px(260.));
                        if bots.is_empty() {
                            return menu.label(t(
                                "No global Bots yet — create one in the sidebar first",
                                "暂无全局 Bot，请先在左栏创建 Bot",
                            ));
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
                    tf!("Chat · {}", "对话 · {}", s.name)
                } else {
                    format!("{} / {} · {}", p.name(), ws.name, s.name)
                }
            })
            .unwrap_or_else(|| t("Select an existing session", "请选择已有会话").into());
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
                                tf!("Chat · {}", "对话 · {}", s.name)
                            } else {
                                format!("{} / {} · {}", p.name(), ws.name, s.name)
                            };
                            (s.slug.clone(), label)
                        })
                })
            })
            .collect();
        let weak = cx.weak_entity();
        col()
            .gap_1p5()
            .child(hint(t("Target Session", "目标会话"), cx))
            .child(
                Button::new("schedule-session-picker")
                    .w_full()
                    .h(px(ACTION_HEIGHT))
                    .dropdown_caret(true)
                    .label(current_label)
                    .accessibility_label(t("Select target session", "选择目标会话"))
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                        menu = menu.scrollable(true).max_h(px(260.));
                        if sessions.is_empty() {
                            return menu.label(t("No available sessions", "暂无可用会话"));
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
            .map(|(ws, g)| {
                format!(
                    "{} · {}",
                    g.name,
                    self.view.library.workspace_display_label(&ws.id)
                )
            })
            .unwrap_or_else(|| t("Select a target group chat", "请选择目标群聊").into());
        let groups: Vec<(Uuid, String)> = self
            .view
            .library
            .ordered_groups()
            .into_iter()
            .map(|(p, ws, g)| {
                let loc = if p.scratch {
                    t("Standalone Chat", "独立对话").to_owned()
                } else {
                    format!("{} / {}", p.name(), ws.name)
                };
                (g.id, format!("{} · {loc}", g.name))
            })
            .collect();
        let weak = cx.weak_entity();
        col()
            .gap_1p5()
            .child(hint(t("Target Group Chat", "目标群聊"), cx))
            .child(
                Button::new("schedule-group-picker")
                    .w_full()
                    .h(px(ACTION_HEIGHT))
                    .dropdown_caret(true)
                    .label(current_label)
                    .accessibility_label(t("Select target group chat", "选择目标群聊"))
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                        menu = menu.scrollable(true).max_h(px(260.));
                        if groups.is_empty() {
                            return menu.label(t(
                                "No group chats yet — create one in the sidebar first",
                                "暂无群聊，请先在左栏创建群聊",
                            ));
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

fn schedule_card_expanded(
    collapsed_schedules: &HashSet<Uuid>,
    task_id: Uuid,
    has_sessions: bool,
    force_expand: bool,
) -> bool {
    force_expand || (has_sessions && !collapsed_schedules.contains(&task_id))
}

#[cfg(test)]
mod tests {
    use super::acp_chat::ScheduledSessionConfig;
    use super::runtime::scheduled_config;
    use super::*;
    use crate::schedule::{Catalog, ScheduleStore};
    use crate::schedule_commands::ScheduleCatalog;
    use crate::store::{SessionLaunch, Store};
    use ::core::prelude::v1::test;

    #[gpui::test]
    fn schedule_cli_retries_after_failed_write(cx: &mut gpui::TestAppContext) {
        use clap::Parser;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let mut store = Store::open(data.clone()).unwrap();
        store.new_session(0, 0, Agent::CodexChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.view.library = store.library;
            ws.ui_state_dir = data.clone();
            ws.schedules = crate::schedule::Runtime::load(&data);
            ws
        });
        let save = || {
            let args = cli::Arguments::try_parse_from([
                "yi",
                "schedule",
                "save",
                "--name",
                "巡检",
                "--every",
                "60",
                "--session",
                &slug,
                "--text",
                "检查构建",
            ])
            .unwrap();
            let cli::Command::Schedule { action } = args.command else {
                unreachable!()
            };
            action
        };
        let path = ScheduleStore::file_path(&data);
        std::fs::create_dir(&path).unwrap();
        workspace.update_in(cx, |ws, w, cx| {
            let error = ws
                .handle_cli_schedule_action(save(), None, w, cx)
                .unwrap_err();
            assert!(error.to_string().contains("Failed to save schedule file"));
            assert!(ws.schedules.store.tasks().is_empty());

            std::fs::remove_dir(&path).unwrap();
            let saved = ws.handle_cli_schedule_action(save(), None, w, cx).unwrap();
            let id = serde_json::from_value(saved["id"].clone()).unwrap();
            let loaded = ScheduleStore::load(&data);
            assert_eq!(loaded.tasks().len(), 1);
            assert!(loaded.get(id).unwrap().enabled);
        });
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
                ..Default::default()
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

        let catalog = ScheduleCatalog {
            library: &store.library,
            can_use: |_: Agent| true,
        };
        let info = catalog.session("sched-bot-1").unwrap();
        assert!(info.matches("scratch", bot.agent, Some(bot.id)));
        bot.agent = Agent::AntigravityChat;
        assert!(!info.matches("scratch", bot.agent, Some(bot.id)));
        assert!(!info.matches("scratch", Agent::CodexChat, None));
        let info = catalog.session("sched-agent-1").unwrap();
        assert!(info.matches("scratch", Agent::CodexChat, None));
        assert!(!info.matches("scratch", Agent::AntigravityChat, None));

        // Config resolution merges explicit overrides with ChatDefaults
        let mut defaults = settings::ChatDefaults::default();
        defaults.default_models.insert(
            settings::provider_config_key(Agent::CodexChat).to_owned(),
            "default-codex".into(),
        );
        defaults.default_thought_level = DefaultThoughtLevel::Medium;
        defaults.default_full_access = true;

        let bot_target = ScheduleTarget::Bot {
            workspace_id: "scratch".into(),
            bot_id,
            reuse_session: true,
        };
        let agent_target = |model| ScheduleTarget::Agent {
            workspace_id: "scratch".into(),
            agent: Agent::CodexChat,
            reuse_session: true,
            model,
        };
        let config = |store: &Store, target: &ScheduleTarget| {
            let (agent, steps) = store.library.scheduled_defaults(target, &defaults).unwrap();
            assert_eq!(agent, Agent::CodexChat);
            scheduled_config(steps)
        };
        bot.agent = Agent::CodexChat;
        assert_eq!(
            config(&store, &bot_target),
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
        store.save_global_bot(bot)?;
        assert_eq!(
            config(&store, &bot_target),
            ScheduledSessionConfig {
                model: Some("default-codex".into()),
                effort: DefaultThoughtLevel::Medium,
                fast: Some(false),
                full_access: true,
            }
        );

        assert_eq!(
            config(&store, &agent_target(Some("  gpt-5.3  ".into()))),
            ScheduledSessionConfig {
                model: Some("gpt-5.3".into()),
                effort: DefaultThoughtLevel::Medium,
                fast: None,
                full_access: true,
            }
        );
        assert_eq!(
            config(&store, &agent_target(None)),
            ScheduledSessionConfig {
                model: Some("default-codex".into()),
                effort: DefaultThoughtLevel::Medium,
                fast: None,
                full_access: true,
            }
        );

        Ok(())
    }

    #[::core::prelude::v1::test]
    fn schedule_card_expands_sessions_by_default_and_respects_manual_collapse() {
        let task_id = Uuid::new_v4();
        let mut collapsed = HashSet::new();

        // With sessions and no manual collapse, expanded by default
        assert!(schedule_card_expanded(&collapsed, task_id, true, false));
        // Without sessions, not expanded
        assert!(!schedule_card_expanded(&collapsed, task_id, false, false));

        // After manual collapse, hidden unless search forces expansion
        collapsed.insert(task_id);
        assert!(!schedule_card_expanded(&collapsed, task_id, true, false));
        assert!(schedule_card_expanded(&collapsed, task_id, true, true));

        // After un-collapsing, expanded again
        collapsed.remove(&task_id);
        assert!(schedule_card_expanded(&collapsed, task_id, true, false));
    }
}
