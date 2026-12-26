use super::*;
use crate::{
    acp::worker::Posted,
    group_history::{GroupResult, History, Round, Target},
    store::{Group, GroupMember, TaskState as State},
};
use serde_json::json;
use std::collections::HashSet;
use yi_session::Input;

mod commands;

pub(super) struct Groups {
    dir: PathBuf,
    logs: HashMap<Uuid, History>,
    active: HashSet<Uuid>,
}

impl Groups {
    pub fn new(dir: PathBuf, store: &Store, background: &BTreeMap<String, Uuid>) -> Result<Self> {
        let mut logs = HashMap::new();
        let mut active = HashSet::new();
        for (_, _, group) in store.library.groups() {
            let log = History::load(&dir, group.id, background)?;
            if group.members.iter().any(|m| log.pending(&m.slug).is_some()) {
                active.insert(group.id);
            }
            logs.insert(group.id, log);
        }
        Ok(Self { dir, logs, active })
    }

    fn replace(&mut self, id: Uuid, log: History) -> Result<()> {
        log.save(&self.dir, id)?;
        self.logs.insert(id, log);
        Ok(())
    }

    pub fn pending(&self, id: Uuid, slug: &str) -> bool {
        self.logs
            .get(&id)
            .is_some_and(|log| log.pending(slug).is_some())
    }
}

impl Host {
    pub fn send_scheduled_group(
        &mut self,
        group_id: Uuid,
        run_id: Uuid,
        text: String,
    ) -> Result<()> {
        let (_, group) = self
            .store
            .library
            .group(group_id)
            .context("找不到指定群聊")?;
        if let Some(round) = self.groups.logs[&group_id].scheduled_round(group, run_id, &text)? {
            self.enqueue_group(group_id, round)?;
        }
        Ok(())
    }

    fn enqueue_group(&mut self, id: Uuid, round: Round) -> Result<Value> {
        let receipt = round.receipt(id);
        let to_user = round.mentions.as_deref() == Some("@我");
        for reply in &round.replies {
            if let Some(chat) = self.chats.get_mut(&reply.slug)
                && chat.core.phase == Phase::Offline
            {
                chat.turn.last_error = None;
            }
        }
        let mut log = self.groups.logs[&id].clone();
        log.push(round);
        self.groups.replace(id, log)?;
        if to_user {
            if self.handoff.unread_group_mentions.insert(id) {
                save_json(&self.dir, STATE_FILE, &self.handoff)?;
            }
        } else {
            self.groups.active.insert(id);
            self.drive_groups()?;
        }
        Ok(receipt)
    }

    fn group_stream(&self, slug: &str) -> String {
        self.chats
            .get(slug)
            .filter(|chat| chat.group_round.is_some())
            .map(|chat| chat.turn.reply_text())
            .unwrap_or_default()
    }

    fn stop_group(&mut self, id: Uuid, member: Option<&str>) -> Result<Value> {
        let mut log = self.groups.logs[&id].clone();
        log.cancel(member, |slug| self.group_stream(slug));
        self.groups.replace(id, log)?;
        self.drive_groups()?;
        Ok(json!({"accepted":true}))
    }

    pub fn drive_groups(&mut self) -> Result<()> {
        // A live Posted can arrive after the previous host persisted a cancellation.
        for (slug, chat) in &mut self.chats {
            if chat.rejoining || (chat.group_round.is_none() && chat.group_result.is_none()) {
                continue;
            }
            let Some(group) = self.store.library.member_group(slug) else {
                continue;
            };
            let log = &self.groups.logs[&group.id];
            if let Some((id, outcome, text)) = &chat.group_result {
                let result = GroupResult::from_outcome(*id, text.clone(), outcome);
                let mut next = log.clone();
                if let Some(to_user) = next.finish(group, slug, result) {
                    self.groups.replace(group.id, next)?;
                    if to_user && self.handoff.unread_group_mentions.insert(group.id) {
                        save_json(&self.dir, STATE_FILE, &self.handoff)?;
                    }
                }
                chat.group_result = None;
                chat.group_round = None;
            } else if chat.group_round != log.running(slug) {
                if chat.core.phase == Phase::Prompting {
                    chat.cancel()?;
                }
                chat.group_round = None;
            }
        }
        for id in self.groups.active.iter().copied().collect::<Vec<_>>() {
            let (_, group) = self.store.library.group(id).context("找不到指定群聊")?;
            let group = group.clone();
            loop {
                let mut advanced = false;
                for member in &group.members {
                    advanced |= self.drive_group_member(&group, &member.slug)?;
                }
                if !advanced {
                    break;
                }
            }
            if !group
                .members
                .iter()
                .any(|m| self.groups.pending(id, &m.slug))
            {
                self.groups.active.remove(&id);
            }
        }
        Ok(())
    }

    fn drive_group_member(&mut self, group: &Group, slug: &str) -> Result<bool> {
        let id = group.id;
        let log = &self.groups.logs[&id];
        let Some((i, j)) = log.pending(slug) else {
            return Ok(false);
        };
        let round = &log.rounds[i];
        if round.replies[j].state == State::Running {
            let round_id = round.id;
            let chat = self.chats.get(slug);
            if chat.is_some_and(|c| {
                c.rejoining || (c.group_round == Some(round_id) && c.core.phase.is_running())
            }) {
                return Ok(false);
            }
            let error = chat
                .and_then(|c| c.turn.last_error.clone())
                .unwrap_or_else(|| "群成员会话已中断".into());
            let mut next = log.clone();
            next.finish(
                group,
                slug,
                GroupResult {
                    id: round_id,
                    text: self.group_stream(slug),
                    state: State::Interrupted,
                    error: Some(error),
                },
            );
            self.groups.replace(id, next)?;
            return Ok(true);
        }
        if !round.ready(j) {
            return Ok(false);
        }
        let connection = match self.chats.get(slug) {
            Some(chat) if chat.core.phase == Phase::Offline && chat.turn.last_error.is_some() => {
                chat.check_connection()
            }
            _ => self.connect(slug).map(|_| ()),
        };
        let result = match connection {
            Ok(_) => {
                let chat = &self.chats[slug];
                if chat.core.phase != Phase::Idle || chat.config_job.is_some() {
                    return Ok(false);
                }
                let mut next = self.groups.logs[&id].clone();
                let (round_id, prompt, display) = next.start(group, i, j);
                self.groups.replace(id, next)?;
                let post = Posted {
                    display,
                    notification: false,
                    images: Vec::new(),
                    message: None,
                    group: Some(round_id),
                    steer: None,
                    at: chrono::Utc::now(),
                };
                let chat = self.chats.get_mut(slug).context("成员会话已移除")?;
                chat.submit(Input::Prompt(prompt, Default::default()), Some(post))
            }
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            let mut next = self.groups.logs[&id].clone();
            next.fail_dispatch(group, i, j, format!("{error:#}"));
            self.groups.replace(id, next)?;
            return Ok(true);
        }
        Ok(false)
    }
}
