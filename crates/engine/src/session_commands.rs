use crate::cli;
use crate::i18n::t;
use crate::store::{CallbackRequest, Conversation, Library, MessageQueues, Project, WorkArea};
use crate::{agent::Agent, store::SessionLaunch};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;
use yi_session::ErrorCode;
use yi_session::watch::{Subscriptions, Topic};
use yi_session::{Input, Session, attachment::Attachments, question::Answer};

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
        "project_name": project.name(),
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
        [] => anyhow::bail!(ErrorCode::SessionNotFound.message(crate::tf!(
            "Session \"{id}\" not found (supports chat-/bot- session IDs or provider_session_id; run `session list --json` to inspect)",
            "找不到指定会话 \"{id}\"（支持 chat-/bot- 会话 ID 或 provider_session_id，可用 `session list --json` 查询）"
        ))),
        _ => {
            let joined = matches.join(", ");
            anyhow::bail!(crate::tf!(
                "provider_session_id \"{id}\" matched multiple sessions: {joined}; please specify an exact session ID",
                "provider_session_id \"{id}\" 匹配到多个会话：{joined}，请改用具体会话 ID"
            ))
        }
    }
}

pub fn creation_receipt(
    queues: &mut MessageQueues,
    workspace: &str,
    slug: &str,
    message: cli::SessionMessage,
    callback: Option<CallbackRequest>,
) -> Result<(Option<Uuid>, Value)> {
    let (first_message_id, mut value) = if message.text.is_some() || !message.attachments.is_empty()
    {
        let (text, attachments) = message_parts(message)?;
        let (id, receipt) = queues.dispatch(slug, text, attachments, callback)?;
        (Some(id), receipt)
    } else {
        ensure!(
            callback.is_none(),
            t(
                "Registering a callback requires initial task text, file, or attach",
                "登记回传需要首条任务 text、file 或 attach"
            )
        );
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
    if queues.is_in_flight_notification(id, message) {
        return Ok(json!({
            "session_id": id,
            "message_id": message,
            "state": "running",
            "steered": true,
            "session_status": status,
        }));
    }
    ensure!(
        queues
            .get(id)
            .is_some_and(|queue| queue.iter().any(|item| item.id == message)),
        crate::tf!(
            "Message {message} not found in this session. Verify the ID or check whether it has already left the queue",
            "此会话中找不到消息 {message}。请核对 ID，或检查消息是否已移出队列"
        )
    );
    Ok(json!({
        "session_id": id,
        "message_id": message,
        "state": "queued",
        "session_status": status,
    }))
}

pub struct SessionInfo<'a> {
    pub live: Option<WatchSession<'a>>,
    pub provider_id: Option<String>,
    pub queue_count: usize,
    pub has_draft: bool,
    pub status: &'static str,
    pub updated_at: Option<chrono::DateTime<chrono::Local>>,
    pub error: Option<&'a String>,
}

impl SessionInfo<'_> {
    pub fn value(&self, task: &Conversation, workspace: &str, config: Option<Value>) -> Value {
        let core = self.live.as_ref().map(|chat| chat.core);
        let mut result = json!({
            "id": task.slug, "name": task.name, "workspace_id": workspace,
            "helper_for": task.helper_for,
            "allow_delegation": task.allow_delegation,
            "side_chat": task.side_chat,
            "agent": task.agent.name(), "provider_session_id": self.provider_id,
            "queue_count": self.queue_count,
            "pending_approvals": core.map_or(0, |core| core.permissions().len()),
            "pending_questions": core.map_or(0, |core| core.questions().len()),
            "has_draft": self.has_draft,
            "status": self.status,
            "closed": task.closed, "draft": task.draft,
            "updated_at": self.updated_at.map(|time| time.to_rfc3339()),
            "error": self.error,
        });

        add_session_state(&mut result, self.live.as_ref(), self.status);
        if let (Some(core), Some(config)) = (core, config) {
            result["config"] = config;
            result["approvals"] = approvals(core);
            result["questions"] = questions(core);
        }
        result
    }
}

