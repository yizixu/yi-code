use super::{Host, STATE_FILE, save_json};
use crate::{
    i18n::t,
    session_archive,
    store::{Conversation, HelperResult, ReplyTimings, session_file_name},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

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
        let mut receipt = json!({"applied": true});
        if helper && let Err(error) = HelperResult::remove(&self.dir, slug) {
            receipt["warning"] = json!(crate::tf!(
                "Session restored, but failed to clean up helper result: {error:#}",
                "会话已恢复，清理协助结果失败：{error:#}"
            ));
        }
        Ok(receipt)
    }

    pub(super) fn delete(
        &mut self,
        slug: &str,
        sender: Option<&str>,
        confirm: bool,
    ) -> Result<Value> {
        ensure!(
            sender.is_none(),
            t(
                "Deleting a session must be performed by the user in the app or a regular terminal",
                "删除会话由用户在应用或普通终端中执行"
            )
        );
        ensure!(
            confirm,
            t(
                "Please pass --confirm to confirm deleting the session",
                "请使用 --confirm 确认删除会话"
            )
        );
        let helper = self.is_helper(slug);
        self.store.delete_session(slug)?;
        let mut cleanup = self.remove_session_data(&[slug]);
        if helper {
            cleanup = cleanup.and(HelperResult::remove(&self.dir, slug));
        }
        self.removal_receipt(cleanup)
    }

    pub(super) fn delete_workspace(&mut self, id: &str) -> Result<Value> {
        let area = self
            .store
            .library
            .workspace_by_id(id)
            .context(t("Workspace has been removed", "工作区已移除"))?;
        for task in &area.sessions {
            ensure!(
                !self.group_member_busy(&task.slug),
                t(
                    "Workspace still has active sessions or queued messages",
                    "工作区仍有进行中的会话或排队消息"
                )
            );
        }
        for group in &area.groups {
            ensure!(
                !group
                    .members
                    .iter()
                    .any(|member| self.groups.pending(group.id, &member.slug)),
                t(
                    "Workspace still has pending group chat tasks",
                    "工作区仍有待处理的群聊任务"
                )
            );
        }
        let sessions: Vec<_> = area
            .sessions
            .iter()
            .map(|task| (task.slug.clone(), task.helper_for.is_some()))
            .collect();
        let groups: Vec<_> = area.groups.iter().map(|group| group.id).collect();
        self.store.delete_workspace(id)?;
        let slugs: Vec<_> = sessions.iter().map(|(slug, _)| slug.as_str()).collect();
        let mut cleanup = self.remove_session_data(&slugs);
        for (slug, helper) in sessions {
            if helper {
                cleanup = cleanup.and(HelperResult::remove(&self.dir, &slug));
            }
        }
        for group in groups {
            cleanup = cleanup.and(self.remove_group_data(group));
        }
        self.removal_receipt(cleanup)
    }

    pub(super) fn remove_session_data(&mut self, slugs: &[&str]) -> Result<()> {
        let mut cleanup = self.queues.remove_sessions(slugs);
        for &slug in slugs {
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
            cleanup = cleanup.and(ReplyTimings::remove(&self.store.reply_timing_dir(), slug));
            let path = self.store.session_cache_dir().join(session_file_name(slug));
            if let Err(error) = std::fs::remove_file(path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                cleanup = cleanup.and(
                    Err(error).context(t("Failed to delete session cache", "无法删除会话缓存")),
                );
            }
        }
        cleanup.context(t("Failed to clean up session data", "清理会话数据失败"))
    }

    fn removal_receipt(&self, cleanup: Result<()>) -> Result<Value> {
        let mut receipt = json!({"applied": true});
        if let Err(error) = cleanup.and(save_json(&self.dir, STATE_FILE, &self.handoff)) {
            receipt["warning"] = json!(crate::tf!(
                "Deleted, but some data cleanup failed: {error:#}",
                "已删除，部分数据清理失败：{error:#}"
            ));
        }
        Ok(receipt)
    }

    fn is_helper(&self, slug: &str) -> bool {
        self.store
            .library
            .session_workspace(slug)
            .is_some_and(|(_, _, task)| task.helper_for.is_some())
    }
}
