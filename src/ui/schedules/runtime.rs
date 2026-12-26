use super::acp_chat::ScheduledSessionConfig;
use super::*;
use crate::{
    schedule::{Action as ScheduleAction, Delivery, ScheduleStore},
    schedule_commands::ScheduleCatalog,
    session_config::DefaultConfigStep,
    store::SessionLaunch,
};
use anyhow::ensure;
use serde_json::json;
use std::collections::VecDeque;
use yi_code::cli::ConfigPair;

pub(in crate::ui) struct ScheduleRuntime {
    pub(in crate::ui) store: ScheduleStore,
    timer: Option<Task<()>>,
    save_failed: bool,
    restored: bool,
    backend: Option<(Uuid, String)>,
    configuring: bool,
    configured: Option<(Uuid, String)>,
}

impl ScheduleRuntime {
    pub(in crate::ui) fn load(dir: &std::path::Path) -> (Self, Option<String>) {
        let store = ScheduleStore::load(dir);
        let error = store.ensure_loaded().err().map(|err| err.to_string());
        (
            Self {
                store,
                timer: None,
                save_failed: false,
                restored: false,
                backend: None,
                configuring: false,
                configured: None,
            },
            error,
        )
    }
}

impl Workspace {
    pub(super) fn arm_schedule_timer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let delay = if self.schedules.save_failed || !self.schedules.restored {
            Some(Duration::from_secs(1))
        } else {
            self.schedules.store.wake_after(Local::now())
        };
        self.schedules.timer = delay.map(|delay| {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update_in(cx, |s, w, cx| s.tick_schedules(w, cx));
            })
        });
    }

    pub(in crate::ui) fn tick_schedules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.projects_hydrated || self.schedules.store.ensure_loaded().is_err() {
            return;
        }
        let result = self.drive_schedules(window, cx);
        if let Err(err) = &result
            && !self.schedules.save_failed
        {
            self.push_notice(notices::NoticeLevel::Error, format!("{err:#}"), cx);
        }
        self.schedules.save_failed = result.is_err();
        self.arm_schedule_timer(window, cx);
    }

    fn drive_schedules(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        if !self.schedules.store.poll(Local::now())?.is_empty() {
            cx.notify();
        }
        if self.reconnecting_sessions() {
            return Ok(());
        }
        if !self.schedules.restored {
            let heads = self.chats.message_queues()?.scheduled_heads();
            for slug in heads {
                if self
                    .view
                    .library
                    .session_workspace(&slug)
                    .is_some_and(|(_, _, session)| {
                        !session.archived && self.settings.can_use_provider(session.agent)
                    })
                {
                    self.resume_cli_queue(&slug, window, cx);
                }
            }
            self.schedules.restored = true;
        }
        while self.pending_command.is_none()
            && self.pending_cli.is_none()
            && self.schedules.backend.is_none()
            && !self.schedules.configuring
        {
            let Some(run) = self.schedules.store.pending() else {
                break;
            };
            let run_id = run.id;
            let catalog = ScheduleCatalog {
                library: &self.view.library,
                can_use: |agent| self.settings.can_use_provider(agent),
            };
            let configured = self
                .schedules
                .configured
                .take()
                .filter(|(id, _)| *id == run_id);
            let action = self.schedules.store.dispatch_next(
                &catalog,
                self.chats.message_queues()?,
                configured.as_ref().map(|(_, slug)| slug.as_str()),
            );
            let outcome = action.and_then(|action| {
                if let ScheduleAction::Configure { slug, model } = &action
                    && self.chats.scheduled_model_ready(slug, model)?
                {
                    self.schedules.configured = Some((run_id, slug.clone()));
                    return Ok(None);
                }
                self.apply_schedule_action(action, window, cx)
            });
            let delivery = match outcome {
                Ok(None) if self.schedules.configured.is_some() => continue,
                Ok(None) => break,
                Ok(Some(delivery)) => Ok(delivery),
                Err(error) => Err(error),
            };
            self.finish_schedule(run_id, delivery, cx)?;
        }
        self.schedules.store.reconcile(self.chats.message_queues()?)
    }

    fn apply_schedule_action(
        &mut self,
        action: ScheduleAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<Delivery>> {
        let run = self
            .schedules
            .store
            .pending()
            .context("没有待执行的定时任务")?;
        let run_id = run.id;
        let launch = SessionLaunch::Scheduled(run.task_id);
        let (slug, command) = match action {
            ScheduleAction::Create {
                workspace,
                slug,
                title,
                agent,
            } => {
                let cmd = Command::CreateSession(workspace, slug.clone(), title, agent, launch);
                (slug, cmd)
            }
            ScheduleAction::RunBot {
                workspace,
                slug,
                bot_id,
            } => {
                let cmd = Command::RunGlobalBot(workspace, bot_id, slug.clone(), launch);
                (slug, cmd)
            }
            ScheduleAction::CommitDraft(slug) => (slug.clone(), Command::CommitCliDraft(slug)),
            ScheduleAction::Configure { slug, model } => {
                self.configure_schedule(run_id, slug, model, w, cx);
                return Ok(None);
            }
            ScheduleAction::Group { group_id, text } => {
                self.send_scheduled_group(group_id, run_id, text, w, cx)?;
                return Ok(Some(Delivery::Group(group_id)));
            }
            ScheduleAction::Recorded(slug) => return Ok(Some(Delivery::Session(slug))),
            ScheduleAction::Queued { slug, wake, reused } => {
                if reused
                    && let Some((agent, steps)) = self
                        .view
                        .library
                        .scheduled_defaults(&run.target, &self.settings.chat_defaults)
                {
                    self.sync_reused_scheduled_session(
                        &slug,
                        agent,
                        scheduled_config(steps),
                        w,
                        cx,
                    );
                }
                if wake {
                    self.resume_cli_queue(&slug, w, cx);
                }
                return Ok(Some(Delivery::Session(slug)));
            }
        };
        self.run(command, cx);
        ensure!(self.pending_command.is_some(), "后台工作线程不可用");
        self.schedules.backend = Some((run_id, slug));
        Ok(None)
    }

    pub(in crate::ui) fn schedule_backend_finished(
        &mut self,
        slug: &str,
        error: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((id, expected)) = &self.schedules.backend else {
            return false;
        };
        if expected != slug {
            return false;
        }
        let id = *id;
        self.schedules.backend = None;
        if let Some(error) = error {
            self.fail_schedule(id, anyhow::anyhow!("{error}"), cx);
        }
        true
    }

    fn configure_schedule(
        &mut self,
        id: Uuid,
        slug: String,
        model: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.schedules.configuring = true;
        self.chats.start_cli_config_job(
            &slug,
            acp_chat::cli::CliConfigJob {
                creation: Some(json!({})),
                sender: None,
                pending: VecDeque::from([ConfigPair {
                    key: "model".into(),
                    value: model,
                }]),
                reply,
                first_message_id: None,
            },
        );
        self.open_chat(&slug, window, cx);
        if self.chats.session_offline(&slug) {
            self.chats.fail_cli_job(&slug, "无法启动会话连接");
        } else {
            self.chats.drive_cli_job(&slug);
        }
        cx.spawn_in(window, async move |this, cx| {
            let result = result
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("会话已关闭")));
            let _ = this.update_in(cx, |s, w, cx| {
                s.schedules.configuring = false;
                match result {
                    Ok(_) => s.schedules.configured = Some((id, slug)),
                    Err(error) => s.fail_schedule(id, error, cx),
                }
                s.tick_schedules(w, cx);
            });
        })
        .detach();
    }

    fn fail_schedule(&mut self, id: Uuid, error: anyhow::Error, cx: &mut Context<Self>) {
        if self.schedules.store.is_pending(id)
            && let Err(err) = self.finish_schedule(id, Err(error), cx)
        {
            self.push_notice(notices::NoticeLevel::Error, format!("{err:#}"), cx);
        }
    }

    fn finish_schedule(
        &mut self,
        id: Uuid,
        result: Result<Delivery>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let name = self
            .schedules
            .store
            .pending()
            .context("没有待执行的定时任务")?
            .name
            .clone();
        let run = self.schedules.store.complete(id, result)?;
        let level = if run.status == RunStatus::Failed {
            notices::NoticeLevel::Error
        } else {
            notices::NoticeLevel::Info
        };
        let target = run
            .session_id
            .map(notices::NoticeTarget::Session)
            .or_else(|| run.group_id.map(notices::NoticeTarget::Group))
            .unwrap_or(notices::NoticeTarget::Schedules);
        self.push_notice_with(
            level,
            Some(format!("定时任务 · {name}")),
            format!("{}：{}", run.source.label(), run.detail),
            Some(target),
            cx,
        );
        cx.notify();
        Ok(())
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
}

pub(super) fn scheduled_config(steps: VecDeque<DefaultConfigStep>) -> ScheduledSessionConfig {
    let mut config = ScheduledSessionConfig {
        model: None,
        effort: settings::DefaultThoughtLevel::Auto,
        fast: None,
        full_access: false,
    };
    for step in steps {
        match step {
            DefaultConfigStep::Model(value) => config.model = Some(value),
            DefaultConfigStep::ThoughtLevel(level) => config.effort = level,
            DefaultConfigStep::Fast(value) => config.fast = Some(value),
            DefaultConfigStep::FullAccess => config.full_access = true,
        }
    }
    config
}