fn approvals(core: &yi_session::Session) -> Value {
    Value::Array(
        core.permissions()
            .iter()
            .map(|permission| {
                json!({
                    "id": permission.token,
                    "tool_call": permission.request.tool_call,
                    "options": permission.request.options,
                })
            })
            .collect(),
    )
}

fn questions(core: &Session) -> Value {
    Value::Array(
        core.questions()
            .iter()
            .map(|(token, question)| {
                let mut item = json!(question.redacted());
                item["id"] = json!(token);
                item
            })
            .collect(),
    )
}

pub fn respond(core: &mut Session, sender: Option<&str>, action: cli::Session) -> Result<Value> {
    use cli::Session as Action;
    crate::bot_commands::require_terminal_user(
        sender,
        t(
            "Approving requests and answering questions",
            "审批和回答问题",
        ),
    )?;
    let (request, input) = match action {
        Action::Approve {
            request,
            option,
            confirm,
            ..
        } => {
            ensure!(
                confirm,
                t(
                    "Please review the approval details and options, then confirm with --confirm",
                    "请核对审批内容和选项后使用 --confirm 确认"
                )
            );
            (
                request,
                Input::Decide(
                    request,
                    agent_client_protocol::v1::schema::PermissionOptionId::new(option),
                ),
            )
        }
        Action::Answer {
            request,
            values,
            decline,
            cancel,
            ..
        } => {
            let (_, question) = core
                .questions()
                .front()
                .filter(|(id, _)| *id == request)
                .context(t(
                    "The current question has changed; please re-read the session",
                    "当前问题已变化，请重新读取会话",
                ))?;
            let answer = match (values, decline, cancel) {
                (Some(values), false, false) => question.answer_from_json(&values)?,
                (None, true, false) => Answer::Decline,
                (None, false, true) => Answer::Cancel,
                _ => anyhow::bail!(t(
                    "Please specify one of --file, --decline, or --cancel",
                    "请指定 --file、--decline 或 --cancel 之一"
                )),
            };
            (request, Input::Answer(request, answer))
        }
        _ => unreachable!("only handles approve or answer"),
    };
    ensure!(
        core.send(input, None)?,
        t(
            "The request has ended or options have changed; please re-read the session",
            "请求已结束或选项已变化，请重新读取会话"
        )
    );
    Ok(json!({"accepted": true, "request_id": request}))
}

pub fn subscribe(
    subscriptions: &mut Subscriptions,
    client: Option<async_channel::Sender<std::sync::Arc<Value>>>,
    action: cli::Session,
    library: &Library,
    provider_id: impl Fn(&Conversation) -> Option<String>,
    snapshot: impl Fn(&Topic) -> Result<Value>,
) -> Result<Value> {
    let client = client.context(t("Missing subscription channel", "缺少订阅通道"))?;
    let topic = match action {
        cli::Session::Watch { id, history } => {
            let task = watch_target(library, &id, provider_id)?;
            Topic::Session {
                slug: task.slug.clone(),
                history,
            }
        }
        cli::Session::WatchList {
            workspace,
            archived,
        } => Topic::List {
            workspace,
            archived,
        },
        _ => unreachable!(),
    };
    let initial = snapshot(&topic)?;
    Ok(subscriptions.subscribe(topic, client, initial))
}

pub fn watch_snapshot(
    topic: &Topic,
    library: &Library,
    session: impl Fn(&Conversation, bool) -> Result<Value>,
    list: impl Fn(Option<&str>, bool) -> Result<Value>,
) -> Result<Value> {
    match topic {
        Topic::List {
            workspace,
            archived,
        } => list(workspace.as_deref(), *archived),
        Topic::Session { slug, history } => {
            let (_, area, task) = library
                .session_workspace(slug)
                .filter(|(_, _, task)| !task.archived && !task.is_group_member())
                .context(
                    ErrorCode::SessionNotFound.message(t("Session not found", "找不到指定会话")),
                )?;
            let mut value = session(task, *history)?;
            value["workspace_id"] = json!(area.id);
            Ok(value)
        }
    }
}

