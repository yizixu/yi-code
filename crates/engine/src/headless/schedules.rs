use super::Host;
use crate::cli;
use crate::{
    i18n::t,
    schedule::{self, Catalog, Completion, Preparation, Resources, ScheduleHost},
    schedule_commands::{self, Outcome, ScheduleCatalog},
    session_config::DefaultConfigStep,
    session_settings::match_full_access_choice,
    store::SessionLaunch,
};
use anyhow::{Context, Result, ensure};
use chrono::Local;
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;
use yi_session::Phase;

impl Host {
    pub(super) fn schedule(
        &mut self,
        action: cli::Schedule,
        sender: Option<&str>,
    ) -> Result<Value> {
        let outcome = schedule_commands::execute(
            &mut self.schedules.store,
            &self.store.library,
            |agent| self.settings.providers.enabled(agent),
            action,
            sender,
        )?;
        if matches!(&outcome, Outcome::Run { .. })
            && let Err(error) = self.drive_schedules(true)
        {
            eprintln!(
                "{}",
                crate::tf!(
                    "Background scheduled task failed: {error:#}",
                    "后台定时任务执行失败：{error:#}"
                )
            );
        }
        Ok(outcome.response(&self.schedules.store, &self.store.library))
    }

    pub(super) fn schedule_wake_after(&self) -> Duration {
        self.schedules
            .wake_after(Local::now())
            .unwrap_or(Duration::from_secs(60))
    }

    pub(super) fn drive_schedules(&mut self, ready: bool) -> Result<()> {
        schedule::drive(self, Local::now(), ready).map(|_| ())
    }

    fn resume_scheduled_session(&mut self, slug: &str, wake: bool, reused: bool) -> Result<()> {
        self.connect(slug)?;
        let chat = self
            .chats
            .get_mut(slug)
            .context(t("Scheduled session not found", "找不到定时会话"))?;
        if reused
            && let Some(run) = self.schedules.store.pending()
            && let Some((_, mut steps)) = self
                .store
                .library
                .scheduled_defaults(&run.target, &self.settings.chat_defaults)
        {
            if chat.config.modes.as_ref().is_some_and(|slot| {
                match_full_access_choice(&slot.choices).is_some_and(|value| value == slot.current)
            }) {
                steps.retain(|step| !matches!(step, DefaultConfigStep::FullAccess));
            }
            chat.defaults = steps;
        }
        if wake {
            chat.resume(slug, &mut self.queues)?;
        }
        Ok(())
    }
}

impl ScheduleHost for Host {
    fn resources(&mut self) -> Result<Resources<'_, impl Catalog>> {
        Ok(Resources {
            runtime: &mut self.schedules,
            queues: &mut self.queues,
            catalog: ScheduleCatalog {
                library: &self.store.library,
                can_use: |agent| self.settings.providers.enabled(agent),
            },
        })
    }

    fn blocked(&self) -> bool {
        false
    }

    fn prepare(&mut self, _run: Uuid, task: Uuid, action: Preparation) -> Result<()> {
        let launch = SessionLaunch::Scheduled(task);
        match action {
            Preparation::Create {
                workspace,
                slug,
                title,
                agent,
            } => {
                self.store
                    .create_session(&workspace, slug, title, agent, launch)?;
            }
            Preparation::RunBot {
                workspace,
                slug,
                bot_id,
            } => {
                self.store
                    .run_global_bot(&workspace, bot_id, slug, launch)?;
            }
            Preparation::CommitDraft(slug) => self.store.commit_draft(&slug, None)?,
        }
        Ok(())
    }

    fn group(&mut self, group: Uuid, run: Uuid, text: String) -> Result<()> {
        self.send_scheduled_group(group, run, text)
    }

    fn resume(&mut self, slug: &str, wake: bool, reused: bool) {
        if let Err(error) = self.resume_scheduled_session(slug, wake, reused) {
            eprintln!(
                "{}",
                crate::tf!(
                    "Failed to wake scheduled session {slug}: {error:#}",
                    "唤醒定时会话 {slug} 失败：{error:#}"
                )
            );
        }
    }

    fn completed(&mut self, completion: Completion) {
        if self
            .configuring_schedule
            .as_ref()
            .is_some_and(|(id, _)| *id == completion.run.id)
        {
            self.configuring_schedule = None;
        }
        eprintln!(
            "{}",
            crate::tf!(
                "{} [{} / {}] {}: {}",
                "{} [{} / {}] {}：{}",
                completion.title(),
                completion.task_id,
                completion.run.id,
                completion.run.status.label(),
                completion.message(),
            )
        );
    }

    fn configure(&mut self, run_id: Uuid, slug: &str, model: String) -> Result<bool> {
        let pair = cli::ConfigPair {
            key: "model".into(),
            value: model,
        };
        if self
            .configuring_schedule
            .as_ref()
            .is_some_and(|(id, target)| *id == run_id && target == slug)
        {
            // 配置失败会使会话离线。读取原连接的结果，避免重连后重复请求同一模型。
            let chat = self.chats.get(slug).context(t(
                "Session being configured has been closed",
                "配置中的会话已关闭",
            ))?;
            chat.check_connection()?;
            if chat.starting() {
                return Ok(false);
            }
            ensure!(
                chat.config.change(&pair, None)?.is_none(),
                t("Specified model did not take effect", "指定模型未生效")
            );
            return Ok(true);
        }

        let chat = self.connect(slug)?;
        ensure!(
            chat.config_job.is_none() && chat.configs.is_empty(),
            t(
                "This session is applying another configuration; please wait",
                "该会话正在应用另一项配置，请稍候"
            )
        );
        if chat.core.phase.is_running() {
            return Ok(chat.config.change(&pair, None)?.is_none());
        }
        chat.configs.push_back(pair);
        if chat.core.phase == Phase::Idle && !chat.configure()? {
            return Ok(true);
        }
        self.configuring_schedule = Some((run_id, slug.to_owned()));
        Ok(false)
    }
}
