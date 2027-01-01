use crate::cli;
use crate::i18n::t;
use crate::{
    agent::Agent,
    schedule::{
        Catalog, ScheduleDraft, ScheduleStore, ScheduleTarget, ScheduleTrigger, ScheduledTask,
        SessionInfo, parse_hhmm, parse_weekdays,
    },
    session_config::{DefaultConfigStep, default_steps},
    session_settings::ChatDefaults,
    store::Library,
};
use anyhow::{Context, Result, bail, ensure};
use chrono::Local;
use serde_json::{Value, json};
use std::collections::VecDeque;
use uuid::Uuid;

pub struct ScheduleCatalog<'a, F> {
    pub library: &'a Library,
    pub can_use: F,
}

impl<F: Fn(Agent) -> bool> Catalog for ScheduleCatalog<'_, F> {
    fn has_workspace(&self, id: &str) -> bool {
        self.library.workspace_by_id(id).is_some()
    }

    fn session(&self, slug: &str) -> Option<SessionInfo<'_>> {
        let (_, workspace, session) = self.library.session_workspace(slug)?;
        Some(SessionInfo {
            workspace: &workspace.id,
            agent: session.agent,
            bot: session.bot_id,
            archived: session.archived,
            group_member: session.is_group_member(),
            draft: session.can_configure(),
        })
    }

    fn bot(&self, id: Uuid, delegated: bool) -> Result<(Agent, &str)> {
        let bot = self.library.global_bot(id).context(t(
            "Target bot does not exist or has been deleted",
            "目标 Bot 不存在或已被删除",
        ))?;
        ensure!(
            !delegated || !bot.defaults.extensions.tools.contains("fleet"),
            yi_session::ErrorCode::Forbidden.message(t(
                "A delegated schedule cannot run a Bot with the fleet tool group",
                "跨机派单计划不能运行挂载了 fleet 工具组的 Bot",
            ))
        );
        Ok((bot.agent, &bot.prompt))
    }

    fn can_use(&self, agent: Agent) -> bool {
        (self.can_use)(agent)
    }
}

pub enum Outcome {
    Read(Value),
    Saved(ScheduledTask),
    Toggled(ScheduledTask),
    Deleted(ScheduledTask),
    Run { id: Uuid, run_id: Uuid },
}

impl Outcome {
    pub fn response(self, store: &ScheduleStore, library: &Library) -> Value {
        match self {
            Self::Read(value) => value,
            Self::Saved(task) => library.schedule_detail_json(&task, 5),
            Self::Toggled(task) => library.schedule_summary_json(&task),
            Self::Deleted(task) => json!({"deleted": true, "id": task.id, "name": task.name}),
            Self::Run { id, run_id } => {
                let run = store
                    .get(id)
                    .and_then(|task| task.runs.iter().find(|r| r.id == run_id));
                json!({ "id": id, "run_id": run_id, "queued": run.is_none(), "run": run })
            }
        }
    }
}

pub fn execute(
    store: &mut ScheduleStore,
    library: &Library,
    provider_enabled: impl Fn(Agent) -> bool,
    action: cli::Schedule,
    sender: Option<&str>,
) -> Result<Outcome> {
    use cli::Schedule as S;
    store.ensure_loaded()?;
    Ok(match action {
        S::List { enabled } => Outcome::Read(Value::Array(
            store
                .tasks()
                .iter()
                .filter(|task| !enabled || task.enabled)
                .map(|task| library.schedule_summary_json(task))
                .collect(),
        )),
        S::Show { id, limit } => {
            let task = store.get(id).with_context(|| {
                crate::tf!("Scheduled task not found: {id}", "找不到定时任务 {id}")
            })?;
            Outcome::Read(library.schedule_detail_json(task, limit.clamp(1, 50)))
        }
        S::Save(args) => {
            let draft = build_draft(store, library, *args, sender)?;
            Outcome::Saved(save(store, library, provider_enabled, draft, sender)?)
        }
        S::Enable { id } | S::Disable { id } => {
            let saved = store.set_enabled(id, matches!(action, S::Enable { .. }), Local::now())?;
            Outcome::Toggled(saved)
        }
        S::Run { id } => Outcome::Run {
            id,
            run_id: store.enqueue_manual(id, Local::now())?,
        },
        S::Delete { id, confirm } => {
            ensure!(
                confirm,
                t(
                    "Please confirm scheduled task deletion with --confirm",
                    "请使用 --confirm 确认删除定时任务"
                )
            );
            Outcome::Deleted(store.delete(id)?)
        }
    })
}

