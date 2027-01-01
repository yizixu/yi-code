//! Single writer for the CLI and Worker streams. No window or UI event loop.
use crate::cli::{self, background::Lease};
use crate::i18n::t;
use crate::{
    acp::{ChatHost, worker},
    session_commands as commands,
    session_settings::SessionSettings,
    store::{Conversation, MessageQueues, Store},
};
use anyhow::{Context, Result, ensure};
use futures_util::{
    StreamExt,
    stream::{LocalBoxStream, SelectAll},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    time::{Duration, Instant},
};
use uuid::Uuid;
use yi_session::ErrorCode;
use yi_session::{
    Phase,
    storage::{read_json, save_json},
    worker::{Delivery, Record},
};

mod archive;
mod bots;
mod collaboration;
mod groups;
mod providers;
mod requests;
mod schedules;
mod session;
use session::Chat;

const STATE_FILE: &str = "ui_state.json";

#[derive(Default, Deserialize, Serialize)]
struct Handoff {
    #[serde(default)]
    background_sessions: BTreeMap<String, Uuid>,
    #[serde(default)]
    group_drafts: BTreeMap<Uuid, String>,
    #[serde(default)]
    unread_group_mentions: BTreeSet<Uuid>,
    #[serde(flatten)]
    desktop: serde_json::Map<String, Value>,
}

struct Host {
    dir: PathBuf,
    store: Store,
    queues: MessageQueues,
    settings: SessionSettings,
    groups: groups::Groups,
    schedules: crate::schedule::Runtime,
    configuring_schedule: Option<(Uuid, String)>,
    handoff: Handoff,
    watches: yi_session::watch::Subscriptions,
    chats: HashMap<String, Chat>,
    events: SelectAll<LocalBoxStream<'static, (String, Uuid, Delivery)>>,
}

