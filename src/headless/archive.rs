use super::{Chat, Host};
use crate::{
    session_archive,
    store::{Conversation, HelperResult, ReplyTimings, session_file_name},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, io::ErrorKind};
use yi_session::Phase;

impl Host {
    fn archive_blocker(&self, task: &Conversation) -> Option<&'static str> {
        let slug = &task.slug;
        let chat = self.chats.get(slug);
        if self.handoff.background_sessions.contains_key(slug) || chat.is_some_and(|c| c.rejoining)
        {
            return Some("后台会话正在接回");
        }
        if let Some(chat) = chat {
            if !chat.core.permissions().is_empty() {
                return Some("有待审批操作");
            }
            if !chat.core.questions().is_empty() {
                return Some("有待回答的问题");
            }
            if chat.core.phase.is_running() {
                return Some("会话运行中");
            }
            if chat.config_job.is_some() || !matches!(chat.core.phase, Phase::Idle | Phase::Offline)
            {
                return Some("会话正在连接或配置");
            }
            if chat.core.replies.has_pending() {
                return Some("有尚未确认的消息");
            }
        }
        if self.queues.has_target(slug) {
            return Some("有待处理的协作任务");
        }
        let info = self.info(task);
        if info.queue_count > 0 {
            return Some("有排队消息");
        }
        info.has_draft.then_some("有未发送的草稿或附件")
    }

    pub(super) fn archive(&mut self, ids: Vec<String>) -> Result<Value> {
        let (slugs, receipt) = session_archive::collect(
            &self.store.library,
            ids,
            |task| self.provider_id(task),
            |task| self.archive_blocker(task),
        )?;
        let results = slugs
            .iter()
            .filter(|slug| self.is_helper(slug))
            .filter_map(|slug| helper_result(slug, self.chats.get(slug)?))
            .collect::<Vec<_>>();
        self.commit_archive(&slugs, &results)?;
        Ok(receipt)
    }

    pub(super) fn archive_finished_helpers(&mut self) -> Result<()> {
        let mut results = Vec::new();
        for task in self.store.library.sessions() {
            if !task.side_chat
                || task.helper_for.is_none()
                || task.archived
                || task.draft
                || task.is_group_member()
            {
                continue;
            }
            let Some(chat) = self.chats.get(&task.slug) else {
                continue;
            };
            if !chat.helper_finished
                || chat.turn.last_error.is_some()
                || self.queues.awaiting_callbacks(&task.slug)
                || self.archive_blocker(task).is_some()
            {
                continue;
            }
            if let Some(result) = helper_result(&task.slug, chat) {
                results.push(result);
            }
        }
        let slugs = results
            .iter()
            .map(|result| result.slug.clone())
            .collect::<Vec<_>>();
        self.commit_archive(&slugs, &results)
    }

    fn commit_archive(&mut self, slugs: &[String], results: &[HelperResult]) -> Result<()> {
        if slugs.is_empty() {
            return Ok(());
        }
        // Keep live replies and the completion flag available for retry until both writes succeed.
        self.store.archive_sessions(slugs, true, results)?;
        for slug in slugs {
            self.chats.remove(slug);
        }
        Ok(())
    }

    pub(super) fn restore(&mut self, slug: &str) -> Result<Value> {
        let helper = self.is_helper(slug);
        self.store.archive(slug, false)?;
        if helper {
            HelperResult::remove(&self.dir, slug).context("会话已恢复，清理协助结果失败")?;
        }
        Ok(json!({"applied": true}))
    }

    pub(super) fn delete(
        &mut self,
        slug: &str,
        sender: Option<&str>,
        confirm: bool,
    ) -> Result<Value> {
        ensure!(sender.is_none(), "删除会话由用户在应用或普通终端中执行");
        ensure!(confirm, "请使用 --confirm 确认删除会话");
        let helper = self.is_helper(slug);
        self.store.delete_session(slug)?;
        self.chats.remove(slug);
        self.handoff.background_sessions.remove(slug);
        if let Some(drafts) = self
            .handoff
            .desktop
            .get_mut("drafts")
            .and_then(Value::as_object_mut)
        {
            drafts.remove(slug);
        }

        let mut cleanup = self.queues.remove_sessions(&[slug]);
        cleanup = cleanup.and(ReplyTimings::remove(&self.store.reply_timing_dir(), slug));
        let cache = self.store.session_cache_dir().join(session_file_name(slug));
        if let Err(error) = fs::remove_file(cache)
            && error.kind() != ErrorKind::NotFound
        {
            cleanup = cleanup.and(Err(error).context("无法删除会话缓存"));
        }
        if helper {
            cleanup = cleanup.and(HelperResult::remove(&self.dir, slug));
        }
        cleanup.context("会话已删除，部分会话数据清理失败")?;
        Ok(json!({"applied": true}))
    }

    fn is_helper(&self, slug: &str) -> bool {
        self.store
            .library
            .session_workspace(slug)
            .is_some_and(|(_, _, task)| task.helper_for.is_some())
    }
}

fn helper_result(slug: &str, chat: &Chat) -> Option<HelperResult> {
    let replies = chat.core.replies.completed_results(slug)?;
    let messages = chat.recent_messages(100, None);
    if replies.is_empty() && messages.is_empty() {
        return None;
    }
    Some(HelperResult {
        slug: slug.to_owned(),
        messages,
        replies,
    })
}