pub fn save(
    store: &mut ScheduleStore,
    library: &Library,
    provider_enabled: impl Fn(Agent) -> bool,
    draft: ScheduleDraft,
    sender: Option<&str>,
) -> Result<ScheduledTask> {
    store.ensure_loaded()?;
    library.validate_schedule_target(&draft.target, sender, provider_enabled)?;
    store.upsert(draft, Local::now())
}

fn build_draft(
    store: &ScheduleStore,
    library: &Library,
    args: cli::ScheduleSaveArgs,
    sender: Option<&str>,
) -> Result<ScheduleDraft> {
    let cli::ScheduleSaveArgs {
        id,
        delegated,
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
    } = args;
    let existing = id
        .map(|id| {
            store.get(id).with_context(|| {
                crate::tf!("Scheduled task not found: {id}", "找不到定时任务 {id}")
            })
        })
        .transpose()?;
    let trigger = build_cli_trigger(
        once,
        every,
        daily,
        weekly,
        cron,
        existing.map(|t| &t.trigger),
    )?;
    let target = build_cli_schedule_target(
        library,
        workspace,
        agent,
        model,
        bot,
        session,
        group,
        reuse_session,
        existing.map(|t| &t.target),
        sender,
    )?;
    Ok(ScheduleDraft {
        id,
        delegated,
        name: name
            .or_else(|| existing.map(|t| t.name.clone()))
            .context(t(
                "Please specify a task name with --name",
                "请通过 --name 指定任务名称",
            ))?,
        enabled: enabled.unwrap_or_else(|| existing.is_none_or(|t| t.enabled)),
        trigger,
        target,
        prompt: text
            .or_else(|| existing.map(|t| t.prompt.clone()))
            .unwrap_or_default(),
        catch_up: catch_up.unwrap_or_else(|| existing.is_some_and(|t| t.catch_up)),
    })
}

