use super::acp_chat::ScheduledSessionConfig;
use super::*;
use crate::{
    schedule::{self, Catalog, Preparation, Resources, ScheduleHost, ScheduleRun},
    schedule_commands::ScheduleCatalog,
    session_config::DefaultConfigStep,
    store::SessionLaunch,
};
use anyhow::ensure;
use serde_json::json;
use std::collections::VecDeque;
use yi_code::cli::ConfigPair;

#[derive(Default)]
pub(in crate::ui) struct ScheduleUi {
    timer: Option<Task<()>>,
    save_failed: bool,
    backend: Option<(Uuid, String)>,
    configuring: bool,
}

struct Desktop<'a, 'cx> {
    workspace: &'a mut Workspace,
    window: &'a mut Window,
    cx: &'a mut Context<'cx, Workspace>,
}

impl ScheduleHost for Desktop<'_, '_> {
    fn resources(&mut self) -> Result<Resources<'_, impl Catalog>> {
        let ws = &mut *self.workspace;
        Ok(Resources {
            runtime: &mut ws.schedules,
            queues: ws.chats.message_queues()?,
            catalog: ScheduleCatalog {
                library: &ws.view.library,
                can_use: |agent| ws.settings.can_use_provider(agent),
            },
        })
    }

    fn blocked(&self) -> bool {
        let ws = &self.workspace;
        ws.pending_command.is_some()
            || ws.pending_cli.is_some()
            || ws.schedule_ui.backend.is_some()
            || ws.schedule_ui.configuring
    }

    fn prepare(&mut self, run: Uuid, task: Uuid, action: Preparation) -> Result<()> {
        let launch = SessionLaunch::Scheduled(task);
        let (slug, command) = match action {
            Preparation::Create {
                workspace,
                slug,
                title,
                agent,
            } => {
                let cmd = Command::CreateSession(workspace, slug.clone(), title, agent, launch);
                (slug, cmd)
            }
            Preparation::RunBot {
                workspace,
                slug,
                bot_id,
            } => {
                let cmd = Command::RunGlobalBot(workspace, bot_id, slug.clone(), launch);
                (slug, cmd)
            }
            Preparation::CommitDraft(slug) => (slug.clone(), Command::CommitCliDraft(slug)),
        };
        self.workspace.run(command, self.cx);
        ensure!(
            self.workspace.pending_command.is_some(),
            "后台工作线程不可用"
        );
        self.workspace.schedule_ui.backend = Some((run, slug));
        Ok(())
    }

    fn configure(&mut self, run: Uuid, slug: &str, model: String) -> Result<bool> {
        if self.workspace.chats.scheduled_model_ready(slug, &model)? {
            return Ok(true);
        }
        self.workspace
            .configure_schedule(run, slug.to_owned(), model, self.window, self.cx);
        Ok(false)
    }

    fn group(&mut self, group: Uuid, run: Uuid, text: String) -> Result<()> {
        self.workspace
            .send_scheduled_group(group, run, text, self.window, self.cx)
    }

    fn resume(&mut self, slug: &str, wake: bool, reused: bool) {
        let ws = &mut self.workspace;
        if reused
            && let Some(run) = ws.schedules.store.pending()
            && let Some((agent, steps)) = ws
                .view
                .library
                .scheduled_defaults(&run.target, &ws.settings.chat_defaults)
        {
            ws.open_chat(slug, self.window, self.cx);
            ws.chats.apply_scheduled_config(
                slug,
                agent,
                scheduled_config(steps),
                &ws.ui_state.known_models,
            );
        }
        if wake {
            ws.resume_cli_queue(slug, self.window, self.cx);
        }
    }

    fn completed(&mut self, name: String, run: ScheduleRun) {
        self.workspace.schedule_notice(name, run, self.cx);
    }
}

impl Workspace {
    pub(super) fn arm_schedule_timer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let delay = if self.schedule_ui.save_failed {
            Some(Duration::from_secs(1))
        } else {
            self.schedules.wake_after(Local::now())
        };
        self.schedule_ui.timer = delay.map(|delay| {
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
        let ready = !self.reconnecting_sessions();
        let result = schedule::drive(
            &mut Desktop {
                workspace: self,
                window,
                cx,
            },
            Local::now(),
            ready,
        );
        if matches!(result, Ok(true)) {
            cx.notify();
        }
        if let Err(err) = &result
            && !self.schedule_ui.save_failed
        {
            self.push_notice(notices::NoticeLevel::Error, format!("{err:#}"), cx);
        }
        self.schedule_ui.save_failed = result.is_err();
        self.arm_schedule_timer(window, cx);
    }

    pub(in crate::ui) fn schedule_backend_finished(
        &mut self,
        slug: &str,
        error: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((id, expected)) = &self.schedule_ui.backend else {
            return false;
        };
        if expected != slug {
            return false;
        }
        let id = *id;
        self.schedule_ui.backend = None;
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
        self.schedule_ui.configuring = true;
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
                s.schedule_ui.configuring = false;
                match result {
                    Ok(_) => s.schedules.configured(id, slug),
                    Err(error) => s.fail_schedule(id, error, cx),
                }
                s.tick_schedules(w, cx);
            });
        })
        .detach();
    }

    fn fail_schedule(&mut self, id: Uuid, error: anyhow::Error, cx: &mut Context<Self>) {
        if self.schedules.store.is_pending(id) {
            match self.schedules.finish(id, Err(error)) {
                Ok((name, run)) => self.schedule_notice(name, run, cx),
                Err(err) => self.push_notice(notices::NoticeLevel::Error, format!("{err:#}"), cx),
            }
        }
    }

    fn schedule_notice(&mut self, name: String, run: ScheduleRun, cx: &mut Context<Self>) {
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
