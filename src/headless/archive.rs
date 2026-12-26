use super::Host;
use crate::{
    session_archive,
    store::{Conversation, HelperResult, ReplyTimings, session_file_name},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, io::ErrorKind};

impl Host {
    fn archive_blocker(&self, task: &Conversation) -> Option<&'static str> {
        self.collaboration_state(&task.slug)
            .archive_blocker(&task.slug, Some(&self.queues), || self.info(task).has_draft)
    }

    pub(super) fn archive(&mut self, ids: Vec<String>) -> Result<Value> {
        let (slugs, receipt) = session_archive::collect(
            &self.store.library,
            ids,
            |task| self.provider_id(task),
            |task| self.archive_blocker(task),
        )?;
        let results = session_archive::helper_results(
            &self.store.library,
            &slugs,
            |slug| self.collaboration_state(slug),
            |slug, limit| self.chats[slug].search_messages(limit, None, None),
        );
        self.commit_archive(&slugs, &results)?;
        Ok(receipt)
    }

    pub(super) fn archive_finished_helpers(&mut self) -> Result<()> {
        let (slugs, results) = session_archive::finished_helpers(
            &self.store.library,
            &self.queues,
            |slug| Some(self.collaboration_state(slug)),
            |task| self.info(task).has_draft,
            |slug, limit| self.chats[slug].search_messages(limit, None, None),
        );
        self.commit_archive(&slugs, &results)
    }

    fn commit_archive(&mut self, slugs: &[String], results: &[HelperResult]) -> Result<()> {
        if slugs.is_empty() {
            return Ok(());
        }
        // Keep live replies and the completion flag available for retry until both writes succeed.
        // An automatically archived helper can finish before the next stream flush.
        self.publish_sessions();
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
