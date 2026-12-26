use crate::store::{CallbackRequest, Conversation, Library, MessageQueues, Project, WorkArea};
use crate::{
    agent::Agent,
    store::{Checkout, SessionLaunch},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use uuid::Uuid;
use yi_code::cli;

pub fn status(library: &Library, background: bool, busy: bool) -> Value {
    json!({
        "project": library.project().map(project_value),
        "workspace_id": library.workspace().map(|workspace| &workspace.id),
        "session_id": library.session().map(|session| &session.slug),
        "group_id": library.active_group(),
        "background": background,
        "busy": busy,
    })
}

pub fn project_value(project: &Project) -> Value {
    json!({"name": project.name(), "path": dunce::simplified(&project.dir), "git": project.is_git(),
        "workspace_ids": project.workspaces.iter().map(|w| &w.id).collect::<Vec<_>>()})
}

pub fn workspace_value(project: &Project, workspace: &WorkArea) -> Value {
    json!({"id": workspace.id, "name": workspace.name, "project": dunce::simplified(&project.dir),
        "directory": dunce::simplified(workspace.directory(project)), "worktree": workspace.worktree.as_deref().map(dunce::simplified),
        "scratch": project.scratch, "sessions": workspace.sessions.len().saturating_sub(workspace.groups.iter().map(|group|group.members.len()).sum()),"groups":workspace.groups.len()})
}

pub fn resolve_session(
    library: &Library,
    id: &str,
    provider_id: impl Fn(&Conversation) -> Option<String>,
) -> Result<String> {
    if library.session_workspace(id).is_some() {
        return Ok(id.to_owned());
    }
    let matches: Vec<&str> = library
        .sessions()
        .filter(|task| provider_id(task).as_deref() == Some(id))
        .map(|task| task.slug.as_str())
        .collect();
    match matches.as_slice() {
        [slug] => Ok((*slug).to_owned()),
        [] => anyhow::bail!(
            "找不到指定会话 \"{id}\"（支持 chat-/bot- 会话 ID 或 provider_session_id，可用 `session list --json` 查询）"
        ),
        _ => anyhow::bail!(
            "provider_session_id \"{id}\" 匹配到多个会话：{}，请改用具体会话 ID",
            matches.join(", ")
        ),
    }
}

pub fn creation_receipt(
    queues: &mut MessageQueues,
    workspace: &str,
    slug: &str,
    text: Option<String>,
    callback: Option<CallbackRequest>,
) -> Result<(Option<Uuid>, Value)> {
    let (first_message_id, mut value) = if let Some(text) = text {
        ensure!(!text.trim().is_empty(), "消息内容为空");
        let (id, receipt) = queues.dispatch(slug, text, callback)?;
        (Some(id), receipt)
    } else {
        ensure!(callback.is_none(), "登记回传需要首条任务 text 或 file");
        (None, json!({"session_id": slug, "notify_registered":false}))
    };
    value["workspace_id"] = json!(workspace);
    Ok((first_message_id, value))
}

pub fn finish_creation(value: &mut Value, session: &Conversation) {
    value["helper_for"] = json!(session.helper_for);
    value["side_chat"] = json!(session.side_chat);
    value["allow_delegation"] = json!(session.allow_delegation);
}

pub fn queued_status(
    queues: &MessageQueues,
    id: &str,
    message: Uuid,
    status: &str,
) -> Result<Value> {
    ensure!(
        queues
            .get(id)
            .is_some_and(|queue| queue.iter().any(|item| item.id == message)),
        "此会话中找不到消息 {message}。请核对 ID，或检查消息是否已移出队列"
    );
    Ok(json!({
        "session_id": id,
        "message_id": message,
        "state": "queued",
        "session_status": status,
    }))
}

pub fn workspace_target(
    library: &Library,
    project: &Path,
    new_worktree: bool,
    worktree: Option<PathBuf>,
) -> Result<(usize, Checkout)> {
    let path = project.canonicalize()?;
    let index = library
        .projects
        .iter()
        .position(|p| !p.scratch && p.dir.canonicalize().is_ok_and(|dir| dir == path))
        .context("请先添加此项目目录")?;
    let checkout = if new_worktree {
        Checkout::NewWorktree
    } else {
        worktree.map_or(Checkout::Project, Checkout::ExistingWorktree)
    };
    Ok((index, checkout))
}

pub struct SessionInfo<'a> {
    pub core: Option<&'a yi_session::Session>,
    pub provider_id: Option<String>,
    pub queue_count: usize,
    pub has_draft: bool,
    pub status: &'static str,
    pub updated_at: Option<chrono::DateTime<chrono::Local>>,
    pub error: Option<&'a String>,
}

