use crate::{
    collaboration::SessionState,
    session_commands,
    session_messages::MAX_MESSAGES,
    store::{Conversation, HelperResult, Library, MessageQueues},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::HashSet;
use yi_session::Phase;

#[cfg(test)]
mod tests;

pub(crate) fn collect(
    library: &Library,
    ids: Vec<String>,
    provider_id: impl Fn(&Conversation) -> Option<String>,
    blocker: impl Fn(&Conversation) -> Option<&'static str>,
) -> Result<(Vec<String>, Value)> {
    let mut seen = HashSet::new();
    let mut archived = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        let slug = match session_commands::resolve_session(library, &id, &provider_id) {
            Ok(slug) => slug,
            Err(error) => {
                skipped.push(json!({"id": id, "reason": error.to_string()}));
                continue;
            }
        };
        let (_, _, session) = library.session_workspace(&slug).context("找不到指定会话")?;
        let reason = if !seen.insert(session.slug.as_str()) {
            Some("重复的会话 ID")
        } else if session.is_group_member() {
            Some("群成员会话请通过 group 命令管理")
        } else if session.archived {
            Some("会话已归档")
        } else if session.draft {
            Some("尚未发送消息的临时会话")
        } else {
            blocker(session)
        };
        if let Some(reason) = reason {
            skipped.push(json!({"id": id, "reason": reason}));
        } else {
            archived.push(slug);
        }
    }
    let receipt = json!({"archived": archived, "skipped": skipped});
    Ok((archived, receipt))
}

impl SessionState<'_> {
    pub(crate) fn archive_blocker(
        &self,
        slug: &str,
        queues: Option<&MessageQueues>,
        has_draft: impl FnOnce() -> bool,
    ) -> Option<&'static str> {
        if self.rejoining {
            return Some("后台会话正在接回");
        }
        if let Some(core) = self.core {
            if !core.permissions().is_empty() {
                return Some("有待审批操作");
            }
            if !core.questions().is_empty() {
                return Some("有待回答的问题");
            }
            if self.active_turn || core.phase.is_running() {
                return Some("会话运行中");
            }
            if self.configuring || !matches!(core.phase, Phase::Idle | Phase::Offline) {
                return Some("会话正在连接或配置");
            }
            if core.replies.has_pending() {
                return Some("有尚未确认的消息");
            }
        }
        let Some(queues) = queues else {
            return Some("无法读取待发队列");
        };
        if queues.has_target(slug) {
            return Some("有待处理的协作任务");
        }
        if queues.get(slug).is_some() {
            return Some("有排队消息");
        }
        has_draft().then_some("有未发送的草稿或附件")
    }

    fn helper_result(
        &self,
        task: &Conversation,
        messages: impl FnOnce(usize) -> Vec<Value>,
    ) -> Option<HelperResult> {
        let core = self.core?;
        if task.archived
            || task.helper_for.is_none()
            || self.rejoining
            || self.active_turn
            || !matches!(core.phase, Phase::Idle | Phase::Offline)
        {
            return None;
        }
        let replies = core.replies.completed_results(&task.slug)?;
        let messages = messages(MAX_MESSAGES);
        if replies.is_empty() && messages.is_empty() {
            return None;
        }
        Some(HelperResult {
            slug: task.slug.clone(),
            messages,
            replies,
        })
    }
}

pub(crate) fn helper_results<'a>(
    library: &Library,
    slugs: &[String],
    state: impl Fn(&str) -> SessionState<'a>,
    messages: impl Fn(&str, usize) -> Vec<Value>,
) -> Vec<HelperResult> {
    slugs
        .iter()
        .filter_map(|slug| {
            let (_, _, task) = library.session_workspace(slug)?;
            state(slug).helper_result(task, |limit| messages(slug, limit))
        })
        .collect()
}

pub(crate) fn finished_helpers<'a>(
    library: &Library,
    queues: &MessageQueues,
    state: impl Fn(&str) -> Option<SessionState<'a>>,
    has_draft: impl Fn(&Conversation) -> bool,
    messages: impl Fn(&str, usize) -> Vec<Value>,
) -> (Vec<String>, Vec<HelperResult>) {
    let mut slugs = Vec::new();
    let mut results = Vec::new();
    for task in library.sessions() {
        if !task.side_chat
            || task.helper_for.is_none()
            || task.archived
            || task.draft
            || task.is_group_member()
        {
            continue;
        }
        let slug = &task.slug;
        let Some(chat) = state(slug) else {
            continue;
        };
        if !chat.helper_finished
            || chat.has_error
            || queues.awaiting_callbacks(slug)
            || chat
                .archive_blocker(slug, Some(queues), || has_draft(task))
                .is_some()
        {
            continue;
        }
        if let Some(result) = chat.helper_result(task, |limit| messages(slug, limit)) {
            slugs.push(result.slug.clone());
            results.push(result);
        }
    }
    (slugs, results)
}
