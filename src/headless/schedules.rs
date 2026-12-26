use super::Host;
use crate::{
    schedule::{Action, Delivery, ScheduleStore},
    schedule_commands::{self, ScheduleCatalog},
    session_config::DefaultConfigStep,
    session_settings::match_full_access_choice,
    store::SessionLaunch,
};
use anyhow::{Context, Result, ensure};
use chrono::Local;
use serde_json::Value;
use std::{path::Path, time::Duration};
use uuid::Uuid;
use yi_code::cli;
use yi_session::Phase;

pub(super) struct Schedules {
    store: ScheduleStore,
    restored: bool,
    configuring: Option<(Uuid, String)>,
}

impl Schedules {
    pub fn new(dir: &Path) -> Result<Self> {
        let store = ScheduleStore::load(dir);
        store.ensure_loaded()?;
        Ok(Self {
            store,
            restored: false,
            configuring: None,
        })
    }
}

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
        Ok(outcome.response(&self.schedules.store))
    }

    pub(super) fn schedule_wake_after(&self) -> Duration {
        self.schedules
            .store
            .wake_after(Local::now())
            .unwrap_or(Duration::from_secs(60))
    }

    pub(super) fn drive_schedules(&mut self) -> Result<()> {
        self.schedules.store.poll(Local::now())?;
        if !self.schedules.restored {
            for slug in self.queues.scheduled_heads() {
                if self.available(&slug).is_ok()
                    && let Err(error) = self.resume_scheduled_session(&slug, true, false)
                {
                    eprintln!("恢复定时会话 {slug} 失败：{error:#}");
                }
            }
            self.schedules.restored = true;
        }
        while let Some(run) = self.schedules.store.pending() {
            let id = run.id;
            let Some(delivery) = self.dispatch_schedule(id, run.task_id).transpose() else {
                break;
            };
            self.schedules.configuring = None;
            self.schedules.store.complete(id, delivery)?;
        }
        self.schedules.store.reconcile(&mut self.queues)
    }

    fn dispatch_schedule(&mut self, run_id: Uuid, task_id: Uuid) -> Result<Option<Delivery>> {
        let mut configured = None;
        loop {
            let catalog = ScheduleCatalog {
                library: &self.store.library,
                can_use: |agent| self.settings.providers.enabled(agent),
            };
            let action = self.schedules.store.dispatch_next(
                &catalog,
                &mut self.queues,
                configured.as_deref(),
            )?;
            let launch = SessionLaunch::Scheduled(task_id);
            match action {
                Action::Create {
                    workspace,
                    slug,
                    title,
                    agent,
                } => {
                    self.store
                        .create_session(&workspace, slug, title, agent, launch)?;
                }
                Action::RunBot {
                    workspace,
                    slug,
                    bot_id,
                } => {
                    self.store
                        .run_global_bot(&workspace, bot_id, slug, launch)?;
                }
                Action::CommitDraft(slug) => self.store.commit_draft(&slug, None)?,
                Action::Configure { slug, model } => {
                    if !self.configure_schedule(run_id, &slug, model)? {
                        return Ok(None);
                    }
                    configured = Some(slug);
                }
                Action::Group { group_id, text } => {
                    self.send_scheduled_group(group_id, run_id, text)?;
                    return Ok(Some(Delivery::Group(group_id)));
                }
                Action::Recorded(slug) => return Ok(Some(Delivery::Session(slug))),
                Action::Queued { slug, wake, reused } => {
                    // 此时消息和回执已一起落盘。唤醒失败时保留队首，重启后可继续发送。
                    if (wake || reused)
                        && let Err(error) = self.resume_scheduled_session(&slug, wake, reused)
                    {
                        eprintln!("唤醒定时会话 {slug} 失败：{error:#}");
                    }
                    return Ok(Some(Delivery::Session(slug)));
                }
            }
        }
    }

    fn configure_schedule(&mut self, run_id: Uuid, slug: &str, model: String) -> Result<bool> {
        let pair = cli::ConfigPair {
            key: "model".into(),
            value: model,
        };
        if self
            .schedules
            .configuring
            .as_ref()
            .is_some_and(|(id, target)| *id == run_id && target == slug)
        {
            // 配置失败会使会话离线。读取原连接的结果，避免重连后重复请求同一模型。
            let chat = self.chats.get(slug).context("配置中的会话已关闭")?;
            chat.check_connection()?;
            if chat.starting() {
                return Ok(false);
            }
            ensure!(chat.config.change(&pair, None)?.is_none(), "指定模型未生效");
            return Ok(true);
        }

        let chat = self.connect(slug)?;
        ensure!(
            chat.config_job.is_none() && chat.configs.is_empty(),
            "该会话正在应用另一项配置，请稍候"
        );
        if chat.core.phase.is_running() {
            return Ok(chat.config.change(&pair, None)?.is_none());
        }
        chat.configs.push_back(pair);
        if chat.core.phase == Phase::Idle && !chat.configure()? {
            return Ok(true);
        }
        self.schedules.configuring = Some((run_id, slug.to_owned()));
        Ok(false)
    }

    fn resume_scheduled_session(&mut self, slug: &str, wake: bool, reused: bool) -> Result<()> {
        self.connect(slug)?;
        let chat = self.chats.get_mut(slug).context("找不到定时会话")?;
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
