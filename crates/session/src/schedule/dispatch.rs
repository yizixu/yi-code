use super::{
    Agent, MAX_NAME_CHARS, RunSource, RunStatus, ScheduleRun, ScheduleStore, ScheduleTarget,
    ScheduledTask,
};
use crate::MessageQueues;
use crate::i18n::t;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// 只暴露分发所需的工作区信息，宿主负责管理工作区、会话和供应商。
pub trait Catalog {
    fn has_workspace(&self, id: &str) -> bool;
    fn session(&self, slug: &str) -> Option<SessionInfo<'_>>;
    fn bot(&self, id: Uuid, delegated: bool) -> Result<(Agent, &str)>;
    fn can_use(&self, agent: Agent) -> bool;
}

pub struct SessionInfo<'a> {
    pub workspace: &'a str,
    pub agent: Agent,
    pub bot: Option<Uuid>,
    pub archived: bool,
    pub group_member: bool,
    pub draft: bool,
}

impl SessionInfo<'_> {
    pub fn matches(&self, workspace: &str, agent: Agent, bot: Option<Uuid>) -> bool {
        !self.archived
            && !self.group_member
            && self.workspace == workspace
            && self.agent == agent
            && self.bot == bot
    }
}

/// 触发时冻结目标和指令。排队期间修改任务只会影响后续触发。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingRun {
    pub id: Uuid,
    pub task_id: Uuid,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    delegated: bool,
    pub name: String,
    pub target: ScheduleTarget,
    prompt: String,
    source: RunSource,
    started_at: DateTime<Local>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Preparation {
    Create {
        workspace: String,
        slug: String,
        title: String,
        agent: Agent,
    },
    RunBot {
        workspace: String,
        slug: String,
        bot_id: Uuid,
    },
    CommitDraft(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Prepare(Preparation),
    Configure {
        slug: String,
        model: String,
    },
    Group {
        group_id: Uuid,
        text: String,
    },
    Queued {
        slug: String,
        wake: bool,
        reused: bool,
    },
    Recorded(String),
}

pub enum Delivery {
    Session(String),
    Group(Uuid),
}

impl PendingRun {
    pub(super) fn new(
        task: &ScheduledTask,
        source: RunSource,
        started_at: DateTime<Local>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            task_id: task.id,
            delegated: task.delegated,
            name: task.name.clone(),
            target: task.target.clone(),
            prompt: task.prompt.clone(),
            source,
            started_at,
        }
    }

    fn title(&self, reuse: bool) -> String {
        if reuse {
            return self.name.clone();
        }
        let suffix = self.started_at.format(" · %m-%d %H:%M").to_string();
        let name: String = self
            .name
            .chars()
            .take(MAX_NAME_CHARS - suffix.chars().count())
            .collect();
        name + &suffix
    }

    pub(super) fn finish(&self, result: Result<Delivery>) -> ScheduleRun {
        let mut run = ScheduleRun {
            id: self.id,
            started_at: self.started_at.to_rfc3339(),
            source: self.source,
            status: RunStatus::Launched,
            session_id: None,
            group_id: None,
            round_id: None,
            message_id: None,
            detail: String::new(),
        };
        match result {
            Ok(Delivery::Session(slug)) => {
                run.session_id = Some(slug);
                run.message_id = Some(self.id.to_string());
                run.detail = match &self.target {
                    ScheduleTarget::Agent { agent, .. } => {
                        crate::tf!(
                            "Delivered message to {} session",
                            "已向 {} 会话投递消息",
                            agent.name()
                        )
                    }
                    ScheduleTarget::Bot { .. } => {
                        t("Delivered message to bot session", "已向 Bot 会话投递消息").into()
                    }
                    _ => t(
                        "Delivered message to target session",
                        "已向目标会话投递消息",
                    )
                    .into(),
                };
            }
            Ok(Delivery::Group(id)) => {
                run.group_id = Some(id);
                run.round_id = Some(self.id);
                run.detail = t("Delivered message to target group", "已向目标群聊投递消息").into();
            }
            Err(error) => {
                run.status = RunStatus::Failed;
                run.detail = format!("{error:#}");
            }
        }
        run
    }
}

