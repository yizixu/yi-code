//! Single writer for the CLI and Worker streams. No window or UI event loop.
use crate::{
    acp::{
        ChatHost,
        worker::{Client, Delivery},
    },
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
use yi_code::cli::{self, background::Lease};
use yi_session::{
    Phase,
    storage::{read_json, save_json},
};

mod archive;
mod bots;
mod collaboration;
mod groups;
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
    schedules: schedules::Schedules,
    handoff: Handoff,
    chats: HashMap<String, Chat>,
    events: SelectAll<LocalBoxStream<'static, (String, Uuid, Delivery)>>,
}

pub fn run(dir: PathBuf) -> Result<()> {
    let lease = Lease::enter(&dir)?.context("此数据目录已有工作台或后台宿主")?;
    let dir = dir.canonicalize()?;
    let store = Store::open(dir.clone())?;
    let path = dir.join(STATE_FILE);
    let handoff: Handoff = if path.try_exists()? {
        read_json(&path)?
    } else {
        Handoff::default()
    };
    let mut host = Host {
        groups: groups::Groups::new(
            crate::group_history::directory(&dir),
            &store,
            &handoff.background_sessions,
        )?,
        schedules: schedules::Schedules::new(&dir)?,
        settings: SessionSettings::load(&dir)?,
        queues: store.open_message_queues()?,
        store,
        dir,
        handoff,
        chats: HashMap::new(),
        events: SelectAll::new(),
    };
    let (sender, inbox) = async_channel::bounded(16);
    cli::serve(&host.dir, sender)?;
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
        let automatic = cli::background::is_host();
        let mut last_call = Instant::now();
        let mut wake = Instant::now();
        let mut dirty = true;
        let mut handing_off = lease.handoff_requested();
        self.resume_pending_dispatches();
        loop {
            let ready = !self.chats.values().any(|chat| chat.rejoining);
            if ready && (dirty || Instant::now() >= wake) {
                dirty = false;
                // 交接期间仍需保存刚结束的群聊轮次，避免重接时误判为中断。
                let mut retry = false;
                let mut report = |result: Result<()>| {
                    if let Err(error) = result {
                        eprintln!("后台任务执行失败：{error:#}");
                        retry = true;
                    }
                };
                report(self.drive_groups());
                if !handing_off {
                    report(self.drive_schedules());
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
                && !self.chats.values().any(|chat| chat.core.phase.is_running());
            if (handing_off || idle_exit) && ready && !self.chats.values().any(Chat::starting) {
                match self
                    .save_callback_results()
                    .and_then(|_| self.save_handoff())
                {
                    Ok(()) => return self.detach(),
                    Err(error) => eprintln!("保存交接状态失败：{error:#}"),
                }
            }
            tokio::select! {
                _ = check.tick() => {
                    let requested = lease.handoff_requested();
                    dirty |= handing_off && !requested;
                    handing_off = requested;
                }
                request = inbox.recv(), if !handing_off && ready => {
                    last_call = Instant::now();
                    self.dispatch(request.context("CLI 服务已退出")?);
                    dirty = true;
                }
                Some((slug, id, delivery)) = self.events.next(), if !self.events.is_empty() => {
                    let Some(chat) = self.chats.get_mut(&slug).filter(|chat| chat.client.id == id && chat.core.phase != Phase::Offline) else { continue };
                    dirty |= !delivery.previous && !matches!(delivery.record, crate::acp::worker::Record::Event(yi_session::Event::Update(_)));
                    if let Err(error) = chat.deliver(&slug, delivery, &mut self.store, &mut self.queues) {
                        self.fail(&slug, error);
                        dirty = true;
                    }
                }
            }
        }
    }

    fn available(&self, slug: &str) -> Result<&Conversation> {
        let (_, _, task) = self
            .store
            .library
            .session_workspace(slug)
            .context("找不到指定会话")?;
        ensure!(!task.archived, "会话已归档");
        ensure!(
            self.settings.providers.enabled(task.agent),
            "供应商当前不可用"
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
            let (client, events) = Client::open(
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
            let id = client.id;
            let key = slug.to_owned();
            let mut chat = Chat::new(
                client,
                task,
                &self.settings.chat_defaults,
                task.bot_id.and_then(|id| self.store.library.global_bot(id)),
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
            if chat.core.phase == Phase::Offline {
                self.handoff.background_sessions.remove(slug);
            } else {
                self.handoff
                    .background_sessions
                    .insert(slug.clone(), chat.client.id);
            }
        }
        save_json(&self.dir, STATE_FILE, &self.handoff)
    }

    fn detach(&self) -> Result<()> {
        let active = self
            .chats
            .values()
            .filter(|chat| chat.core.phase != Phase::Offline);
        for chat in active.clone() {
            chat.client.detach(chat.core.phase == Phase::Idle);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        for chat in active {
            ensure!(
                chat.client.wait_detached(deadline),
                "Worker {} 未确认交接",
                chat.client.id
            );
        }
        Ok(())
    }
}
