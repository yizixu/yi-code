use crate::{
    session_commands,
    store::{Conversation, Library},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::HashSet;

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