impl ScheduleStore {
    /// 创建或配置成功后以更新后的目录继续驱动同一项，写入回执后只补执行记录。
    pub fn dispatch_next(
        &self,
        catalog: &impl Catalog,
        queues: &mut MessageQueues,
        configured: Option<&str>,
    ) -> Result<Action> {
        ensure!(
            self.unwritten_run.is_none(),
            "{}",
            t(
                "Scheduled task already has an unsaved run result",
                "定时任务已有待保存的执行结果"
            )
        );
        let run = self
            .pending()
            .context(t("No pending scheduled task", "没有待执行的定时任务"))?;
        if let Some(slug) = queues.scheduled_target(run.id) {
            return Ok(Action::Recorded(slug.to_owned()));
        }
        let mut text = run.prompt.trim();
        let (workspace, agent, bot, reuse, model) = match &run.target {
            ScheduleTarget::Group { group_id } => {
                ensure!(
                    !text.is_empty(),
                    "{}",
                    t(
                        "Prompt for a group schedule cannot be empty",
                        "群聊定时任务的提示词不能为空"
                    )
                );
                return Ok(Action::Group {
                    group_id: *group_id,
                    text: text.into(),
                });
            }
            ScheduleTarget::Session { session_id } => {
                let session = catalog.session(session_id).context(t(
                    "Target session does not exist or has been deleted",
                    "目标会话不存在或已被删除",
                ))?;
                ensure!(
                    !session.archived,
                    "{}",
                    t(
                        "Target session is archived; restore it or choose another target",
                        "目标会话已归档，请先恢复或更换目标"
                    )
                );
                ensure!(
                    !session.group_member,
                    "{}",
                    t(
                        "For a group member session, target its group instead",
                        "群成员会话请改为指向对应群聊"
                    )
                );
                ensure!(
                    catalog.can_use(session.agent),
                    "{}",
                    crate::tf!(
                        "Provider {} is currently disabled or unavailable",
                        "供应商 {} 当前未启用或不可用",
                        session.agent.name()
                    )
                );
                if session.draft {
                    ensure!(
                        queues.get(session_id).is_none(),
                        "{}",
                        t(
                            "Target draft session already has a pending task",
                            "目标临时会话已有待发任务"
                        )
                    );
                    return Ok(Action::Prepare(Preparation::CommitDraft(
                        session_id.clone(),
                    )));
                }
                return run.enqueue(queues, session_id, text, false);
            }
            ScheduleTarget::Agent {
                workspace_id,
                agent,
                reuse_session,
                model,
            } => (workspace_id, *agent, None, *reuse_session, model.as_deref()),
            ScheduleTarget::Bot {
                workspace_id,
                bot_id,
                reuse_session,
            } => {
                let (agent, prompt) = catalog.bot(*bot_id, run.delegated)?;
                if text.is_empty() {
                    text = prompt.trim();
                }
                ensure!(
                    !text.is_empty(),
                    "{}",
                    t(
                        "Both the task prompt and the bot's default prompt are empty",
                        "任务提示词与 Bot 默认提示词均为空"
                    )
                );
                (workspace_id, agent, Some(*bot_id), *reuse_session, None)
            }
        };
        ensure!(
            catalog.has_workspace(workspace),
            "{}",
            t(
                "Target workspace does not exist or has been deleted",
                "目标工作区不存在或已被删除"
            )
        );
        ensure!(
            catalog.can_use(agent),
            "{}",
            crate::tf!(
                "Provider {} is currently disabled or unavailable",
                "供应商 {} 当前未启用或不可用",
                agent.name()
            )
        );
        let prefix = if bot.is_some() { "sched-bot" } else { "sched" };
        let created = format!("{prefix}-{}", run.id.simple());
        let (slug, reused) = if let Some(session) = catalog.session(&created) {
            ensure!(
                session.matches(workspace, agent, bot),
                "{}",
                t(
                    "Scheduled session is archived or its target has changed",
                    "定时会话已归档或目标已变更"
                )
            );
            (created.as_str(), false)
        } else if reuse
            && let Some(task) = self.get(run.task_id)
            && task.target == run.target
            && let Some(last) = &task.last_session_id
            && catalog
                .session(last)
                .is_some_and(|s| s.matches(workspace, agent, bot))
        {
            (last.as_str(), true)
        } else if let Some(bot_id) = bot {
            return Ok(Action::Prepare(Preparation::RunBot {
                workspace: workspace.clone(),
                slug: created,
                bot_id,
            }));
        } else {
            return Ok(Action::Prepare(Preparation::Create {
                workspace: workspace.clone(),
                slug: created,
                title: run.title(reuse),
                agent,
            }));
        };
        if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty())
            && configured != Some(slug)
        {
            return Ok(Action::Configure {
                slug: slug.into(),
                model: model.into(),
            });
        }
        run.enqueue(queues, slug, text, reused)
    }
}

impl PendingRun {
    fn enqueue(
        &self,
        queues: &mut MessageQueues,
        slug: &str,
        text: &str,
        reused: bool,
    ) -> Result<Action> {
        ensure!(
            !text.is_empty(),
            "{}",
            t("Task prompt cannot be empty", "任务提示词不能为空")
        );
        let wake = queues.get(slug).is_none();
        queues.dispatch_scheduled(slug, text.to_owned(), self.id)?;
        Ok(Action::Queued {
            slug: slug.into(),
            wake,
            reused,
        })
    }
}