impl Library {
    pub fn scheduled_defaults(
        &self,
        target: &ScheduleTarget,
        defaults: &ChatDefaults,
    ) -> Option<(Agent, VecDeque<DefaultConfigStep>)> {
        let (agent, model, bot) = match target {
            ScheduleTarget::Agent { agent, model, .. } => (*agent, model.as_deref(), None),
            ScheduleTarget::Bot { bot_id, .. } => {
                let bot = self.global_bot(*bot_id)?;
                (bot.agent, None, Some(bot))
            }
            ScheduleTarget::Session { .. } | ScheduleTarget::Group { .. } => return None,
        };
        let mut steps = default_steps(agent, defaults, bot, false);
        if let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) {
            steps.retain(|step| !matches!(step, DefaultConfigStep::Model(_)));
            steps.push_front(DefaultConfigStep::Model(model.to_owned()));
        }
        Some((agent, steps))
    }

    fn validate_schedule_target(
        &self,
        target: &ScheduleTarget,
        sender: Option<&str>,
        enabled: impl Fn(Agent) -> bool,
    ) -> Result<()> {
        match target {
            ScheduleTarget::Agent {
                workspace_id,
                agent,
                ..
            } => {
                self.workspace_by_id(workspace_id).with_context(|| {
                    crate::tf!(
                        "Target workspace not found: {workspace_id}",
                        "找不到目标工作区：{workspace_id}"
                    )
                })?;
                ensure!(
                    enabled(*agent),
                    crate::tf!(
                        "Provider {} is not enabled",
                        "供应商 {} 未启用",
                        agent.name()
                    )
                );
            }
            ScheduleTarget::Bot {
                workspace_id,
                bot_id,
                ..
            } => {
                self.workspace_by_id(workspace_id).with_context(|| {
                    crate::tf!(
                        "Target workspace not found: {workspace_id}",
                        "找不到目标工作区：{workspace_id}"
                    )
                })?;
                let bot = self.global_bot(*bot_id).with_context(|| {
                    crate::tf!("Bot not found: {bot_id}", "找不到 Bot：{bot_id}")
                })?;
                ensure!(
                    enabled(bot.agent),
                    crate::tf!(
                        "Bot's provider {} is not enabled",
                        "Bot 关联的供应商 {} 未启用",
                        bot.agent.name()
                    )
                );
            }
            ScheduleTarget::Session { session_id } => {
                let (_, _, session) = self.session_workspace(session_id).with_context(|| {
                    crate::tf!(
                        "Target session not found: {session_id}",
                        "找不到目标会话：{session_id}"
                    )
                })?;
                ensure!(
                    !session.archived,
                    t(
                        "Target session is archived; restore it or choose another target",
                        "目标会话已归档，请先恢复或更换目标"
                    )
                );
                ensure!(
                    !session.is_group_member(),
                    t(
                        "Select the corresponding group chat instead of a group member session",
                        "群成员会话请改为选择对应群聊"
                    )
                );
            }
            ScheduleTarget::Group { group_id } => {
                if let Some(slug) = sender
                    && let Some(own) = self.member_group(slug)
                {
                    ensure!(
                        own.id == *group_id,
                        t(
                            "A managed session can only configure scheduled tasks for its own group chat",
                            "托管会话只能为所在群聊配置群聊定时任务"
                        )
                    );
                }
                self.group(*group_id).with_context(|| {
                    crate::tf!(
                        "Target group chat not found: {group_id}",
                        "找不到目标群聊：{group_id}"
                    )
                })?;
            }
        }
        Ok(())
    }

    pub fn schedule_target_label(&self, target: &ScheduleTarget) -> String {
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
                    parts.push(t("Reuse session", "复用会话").into());
                }
                parts.join(" · ")
            }
            ScheduleTarget::Bot {
                workspace_id,
                bot_id,
                reuse_session,
            } => {
                let bot_name = self
                    .global_bot(*bot_id)
                    .map_or_else(|| t("Deleted Bot", "已删除的 Bot"), |b| b.name.as_str());
                let ws_label = self.workspace_display_label(workspace_id);
                if *reuse_session {
                    crate::tf!(
                        "Bot \"{bot_name}\" · {ws_label} · Reuse session",
                        "Bot「{bot_name}」 · {ws_label} · 复用会话"
                    )
                } else {
                    crate::tf!(
                        "Bot \"{bot_name}\" · {ws_label}",
                        "Bot「{bot_name}」 · {ws_label}"
                    )
                }
            }
            ScheduleTarget::Session { session_id } => {
                let name = self
                    .session_workspace(session_id)
                    .map(|(_, _, s)| s.name.as_str())
                    .unwrap_or_else(|| t("Deleted session", "已删除的会话"));
                crate::tf!("Session \"{name}\"", "会话「{name}」")
            }
            ScheduleTarget::Group { group_id } => {
                let name = self
                    .group(*group_id)
                    .map(|(_, g)| g.name.as_str())
                    .unwrap_or_else(|| t("Deleted group", "已删除的群聊"));
                crate::tf!("Group \"{name}\"", "群聊「{name}」")
            }
        }
    }

    pub fn workspace_display_label(&self, workspace_id: &str) -> String {
        if workspace_id == "scratch" {
            return t("No workspace", "不绑定工作区").into();
        }
        for project in self.projects.iter().filter(|p| !p.scratch) {
            if let Some(ws) = project.workspaces.iter().find(|w| w.id == workspace_id) {
                return format!("{} / {}", project.name(), ws.name);
            }
        }
        crate::tf!("Workspace ({workspace_id})", "工作区({workspace_id})")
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
        t(
            "Specify at most one of --once, --every, --daily, --weekly, or --cron",
            "--once、--every、--daily、--weekly 和 --cron 只能指定其中一项"
        )
    );
    if let Some(at) = once {
        return Ok(ScheduleTrigger::Once { at });
    }
    if let Some(every_minutes) = every {
        return Ok(ScheduleTrigger::Interval { every_minutes });
    }
    if let Some(hhmm) = daily {
        let (hour, minute) = parse_hhmm(&hhmm)?;
        return Ok(ScheduleTrigger::Daily { hour, minute });
    }
    if let Some(spec) = weekly {
        let (days_str, time_str) = spec.split_once('@').with_context(|| {
            crate::tf!(
                "--weekly must use \"weekdays@HH:MM\" format, e.g. 1,3,5@09:30 (got \"{spec}\")",
                "--weekly 格式应为「星期@HH:MM」，例如 1,3,5@09:30（实际为「{spec}」）"
            )
        })?;
        let days = parse_weekdays(days_str)?;
        let (hour, minute) = parse_hhmm(time_str)?;
        return Ok(ScheduleTrigger::Weekly { days, hour, minute });
    }
    if let Some(expression) = cron {
        return Ok(ScheduleTrigger::Cron { expression });
    }
    existing.cloned().context(t(
        "Please specify a trigger rule: --once, --every, --daily, --weekly, or --cron",
        "请指定触发规则：--once、--every、--daily、--weekly 或 --cron",
    ))
}

pub fn resolve_default_schedule_workspace(library: &Library, sender: Option<&str>) -> String {
    if let Some(slug) = sender
        && let Some((_, workspace, _)) = library.session_workspace(slug)
    {
        return workspace.id.clone();
    }
    "scratch".into()
}