/// Observe list membership and live metadata without reading any session files or messages.
/// The directory only needs the workspace names and session statuses for its badges.
pub fn list_snapshot<'a>(
    library: &Library,
    workspace: Option<&str>,
    archived: bool,
    state: impl Fn(
        &Conversation,
    ) -> (
        &'static str,
        usize,
        Option<chrono::DateTime<chrono::Local>>,
        Option<&'a str>,
    ),
) -> Result<Value> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut revision = DefaultHasher::new();
    let mut found = false;
    for project in &library.projects {
        if workspace.is_some_and(|id| !project.workspaces.iter().any(|area| area.id == id)) {
            continue;
        }
        found = true;
        (project.name(), project.scratch).hash(&mut revision);
        for area in &project.workspaces {
            if workspace.is_some_and(|id| id != area.id) {
                continue;
            }
            (&area.id, &area.name).hash(&mut revision);
            for task in &area.sessions {
                if task.is_group_member() || task.archived != archived {
                    continue;
                }
                let (status, queued, updated, error) = state(task);
                if workspace.is_some() {
                    (
                        &task.slug,
                        &task.name,
                        task.agent.name(),
                        &task.helper_for,
                        status,
                        queued,
                        updated,
                        error,
                    )
                        .hash(&mut revision);
                } else if !matches!(status, "offline" | "ready") {
                    status.hash(&mut revision);
                }
            }
        }
    }
    ensure!(
        workspace.is_none() || found,
        ErrorCode::WorkspaceNotFound.message(t("Workspace not found", "找不到指定工作区"))
    );
    Ok(json!({"revision": format!("{:016x}", revision.finish())}))
}

pub fn watch_target<'a>(
    library: &'a Library,
    id: &str,
    provider_id: impl Fn(&Conversation) -> Option<String>,
) -> Result<&'a Conversation> {
    let slug = resolve_session(library, id, provider_id)?;
    let (_, _, task) = library
        .session_workspace(&slug)
        .context(t("Session not found", "找不到指定会话"))?;
    ensure!(
        !task.is_group_member() && library.member_group(&slug).is_none(),
        t(
            "Access group member sessions via the group command",
            "群成员会话请通过 group 命令访问"
        )
    );
    ensure!(
        !task.archived,
        ErrorCode::SessionNotFound.message(t("Session is archived", "会话已归档"))
    );
    Ok(task)
}

pub fn ensure_steer_turn(core: &Session, turn: Option<Uuid>) -> Result<()> {
    if let Some(turn) = turn {
        ensure!(
            core.active_turn_id() == Some(turn),
            ErrorCode::StaleTurn.message(t(
                "The specified turn has expired; please re-read the session",
                "指定轮次已过期，请重新读取会话"
            ))
        );
    }
    Ok(())
}

pub struct WatchSession<'a> {
    pub core: &'a Session,
    pub can_steer: bool,
    pub unread: bool,
    pub config_revision: u64,
    pub configuring: bool,
}

fn add_session_state(value: &mut Value, live: Option<&WatchSession<'_>>, status: &str) {
    let active = live.filter(|_| status != "archived");
    let turn = active.and_then(|chat| chat.core.active_turn_id());
    value["active_turn_id"] = json!(turn);
    value["can_steer"] =
        json!(status == "running" && turn.is_some() && active.is_some_and(|chat| chat.can_steer));
    value["unread"] = json!(active.is_some_and(|chat| chat.unread));
}