impl SessionInfo<'_> {
    pub fn value(&self, task: &Conversation, workspace: &str, config: Option<Value>) -> Value {
        let mut result = json!({
            "id": task.slug, "name": task.name, "workspace_id": workspace,
            "helper_for": task.helper_for,
            "allow_delegation": task.allow_delegation,
            "side_chat": task.side_chat,
            "agent": task.agent.name(), "provider_session_id": self.provider_id,
            "queue_count": self.queue_count,
            "pending_approvals": self.core.map_or(0, |core| core.permissions().len()),
            "pending_questions": self.core.map_or(0, |core| core.questions().len()),
            "has_draft": self.has_draft,
            "status": self.status,
            "closed": task.closed, "draft": task.draft,
            "updated_at": self.updated_at.map(|time| time.to_rfc3339()),
            "error": self.error,
        });

        if let (Some(core), Some(config)) = (self.core, config) {
            result["config"] = config;
            result["approvals"] = json!(
                core.permissions()
                    .iter()
                    .map(|permission| json!({
                        "id": permission.token,
                        "tool_call": permission.request.tool_call,
                        "options": permission.request.options,
                    }))
                    .collect::<Vec<_>>()
            );
        }
        result
    }
}

pub fn list<'a>(
    library: &Library,
    action: cli::Session,
    info: impl Fn(&Conversation) -> SessionInfo<'a>,
) -> Result<Value> {
    let cli::Session::List {
        workspace,
        archived,
        side_chat,
        parent,
        since,
    } = action
    else {
        unreachable!()
    };
    if let Some(id) = &workspace {
        ensure!(
            library.workspaces().any(|(_, w)| w.id == *id),
            "找不到指定工作区"
        );
    }
    let cutoff = since
        .as_deref()
        .map(|raw| cli::parse_since_cutoff(raw, chrono::Local::now()))
        .transpose()?;
    let mut rows = Vec::new();
    for (_, area) in library
        .workspaces()
        .filter(|(_, w)| workspace.as_ref().is_none_or(|id| *id == w.id))
    {
        for task in &area.sessions {
            if task.is_group_member()
                || (!archived && task.archived)
                || (side_chat && !task.side_chat)
                || (parent.is_some() && task.helper_for != parent)
            {
                continue;
            }
            let info = info(task);
            if info.updated_at >= cutoff {
                rows.push((info.updated_at, info.value(task, &area.id, None)));
            }
        }
    }
    if cutoff.is_some() {
        rows.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    }
    Ok(Value::Array(
        rows.into_iter().map(|(_, value)| value).collect(),
    ))
}