#[allow(clippy::too_many_arguments)]
fn build_cli_schedule_target(
    library: &Library,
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
        t(
            "Specify at most one of --agent, --bot, --session, or --group",
            "--agent、--bot、--session 和 --group 只能指定其中一项"
        )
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
    bail!(t(
        "Please specify a target: --agent, --bot, --session, or --group",
        "请指定执行目标：--agent、--bot、--session 或 --group"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        schedule::Delivery,
        store::{Checkout, SessionLaunch, Store},
    };

    #[test]
    fn delegated_bot_rechecks_live_tools_when_a_due_run_resumes() -> Result<()> {
        use crate::schedule::{Action, Preparation};
        use crate::store::Bot;
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path().to_owned())?;
        let mut bot = Bot {
            id: Uuid::new_v4(),
            name: "巡检".into(),
            agent: Agent::CodexChat,
            prompt: "检查构建".into(),
            defaults: Default::default(),
            avatar: None,
        };
        store.save_global_bot(bot.clone())?;
        let mut schedules = ScheduleStore::load(dir.path());
        let now = Local::now();
        let mut draft = ScheduleDraft {
            id: None,
            delegated: true,
            name: "巡检".into(),
            enabled: true,
            trigger: ScheduleTrigger::Interval { every_minutes: 1 },
            target: ScheduleTarget::Bot {
                workspace_id: "scratch".into(),
                bot_id: bot.id,
                reuse_session: false,
            },
            prompt: String::new(),
            catch_up: false,
        };
        let task = schedules.upsert(draft.clone(), now)?;
        draft.delegated = false;
        draft.id = Some(task.id);
        assert!(schedules.upsert(draft, now)?.delegated);
        let mut schedules = ScheduleStore::load(dir.path());
        schedules.poll(now)?;
        assert_eq!(
            schedules.poll(now + chrono::Duration::minutes(1))?,
            [task.id]
        );
        let schedules = ScheduleStore::load(dir.path());
        let mut queues = store.open_message_queues()?;
        let catalog = ScheduleCatalog {
            library: &store.library,
            can_use: |_: Agent| true,
        };
        assert!(
            matches!(schedules.dispatch_next(&catalog, &mut queues, None)?,
            Action::Prepare(Preparation::RunBot {bot_id, ..}) if bot_id == bot.id)
        );
        bot.defaults.extensions.tools.insert("fleet".into());
        store.save_global_bot(bot.clone())?;
        let catalog = ScheduleCatalog {
            library: &store.library,
            can_use: |_: Agent| true,
        };
        assert!(catalog.bot(bot.id, false).is_ok());
        let denied = schedules
            .dispatch_next(&catalog, &mut queues, None)
            .unwrap_err();
        assert_eq!(
            yi_session::CommandError::from_error(&denied).code,
            yi_session::ErrorCode::Forbidden
        );
        Ok(())
    }

    #[test]
    fn manual_run_response_reports_the_persisted_record() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path().to_owned())?;
        store.create_session(
            "scratch",
            "target".into(),
            "目标会话".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;
        let library = &store.library;
        let mut schedules = ScheduleStore::load(dir.path());
        let task = save(
            &mut schedules,
            library,
            |_| true,
            ScheduleDraft {
                id: None,
                delegated: false,
                name: "巡检".into(),
                enabled: false,
                trigger: ScheduleTrigger::Interval { every_minutes: 60 },
                target: ScheduleTarget::Session {
                    session_id: "target".into(),
                },
                prompt: "检查构建".into(),
                catch_up: false,
            },
            None,
        )?;
        let Outcome::Run { id, run_id } = execute(
            &mut schedules,
            library,
            |_| true,
            cli::Schedule::Run { id: task.id },
            None,
        )?
        else {
            panic!("应返回执行回执");
        };
        let response =
            |schedules: &ScheduleStore| Outcome::Run { id, run_id }.response(schedules, library);
        assert_eq!(response(&schedules)["queued"], json!(true));

        let path = ScheduleStore::file_path(dir.path());
        let backup = dir.path().join("saved.json");
        std::fs::rename(&path, &backup)?;
        std::fs::create_dir(&path)?;
        assert!(
            schedules
                .complete(run_id, Ok(Delivery::Session("target".into())))
                .is_err()
        );
        assert_eq!(response(&schedules)["queued"], json!(true));
        assert!(response(&schedules)["run"].is_null());

        std::fs::remove_dir(&path)?;
        std::fs::rename(&backup, &path)?;
        let mut schedules = ScheduleStore::load(dir.path());
        let completed = schedules.complete(run_id, Ok(Delivery::Session("target".into())))?;
        let receipt = response(&schedules);
        assert_eq!(receipt["queued"], json!(false));
        assert_eq!(receipt["run"], json!(completed.run));
        let detail = execute(
            &mut schedules,
            library,
            |_| true,
            cli::Schedule::Show { id, limit: 1 },
            None,
        )?
        .response(&schedules, library);
        assert_eq!(detail["runs"][0], receipt["run"]);
        Ok(())
    }

    #[test]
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
}