/// Keep the live end of a long response visible. Attachments stay in the host.
pub fn snapshot<'a>(
    task: &Conversation,
    session: Option<WatchSession<'_>>,
    status: &str,
    error: Option<&str>,
    queues: &MessageQueues,
    messages: impl DoubleEndedIterator<Item = crate::session_messages::RawMessage<'a>> + Clone,
    history: bool,
) -> Value {
    let core = session.as_ref().map(|chat| chat.core);
    let connected = session
        .as_ref()
        .filter(|chat| chat.core.connection().is_some());
    let config_revision = connected.as_ref().map_or(0, |chat| chat.config_revision);
    let configurable = connected
        .is_some_and(|chat| chat.core.phase == yi_session::Phase::Idle && !chat.configuring);
    let recent = if history {
        crate::session_messages::format_recent_messages(messages, 60, None, None)
    } else {
        let mut recent: Vec<_> = messages
            .rev()
            .take(20)
            .map(|message| {
                let start = message
                    .text
                    .ceil_char_boundary(message.text.len().saturating_sub(24 * 1024));
                json!({
                    "role": if message.is_user { "user" } else { "assistant" },
                    "text": &message.text[start..],
                    "truncated": start != 0,
                })
            })
            .collect();
        recent.reverse();
        recent
    };
    let queue = queues.get(&task.slug).into_iter().flatten().map(|item| {
        let attachments = &item.attachments;
        json!({
            "id": item.id,
            "text": yi_session::short(&item.text, 512),
            "notification": item.notification,
            "attachment_count": attachments.images.len() + attachments.files.len() + attachments.contexts.len(),
        })
    }).collect();
    let mut snapshot = json!({
        "session_id": task.slug,
        "name": task.name,
        "agent": task.agent.name(),
        "status": status,
        "config_revision": config_revision,
        "configurable": configurable,
        "error": error,
        "active_messages": core.map_or(&[][..], yi_session::Session::active_messages),
    });
    add_session_state(&mut snapshot, session.as_ref(), status);
    snapshot["messages"] = Value::Array(recent);
    snapshot["queue"] = Value::Array(queue);
    snapshot["approvals"] = core.map_or_else(|| json!([]), approvals);
    snapshot["questions"] = core.map_or_else(|| json!([]), questions);
    snapshot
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
            ErrorCode::WorkspaceNotFound.message(t("Workspace not found", "找不到指定工作区"))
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
    origin_turn: Option<Uuid>,
) -> Result<Option<CallbackRequest>> {
    if !notify && batch.is_none() {
        return Ok(None);
    }
    let source = sender.context(t(
        "Async callback requires a yi-code managed session identity",
        "异步回传需要 yi-code 托管会话身份",
    ))?;
    let (_, _, task) = library
        .session_workspace(source)
        .context(t("Originating session not found", "找不到发起会话"))?;
    ensure!(
        !task.archived && !task.draft && !task.is_group_member(),
        t(
            "Async callback requires a valid standalone originating session",
            "异步回传需要有效的独立发起会话"
        )
    );
    ensure!(
        !notification_turn,
        t(
            "Cannot register another callback during an async result summary turn",
            "异步结果汇总轮次不能再次登记回传"
        )
    );
    if let Some(name) = &batch {
        ensure!(
            !name.is_empty()
                && name.trim() == name
                && name.chars().count() <= 80
                && !name.contains(char::is_control),
            t(
                "Batch name must be 1 to 80 characters with no leading or trailing whitespace",
                "批次名需为 1 至 80 个字符，首尾不能有空白"
            )
        );
    }
    Ok(Some(CallbackRequest {
        source: source.to_owned(),
        batch,
        resume: true,
        origin_turn,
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
            t(
                "Standalone sessions already have full permissions and do not need allow_delegation",
                "独立会话本身具备完整权限，不需要 allow_delegation"
            )
        );
        ensure!(
            !has_callback,
            t(
                "Standalone sessions do not participate in helper callbacks; remove notify or batch",
                "独立会话不参与协助回传，请去掉 notify 或 batch"
            )
        );
    }
    let Some((parent, notification_turn)) = sender else {
        ensure!(
            !allow_delegation,
            t(
                "Multi-level collaboration must be initiated by a managed session",
                "多层协作需要托管会话发起"
            )
        );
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
        .context(t("Originating session not found", "找不到发起会话"))?;
    ensure!(
        !source.archived,
        t("Originating session is archived", "发起会话已归档")
    );
    ensure!(
        source.helper_for.is_none() || source.allow_delegation,
        t(
            "This helper session is not permitted to create sub-sessions; delegate from the originating session instead",
            "当前协作会话未获准继续创建会话，请由发起会话统一分派"
        )
    );
    ensure!(
        !notification_turn,
        t(
            "Cannot create another helper session during an async result summary turn",
            "异步结果汇总轮次不能再次创建协作会话"
        )
    );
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

fn message_parts(message: cli::SessionMessage) -> Result<(String, Attachments)> {
    let text = message.text.unwrap_or_default();
    ensure!(
        !text.trim().is_empty() || !message.attachments.is_empty(),
        t("Message content is empty", "消息内容为空")
    );
    Ok((text, message.attachments))
}

pub fn outgoing_message(
    library: &Library,
    sender: Option<&str>,
    id: &str,
    message: cli::SessionMessage,
) -> Result<(String, Attachments)> {
    let (mut text, attachments) = message_parts(message)?;
    if let Some(sender) = sender {
        ensure!(
            sender != id,
            t(
                "Please specify a different session as the recipient",
                "请指定另一个会话作为接收方"
            )
        );
        let (_, _, source) = library.session_workspace(sender).context(t(
            "Source session has been closed or removed",
            "来源会话已关闭或移除",
        ))?;
        let source_name = &source.name;
        text = crate::tf!(
            "Message from yi-code session \"{source_name}\" ({sender})\n\n{text}",
            "来自 yi-code 会话「{source_name}」({sender}) 的消息\n\n{text}"
        );
    }
    Ok((text, attachments))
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

pub fn projects(library: &Library) -> Value {
    Value::Array(
        library
            .projects
            .iter()
            .filter(|p| !p.scratch)
            .map(project_value)
            .collect(),
    )
}

pub fn workspaces(library: &Library) -> Value {
    Value::Array(
        library
            .workspaces()
            .map(|(p, w)| workspace_value(p, w))
            .collect(),
    )
}

pub fn workspace(library: &Library, id: &str) -> Result<Value> {
    let (project, area) = library.workspaces().find(|(_, w)| w.id == id).context(
        ErrorCode::WorkspaceNotFound.message(t("Workspace not found", "找不到指定工作区")),
    )?;
    Ok(workspace_value(project, area))
}

pub fn catalog(library: &Library, desktop: bool) -> Value {
    let global_bot_count = library.global_bots.len();
    let current = json!({
        "workspace_id": library.workspace().map(|w| &w.id),
        "session_id": library.session().map(|s| &s.slug),
        "group_id": library.active_group(),
    });
    json!({
        "current": current,
        "global_bot_count": global_bot_count,
        "workspaces": workspaces(library),
        "capabilities": {
            "session_watch": true,
            "session_watch_list": true,
            "session_mark_read": true,
            "session_steer_turn": true,
            "group_member_approve": true,
            "session_open": desktop,
            "provider_manage": desktop,
            "appearance_settings": desktop,
            "terminal": desktop,
        }
    })
}

#[cfg(test)]
mod watch_tests {
    use super::*;
    use crate::store::{Checkout, Store};

    #[test]
    fn list_revision_is_scoped_to_visible_sessions_and_directory_badges() -> Result<()> {
        let data = tempfile::tempdir()?;
        let repo = tempfile::tempdir()?;
        let mut store = Store::open(data.path().to_owned())?;
        store.add_with_name(repo.path(), Some("项目".into()))?;
        let project = store.library.selected.unwrap();
        store.create_workspace(project, "开发".into(), Checkout::Project)?;
        let id = store.library.workspace().unwrap().id.clone();
        let revision = |library: &Library, workspace: Option<&str>, archived, status| {
            list_snapshot(library, workspace, archived, |_| (status, 0, None, None))
        };
        let directory = revision(&store.library, None, false, "ready")?;
        let active = revision(&store.library, Some(&id), false, "ready")?;
        let archived = revision(&store.library, Some(&id), true, "ready")?;
        store.create_session(
            &id,
            "one".into(),
            "新会话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        assert_eq!(directory, revision(&store.library, None, false, "ready")?);
        assert_ne!(directory, revision(&store.library, None, false, "unread")?);
        assert_ne!(active, revision(&store.library, Some(&id), false, "ready")?);
        assert_eq!(
            archived,
            revision(&store.library, Some(&id), true, "ready")?
        );
        store.archive("one", true)?;
        assert_eq!(active, revision(&store.library, Some(&id), false, "ready")?);
        assert_ne!(
            archived,
            revision(&store.library, Some(&id), true, "archived")?
        );
        assert!(revision(&store.library, Some("missing"), false, "ready").is_err());
        Ok(())
    }
}