pub fn callback_request(
    library: &Library,
    sender: Option<&str>,
    notify: bool,
    batch: Option<String>,
    notification_turn: bool,
) -> Result<Option<CallbackRequest>> {
    if !notify && batch.is_none() {
        return Ok(None);
    }
    let source = sender.context("异步回传需要 yi-code 托管会话身份")?;
    let (_, _, task) = library
        .session_workspace(source)
        .context("找不到发起会话")?;
    ensure!(
        !task.archived && !task.draft && !task.is_group_member(),
        "异步回传需要有效的独立发起会话"
    );
    ensure!(!notification_turn, "异步结果汇总轮次不能再次登记回传");
    if let Some(name) = &batch {
        ensure!(
            !name.is_empty()
                && name.trim() == name
                && name.chars().count() <= 80
                && !name.contains(char::is_control),
            "批次名需为 1 至 80 个字符，首尾不能有空白"
        );
    }
    Ok(Some(CallbackRequest {
        source: source.to_owned(),
        batch,
        resume: true,
    }))
}

pub fn session_launch(
    library: &Library,
    sender: Option<(&str, bool)>,
    target_workspace: &str,
    activate: bool,
    allow_delegation: bool,
    standalone: bool,
    has_callback: bool,
) -> Result<SessionLaunch> {
    if standalone {
        ensure!(
            !allow_delegation,
            "独立会话本身具备完整权限，不需要 allow_delegation"
        );
        ensure!(
            !has_callback,
            "独立会话不参与协助回传，请去掉 notify 或 batch"
        );
    }
    let Some((parent, notification_turn)) = sender else {
        ensure!(!allow_delegation, "多层协作需要托管会话发起");
        if standalone {
            return Ok(SessionLaunch::Regular { activate });
        }
        return Ok(if activate {
            SessionLaunch::CliActive
        } else {
            SessionLaunch::Background
        });
    };
    let (_, sender_workspace, source) = library
        .session_workspace(parent)
        .context("找不到发起会话")?;
    ensure!(!source.archived, "发起会话已归档");
    ensure!(
        source.helper_for.is_none() || source.allow_delegation,
        "当前协作会话未获准继续创建会话，请由发起会话统一分派"
    );
    ensure!(!notification_turn, "异步结果汇总轮次不能再次创建协作会话");
    if standalone {
        return Ok(SessionLaunch::Regular { activate });
    }
    if activate {
        return Ok(SessionLaunch::CliActive);
    }
    let same_workspace = sender_workspace.id == target_workspace;
    if !same_workspace && !has_callback && !allow_delegation {
        return Ok(SessionLaunch::Regular { activate: false });
    }
    Ok(SessionLaunch::Helper {
        parent: parent.to_owned(),
        allow_delegation,
        side_chat: same_workspace,
    })
}

pub fn message_text(
    library: &Library,
    sender: Option<&str>,
    id: &str,
    text: Option<String>,
) -> Result<String> {
    let mut text = text
        .filter(|text| !text.trim().is_empty())
        .context("消息内容为空")?;
    if let Some(sender) = sender {
        ensure!(sender != id, "请指定另一个会话作为接收方");
        let (_, _, source) = library
            .session_workspace(sender)
            .context("来源会话已关闭或移除")?;
        text = format!(
            "来自 yi-code 会话「{}」({sender}) 的消息\n\n{text}",
            source.name
        );
    }
    Ok(text)
}

pub fn provider_entry(
    agent: Agent,
    enabled: bool,
    available: bool,
    config: Option<Value>,
    error: Option<String>,
) -> Value {
    let mut entry = json!({
        "agent": crate::session_settings::provider_config_key(agent),
        "name": agent.name(),
        "enabled": enabled,
        "available": available,
        "cached": config.is_some(),
        "config": config,
    });
    if let Some(error) = error {
        entry["probe_error"] = json!(error);
    }
    entry
}

pub fn catalog(library: &Library) -> Value {
    let global_bot_count = library.global_bots.len();
    let current = json!({
        "workspace_id": library.workspace().map(|w| &w.id),
        "session_id": library.session().map(|s| &s.slug),
        "group_id": library.active_group(),
    });
    let workspaces: Vec<Value> = library
        .workspaces()
        .map(|(p, w)| workspace_value(p, w))
        .collect();
    json!({"current":current, "global_bot_count":global_bot_count, "workspaces":workspaces})
}
