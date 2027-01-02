use super::*;
use crate::{
    group_history::{self as history, Execution, GroupHost, GroupResult, History, Round, Target},
    store::{Group, GroupMember},
};
use serde_json::json;
use std::{collections::HashSet, path::Path};
use yi_session::{Input, worker::Posted};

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
            if log.has_pending(group) {
                active.insert(group.id);
            }
            logs.insert(group.id, log);
        }
        Ok(Self { dir, logs, active })
    }

    fn log_mut(&mut self, id: Uuid) -> Result<(&Path, &mut History)> {
        let log = self
            .logs
            .get_mut(&id)
            .context(t("Group chat has been removed", "群聊已移除"))?;
        Ok((&self.dir, log))
    }

    pub fn pending(&self, id: Uuid, slug: &str) -> bool {
        self.logs
            .get(&id)
            .is_some_and(|log| log.pending(slug).is_some())
    }
}

impl Host {
    pub(super) fn group_member_busy(&self, slug: &str) -> bool {
        let state = self.collaboration_state(slug);
        state.rejoining
            || state.configuring
            || state
                .core
                .is_some_and(|core| !matches!(core.phase, Phase::Idle | Phase::Offline))
            || self.queues.get(slug).is_some()
    }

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
            .context(t("Group chat not found", "找不到指定群聊"))?;
        let (dir, log) = self.groups.log_mut(group_id)?;
        if let Some(round) = log.enqueue_scheduled(dir, group, run_id, &text, Ok(()))? {
            Self::reset_offline(&mut self.chats, round);
            self.groups.active.insert(group_id);
        }
        Ok(())
    }

    fn enqueue_group(&mut self, id: Uuid, round: Round) -> Result<Value> {
        let (dir, log) = self.groups.log_mut(id)?;
        let round = log.enqueue(dir, id, round)?;
        let receipt = round.receipt(id);
        if round.replies.is_empty() && matches!(round.mentions.as_deref(), Some("@我" | "@me")) {
            self.mark_group_mention(id)?;
        } else {
            Self::reset_offline(&mut self.chats, round);
            self.groups.active.insert(id);
            self.drive_groups()?;
        }
        Ok(receipt)
    }

    fn mark_group_mention(&mut self, id: Uuid) -> Result<()> {
        if self.handoff.unread_group_mentions.insert(id) {
            save_json(&self.dir, STATE_FILE, &self.handoff)?;
        }
        Ok(())
    }

    fn reset_offline(chats: &mut HashMap<String, Chat>, round: &Round) {
        for reply in &round.replies {
            if let Some(chat) = chats.get_mut(&reply.slug)
                && chat.core.phase == Phase::Offline
            {
                chat.turn.last_error = None;
            }
        }
    }

    fn group_stream(&self, slug: &str) -> String {
        self.chats
            .get(slug)
            .filter(|chat| chat.group_round.is_some())
            .map(|chat| chat.turn.reply_text())
            .unwrap_or_default()
    }

    fn stop_group(&mut self, id: Uuid, member: Option<&str>) -> Result<Value> {
        history::stop(self, id, member)?;
        self.drive_groups()?;
        Ok(json!({"accepted":true}))
    }

    pub fn drive_groups(&mut self) -> Result<()> {
        // 已取消的群可能不在 active 中，仍要核对重接时收到的 Posted 和结果。
        for (slug, chat) in &self.chats {
            if !chat.rejoining
                && (chat.group_round.is_some() || chat.group_result.is_some())
                && let Some(group) = self.store.library.member_group(slug)
            {
                self.groups.active.insert(group.id);
            }
        }
        for id in self.groups.active.iter().copied().collect::<Vec<_>>() {
            let (_, group) = self
                .store
                .library
                .group(id)
                .context(t("Group chat not found", "找不到指定群聊"))?;
            let group = group.clone();
            history::drive(self, &group)?;
            if !self.groups.logs[&id].has_pending(&group) {
                self.groups.active.remove(&id);
            }
        }
        Ok(())
    }
}

impl GroupHost for Host {
    fn history(&mut self, id: Uuid) -> Result<(&Path, &mut History)> {
        self.groups.log_mut(id)
    }

    fn execution(&self, slug: &str) -> Execution<'_> {
        let chat = self.chats.get(slug);
        if let Some(chat) = chat {
            if chat.rejoining {
                return Execution::Rejoining;
            }
            if let Some((id, outcome, text)) = &chat.group_result {
                return Execution::Finished(GroupResult::from_outcome(*id, text.clone(), outcome));
            }
            if let Some(id) = chat.group_round
                && chat.core.phase.is_running()
            {
                return Execution::Running(id);
            }
        }
        Execution::Inactive(chat.and_then(|chat| chat.turn.last_error.as_deref()))
    }

    fn stream(&self, slug: &str) -> String {
        self.group_stream(slug)
    }

    fn acknowledge(&mut self, id: Uuid, slug: &str, to_user: bool) -> Result<()> {
        if let Some(chat) = self.chats.get_mut(slug) {
            chat.group_result = None;
            if !chat.core.phase.is_running() {
                chat.group_round = None;
            }
        }
        if to_user {
            self.mark_group_mention(id)?;
        }
        Ok(())
    }

    fn cancel(&mut self, slug: &str) -> Result<()> {
        let chat = self
            .chats
            .get_mut(slug)
            .context(t("Member session has been removed", "成员会话已移除"))?;
        if chat.core.phase == Phase::Prompting {
            chat.cancel()?;
        }
        chat.group_round = None;
        Ok(())
    }

    fn prepare(&mut self, slug: &str) -> Result<bool> {
        if let Some(chat) = self.chats.get(slug)
            && chat.core.phase == Phase::Offline
            && chat.turn.last_error.is_some()
        {
            chat.check_connection()?;
        }
        let chat = self.connect(slug)?;
        Ok(!chat.rejoining && chat.core.phase == Phase::Idle && chat.config_job.is_none())
    }

    fn submit(
        &mut self,
        slug: &str,
        round_id: Uuid,
        prompt: String,
        display: String,
        attachments: yi_session::attachment::Attachments,
    ) -> Result<()> {
        let mut post = Posted::new(display, None, Some(round_id), None);
        post.images = attachments.images.clone();
        let chat = self
            .chats
            .get_mut(slug)
            .context(t("Member session has been removed", "成员会话已移除"))?;
        chat.submit(Input::Prompt(prompt, attachments), Some(post))
    }
}