pub fn run(dir: PathBuf, share: Option<String>) -> Result<()> {
    let lease = Lease::headless(&dir)?.context(t(
        "A workbench or background host is already running for this data directory",
        "此数据目录已有工作台或后台宿主",
    ))?;
    let dir = dir.canonicalize()?;
    let store = Store::open(dir.clone())?;
    let path = dir.join(STATE_FILE);
    let handoff: Handoff = if path.try_exists()? {
        read_json(&path)?
    } else {
        Handoff::default()
    };
    let schedules = crate::schedule::Runtime::load(&dir);
    schedules.store.ensure_loaded()?;
    let mut host = Host {
        groups: groups::Groups::new(
            crate::group_history::directory(&dir),
            &store,
            &handoff.background_sessions,
        )?,
        schedules,
        configuring_schedule: None,
        settings: SessionSettings::load(&dir)?,
        queues: store.open_message_queues()?,
        store,
        dir,
        handoff,
        watches: Default::default(),
        chats: HashMap::new(),
        events: SelectAll::new(),
    };
    let (sender, inbox) = async_channel::bounded(16);
    cli::serve(&host.dir, sender)?;
    let _share = share
        .map(|device| cli::cloud::Share::start(host.dir.clone(), device))
        .transpose()?;
    for slug in host
        .handoff
        .background_sessions
        .keys()
        .cloned()
        .collect::<Vec<_>>()
    {
        if host.available(&slug).is_ok() {
            host.connect(&slug)?;
        }
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(host.serve(inbox, &lease))
}

impl Host {
    async fn serve(
        &mut self,
        inbox: async_channel::Receiver<cli::Invocation>,
        lease: &Lease,
    ) -> Result<()> {
        let mut check = tokio::time::interval(Duration::from_millis(120));
        let mut publish = tokio::time::interval(yi_session::watch::UPDATE_INTERVAL);
        publish.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut changed = false;
        let automatic = cli::background::is_host();
        let mut last_call = Instant::now();
        let mut wake = Instant::now();
        let mut dirty = true;
        let mut handing_off = lease.handoff_requested();
        let mut restore_dispatches = true;
        loop {
            let ready = !self.chats.values().any(|chat| chat.rejoining);
            if dirty || Instant::now() >= wake {
                dirty = false;
                changed = true;
                let mut retry = false;
                let mut report = |result: Result<()>| {
                    if let Err(error) = result {
                        eprintln!(
                            "{}",
                            crate::tf!(
                                "Background task failed: {error:#}",
                                "后台任务执行失败：{error:#}"
                            )
                        );
                        retry = true;
                    }
                };
                if ready && !handing_off && restore_dispatches {
                    self.resume_pending_dispatches();
                    restore_dispatches = false;
                }
                // 回放和交接期间先持久化到期项，接管完成后再投递。
                report(self.drive_schedules(ready && !handing_off));
                // 先保存定时投递记录，再推进群聊。交接前也要结算刚结束的成员轮次。
                if ready {
                    report(self.drive_groups());
                }
                if ready && !handing_off {
                    report(self.drive_notifications());
                }
                let delay = if retry {
                    Duration::from_secs(2)
                } else {
                    self.schedule_wake_after()
                };
                wake = Instant::now() + delay;
            }
            let idle_exit = automatic
                && last_call.elapsed() >= Duration::from_secs(60)
                && self.watches.is_empty()
                && !self.chats.values().any(|chat| chat.core.phase.is_running());
            if (handing_off || idle_exit) && ready && !self.chats.values().any(Chat::starting) {
                match self
                    .collect_callback_results()
                    .and_then(|_| self.archive_finished_helpers())
                    .and_then(|_| self.save_handoff())
                {
                    Ok(()) => return self.detach(),
                    Err(error) => eprintln!(
                        "{}",
                        crate::tf!(
                            "Failed to save handoff state: {error:#}",
                            "保存交接状态失败：{error:#}"
                        )
                    ),
                }
            }
            tokio::select! {
                _ = publish.tick(), if changed && !self.watches.is_empty() => {
                    self.publish_sessions();
                    changed = false;
                }
                _ = check.tick() => {
                    self.watches.prune();
                    let requested = lease.handoff_requested();
                    dirty |= handing_off != requested;
                    handing_off = requested;
                }
                request = inbox.recv(), if !handing_off && ready => {
                    last_call = Instant::now();
                    self.dispatch(request.context(t("CLI service has exited", "CLI 服务已退出"))?);
                    dirty = true;
                }
                Some((slug, id, delivery)) = self.events.next(), if !self.events.is_empty() => {
                    let Some(chat) = self.chats.get_mut(&slug)
                        .filter(|chat| chat.core.connection().is_some_and(|connection| connection.id == id))
                    else {
                        continue;
                    };
                    if !delivery.previous {
                        changed = true;
                        dirty |= chat.rejoining || !matches!(delivery.record, Record::Event(yi_session::Event::Update(_)));
                    }
                    if let Err(error) = chat.deliver(&slug, delivery, &mut self.store, &mut self.queues) {
                        self.fail(&slug, error);
                        dirty = true;
                    }
                }
            }
        }
    }

    fn publish_sessions(&mut self) {
        self.watches.publish(|topic| {
            session::watch_snapshot(
                topic,
                &self.store.library,
                &self.chats,
                &self.queues,
                self.settings.providers,
            )
            .ok()
        });
    }

    fn available(&self, slug: &str) -> Result<&Conversation> {
        let (_, _, task) = self
            .store
            .library
            .session_workspace(slug)
            .context(t("Session not found", "找不到指定会话"))?;
        ensure!(
            !task.archived,
            ErrorCode::SessionNotFound.message(t("Session is archived", "会话已归档"))
        );
        ensure!(
            self.settings.providers.enabled(task.agent),
            ErrorCode::ProviderUnavailable
                .message(t("Provider is currently unavailable", "供应商当前不可用"))
        );
        Ok(task)
    }

    fn connect(&mut self, slug: &str) -> Result<&mut Chat> {
        if self
            .chats
            .get(slug)
            .is_none_or(|chat| chat.core.phase == Phase::Offline)
        {
            self.available(slug)?;
            let (project, workspace, task) = self.store.library.session_workspace(slug).unwrap();
            let host = ChatHost::new(&self.store.library, &self.dir, slug);
            let resume = self.handoff.background_sessions.get(slug).copied();
            let (core, events) = worker::open(
                crate::session_config::worker_task(
                    &self.store.library,
                    task,
                    &self.settings.chat_defaults,
                ),
                workspace.directory(project).to_owned(),
                host,
                self.dir.join(STATE_FILE),
                resume,
            )?;
            self.handoff.background_sessions.remove(slug);
            let id = core
                .connection()
                .context(t("Session is not connected", "会话未连接"))?
                .id;
            let key = slug.to_owned();
            let mut chat = Chat::new_with_member(
                core,
                task,
                &self.settings.chat_defaults,
                task.bot_id.and_then(|id| self.store.library.global_bot(id)),
                self.store.library.group_member(slug),
                resume.is_some(),
            );
            if let Some(previous) = self.chats.remove(slug) {
                chat.core.replies = previous.core.replies;
                chat.updated_at = previous.updated_at;
            }
            self.events.push(
                events
                    .map(move |event| (key.clone(), id, event))
                    .boxed_local(),
            );
            self.chats.insert(slug.to_owned(), chat);
        }
        let chat = self.chats.get_mut(slug).unwrap();
        chat.check_connection()?;
        Ok(chat)
    }

    fn save_handoff(&mut self) -> Result<()> {
        for (slug, chat) in &self.chats {
            if let Some(connection) = chat.core.connection() {
                self.handoff
                    .background_sessions
                    .insert(slug.clone(), connection.id);
            } else {
                self.handoff.background_sessions.remove(slug);
            }
        }
        save_json(&self.dir, STATE_FILE, &self.handoff)
    }

    fn detach(&self) -> Result<()> {
        let active = self.chats.values().filter_map(|chat| {
            chat.core
                .connection()
                .map(|conn| (conn, chat.core.phase == Phase::Idle))
        });
        for (connection, park) in active.clone() {
            connection.detach(park);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        for (connection, _) in active {
            ensure!(
                connection.wait_detached(deadline),
                "{}",
                crate::tf!(
                    "Worker {} did not confirm handoff",
                    "Worker {} 未确认交接",
                    connection.id
                )
            );
        }
        Ok(())
    }
}
