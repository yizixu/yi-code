use crate::cli;
use crate::extensions::{ExtensionSelection, link_required_tools, required_tools};
use crate::i18n::t;
use crate::store::{CallbackRequest, Conversation, Library, MessageQueues, Project, WorkArea};
use crate::{agent::Agent, store::SessionLaunch};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use uuid::Uuid;
use yi_session::ErrorCode;
use yi_session::watch::{ListScope, Subscriptions, Topic};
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
        "project_key": project.project_key(),
        "workspace_ids": project.workspaces.iter().map(|w| &w.id).collect::<Vec<_>>()})
}

pub fn workspace_value(project: &Project, workspace: &WorkArea) -> Value {
    workspace_value_with_key(project, workspace, project.project_key().as_deref())
}

fn workspace_value_with_key(
    project: &Project,
    workspace: &WorkArea,
    project_key: Option<&str>,
) -> Value {
    json!({"id": workspace.id, "name": workspace.name, "project": dunce::simplified(&project.dir),
        "project_name": project.name(), "project_key": project_key,
        "selected_session_id": workspace.session().map(|task| &task.slug),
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
            "bot_id": task.bot_id,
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
                .context(ErrorCode::Conflict.message(t(
                    "The current question has changed; please re-read the session",
                    "当前问题已变化，请重新读取会话",
                )))?;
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
        ErrorCode::Conflict.message(t(
            "The request has ended or options have changed; please re-read the session",
            "请求已结束或选项已变化，请重新读取会话"
        ))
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
        cli::Session::WatchGroup { id } => {
            ensure!(
                library.group(id).is_some(),
                ErrorCode::SessionNotFound.message(t("Group chat not found", "找不到指定群聊"))
            );
            Topic::Group { id }
        }
        cli::Session::WatchList {
            workspace,
            archived,
            all,
        } => Topic::List(match (workspace, archived, all) {
            (None, false, true) => ListScope::All,
            (None, false, false) => ListScope::Directory,
            (Some(id), archived, false) => ListScope::Workspace { id, archived },
            _ => anyhow::bail!(t(
                "Invalid session list subscription scope",
                "会话列表订阅范围无效"
            )),
        }),
        _ => unreachable!(),
    };
    let initial = snapshot(&topic)?;
    Ok(subscriptions.subscribe(topic, client, initial))
}

pub struct GroupMemberWatchState<'a> {
    pub status: &'static str,
    pub stream_len: usize,
    pub pending_approvals: usize,
    pub pending_questions: usize,
    pub updated_at: Option<chrono::DateTime<chrono::Local>>,
    pub error: Option<&'a str>,
}

pub fn watch_snapshot<'a>(
    topic: &Topic,
    library: &Library,
    session: impl Fn(&Conversation, bool) -> Result<Value>,
    list: impl Fn(&ListScope) -> Result<Value>,
    group_member: impl Fn(&Conversation) -> GroupMemberWatchState<'a>,
) -> Result<Value> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    match topic {
        Topic::List(scope) => list(scope),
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
        Topic::Group { id } => {
            let (area, group) = library.group(*id).context(
                ErrorCode::SessionNotFound.message(t("Group chat not found", "找不到指定群聊")),
            )?;
            let mut revision = DefaultHasher::new();
            (&area.id, &group.name, &group.host).hash(&mut revision);
            for member in &group.members {
                (
                    &member.slug,
                    &member.name,
                    &member.model,
                    format!("{:?}", member.effort),
                    &member.fast,
                )
                    .hash(&mut revision);
                if let Some(task) = area.sessions.iter().find(|s| s.slug == member.slug) {
                    let row = group_member(task);
                    (
                        task.bot_id,
                        row.status,
                        row.stream_len,
                        row.pending_approvals,
                        row.pending_questions,
                        row.updated_at,
                        row.error,
                    )
                        .hash(&mut revision);
                }
            }
            Ok(json!({
                "group_id": id,
                "workspace_id": area.id,
                "revision": format!("{:016x}", revision.finish()),
            }))
        }
    }
}

pub struct ListState<'a> {
    pub status: &'static str,
    pub queue_count: usize,
    pub updated_at: Option<chrono::DateTime<chrono::Local>>,
    pub error: Option<&'a str>,
    pub unread: bool,
}

/// 版本只依赖内存中的列表字段。流式正文、历史文件和队列内容由单会话订阅处理。
pub fn list_snapshot<'a>(
    library: &Library,
    scope: &ListScope,
    provider_available: impl Fn(Agent) -> bool,
    state: impl Fn(&Conversation) -> ListState<'a>,
) -> Result<Value> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let (workspace, archived) = match scope {
        ListScope::Directory => (None, Some(false)),
        ListScope::Workspace { id, archived } => (Some(id.as_str()), Some(*archived)),
        ListScope::All => (None, None),
    };
    let mut revision = DefaultHasher::new();
    if matches!(scope, ListScope::All) {
        Agent::ALL.map(provider_available).hash(&mut revision);
        for bot in &library.global_bots {
            (bot.id, &bot.name, bot.agent).hash(&mut revision);
        }
    } else if matches!(scope, ListScope::Directory)
        || matches!(
            scope,
            ListScope::Workspace {
                archived: false,
                ..
            }
        )
    {
        for bot in &library.global_bots {
            (bot.id, &bot.name, bot.agent, &bot.avatar).hash(&mut revision);
        }
    }
    let mut found = false;
    for project in &library.projects {
        if workspace.is_some_and(|id| !project.workspaces.iter().any(|area| area.id == id)) {
            continue;
        }
        found = true;
        (project.name(), project.scratch).hash(&mut revision);
        if matches!(scope, ListScope::All) {
            project.dir.hash(&mut revision);
            project.project_key().hash(&mut revision);
        }
        for area in &project.workspaces {
            if workspace.is_some_and(|id| id != area.id) {
                continue;
            }
            (&area.id, &area.name).hash(&mut revision);
            if matches!(scope, ListScope::All) {
                area.worktree.hash(&mut revision);
            } else if matches!(scope, ListScope::Directory) {
                area.worktree.is_some().hash(&mut revision);
            }
            if matches!(scope, ListScope::Directory)
                || matches!(
                    scope,
                    ListScope::Workspace {
                        archived: false,
                        ..
                    }
                )
            {
                for group in &area.groups {
                    if matches!(scope, ListScope::Directory) {
                        (group.id, &group.name, group.members.len()).hash(&mut revision);
                        for member in &group.members {
                            if let Some(task) = area.sessions.iter().find(|s| s.slug == member.slug)
                            {
                                let row = state(task);
                                if !matches!(row.status, "offline" | "ready") {
                                    row.status.hash(&mut revision);
                                }
                            }
                        }
                    } else {
                        (group.id, &group.name, &group.host).hash(&mut revision);
                        for member in &group.members {
                            (
                                &member.slug,
                                &member.name,
                                &member.model,
                                format!("{:?}", member.effort),
                                &member.fast,
                            )
                                .hash(&mut revision);
                            if let Some(task) = area.sessions.iter().find(|s| s.slug == member.slug)
                            {
                                let row = state(task);
                                (
                                    task.bot_id,
                                    row.status,
                                    row.queue_count,
                                    row.updated_at,
                                    row.error,
                                )
                                    .hash(&mut revision);
                            }
                        }
                    }
                }
            }
            for task in &area.sessions {
                if task.is_group_member() || archived.is_some_and(|value| task.archived != value) {
                    continue;
                }
                let row = state(task);
                if matches!(scope, ListScope::Directory) {
                    // 移动端目录只显示工作区状态徽章。
                    if !matches!(row.status, "offline" | "ready") {
                        row.status.hash(&mut revision);
                    }
                    continue;
                }
                (
                    &task.slug,
                    &task.name,
                    task.agent.name(),
                    &task.helper_for,
                    row.status,
                    row.queue_count,
                    row.updated_at,
                    row.error,
                )
                    .hash(&mut revision);
                if matches!(scope, ListScope::Workspace { .. }) {
                    (
                        task.bot_id,
                        task.extensions
                            .as_ref()
                            .map(|ext| (&ext.skills, &ext.mcp_servers, &ext.tools)),
                    )
                        .hash(&mut revision);
                }
                if matches!(scope, ListScope::All) {
                    // 运行、排队或出错时，状态字符串无法单独反映未读标记。
                    (
                        task.archived,
                        task.closed,
                        task.draft,
                        task.bot_id,
                        task.side_chat,
                        task.allow_delegation,
                        !task.archived && row.unread,
                    )
                        .hash(&mut revision);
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
        "bot_id": task.bot_id,
        "extensions": task.extensions,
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
    check_skill_mentions(library, sender, &text)?;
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
            .projects
            .iter()
            .flat_map(|project| {
                let key = project.project_key();
                project.workspaces.iter().map(move |workspace| {
                    workspace_value_with_key(project, workspace, key.as_deref())
                })
            })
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
    let bots: Vec<_> = library
        .global_bots
        .iter()
        .map(|bot| {
            let mut item = json!({"id": bot.id, "name": bot.name, "agent": bot.agent});
            if let Some(avatar) = &bot.avatar {
                item["avatar"] = json!(avatar);
            }
            item
        })
        .collect();
    // Projects without a workspace have no row in the flat workspace list.
    let empty_projects: Vec<_> = library
        .projects
        .iter()
        .enumerate()
        .filter(|(_, project)| project.workspaces.is_empty())
        .map(|(index, project)| {
            json!({
                "index": index, "name": project.name(), "path": dunce::simplified(&project.dir)
            })
        })
        .collect();
    let current = json!({
        "project_index": library.selected,
        "workspace_id": library.workspace().map(|w| &w.id),
        "session_id": library.session().map(|s| &s.slug),
        "group_id": library.active_group(),
    });
    json!({
        "current": current,
        "global_bot_count": bots.len(),
        "global_bots": bots,
        "empty_projects": empty_projects,
        "workspaces": workspaces(library),
        "capabilities": {
            "session_watch": true,
            "session_watch_list": true,
            "session_watch_list_all": true,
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

/// 可挂载扩展的类别。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtensionKind {
    Skill,
    Mcp,
    Tool,
}

impl ExtensionKind {
    const ALL: [Self; 3] = [Self::Skill, Self::Mcp, Self::Tool];

    fn label(self) -> &'static str {
        match self {
            Self::Skill => t("skill", "技能"),
            Self::Mcp => t("MCP server", "MCP 服务"),
            Self::Tool => t("tool group", "工具组"),
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Mcp => "mcp",
            Self::Tool => "tool",
        }
    }

    fn get(self, selection: &ExtensionSelection) -> &BTreeSet<String> {
        match self {
            Self::Skill => &selection.skills,
            Self::Mcp => &selection.mcp_servers,
            Self::Tool => &selection.tools,
        }
    }

    fn get_mut(self, selection: &mut ExtensionSelection) -> &mut BTreeSet<String> {
        match self {
            Self::Skill => &mut selection.skills,
            Self::Mcp => &mut selection.mcp_servers,
            Self::Tool => &mut selection.tools,
        }
    }

    fn names(self, names: &cli::ExtensionNames) -> &[String] {
        match self {
            Self::Skill => &names.skills,
            Self::Mcp => &names.mcp_servers,
            Self::Tool => &names.tools,
        }
    }
}

/// 当前可挂载的技能、MCP 服务和工具组，用于校验名称并展开 all。
struct ExtensionCatalog {
    skills: BTreeSet<String>,
    disabled_skills: BTreeSet<String>,
    mcp_servers: BTreeMap<String, bool>,
}

impl ExtensionCatalog {
    fn load(dir: &Path) -> Result<Self> {
        let config = crate::extensions::Extensions::load(dir)?;
        Ok(Self {
            skills: crate::skills::list(dir)?
                .into_iter()
                .map(|skill| skill.name)
                .collect(),
            disabled_skills: config.disabled_skills,
            mcp_servers: config
                .mcp_servers
                .into_iter()
                .map(|(name, server)| (name, server.enabled))
                .collect(),
        })
    }

    fn enabled(&self, kind: ExtensionKind, name: &str) -> bool {
        match kind {
            ExtensionKind::Skill => {
                self.skills.contains(name) && !self.disabled_skills.contains(name)
            }
            ExtensionKind::Mcp => self.mcp_servers.get(name).copied().unwrap_or(false),
            ExtensionKind::Tool => crate::skills::TOOL_GROUPS.iter().any(|(id, _)| *id == name),
        }
    }

    /// 全选时保存当前全部可用项的具体名称。
    fn all(&self, kind: ExtensionKind) -> BTreeSet<String> {
        match kind {
            ExtensionKind::Skill => self
                .skills
                .difference(&self.disabled_skills)
                .cloned()
                .collect(),
            ExtensionKind::Mcp => self
                .mcp_servers
                .iter()
                .filter(|(_, enabled)| **enabled)
                .map(|(name, _)| name.clone())
                .collect(),
            ExtensionKind::Tool => crate::skills::TOOL_GROUPS
                .iter()
                .map(|(id, _)| (*id).to_owned())
                .collect(),
        }
    }

    /// 解析逗号分隔的名称，支持 all 和 none。
    fn parse(&self, kind: ExtensionKind, value: &str) -> Result<BTreeSet<String>> {
        match value.trim() {
            "all" => Ok(self.all(kind)),
            "none" => Ok(BTreeSet::new()),
            value => value
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(|name| {
                    let label = kind.label();
                    ensure!(
                        self.enabled(kind, name),
                        crate::tf!(
                            "Unknown or disabled {label}: {name}",
                            "未知或已停用的{label}：{name}"
                        )
                    );
                    Ok(name.to_owned())
                })
                .collect(),
        }
    }
}

fn difference(left: &ExtensionSelection, right: &ExtensionSelection) -> ExtensionSelection {
    let mut result = ExtensionSelection::default();
    for kind in ExtensionKind::ALL {
        *kind.get_mut(&mut result) = kind
            .get(left)
            .difference(kind.get(right))
            .cloned()
            .collect();
    }
    result
}

fn describe(selection: &ExtensionSelection) -> String {
    ExtensionKind::ALL
        .into_iter()
        .flat_map(|kind| {
            kind.get(selection)
                .iter()
                .map(move |name| format!("{}:{name}", kind.prefix()))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// 托管会话只能授予自身已挂载的扩展，新增项须在发起会话的选择内。
fn ensure_no_escalation(
    library: &Library,
    sender: Option<&str>,
    before: &ExtensionSelection,
    after: &ExtensionSelection,
) -> Result<()> {
    let Some(sender) = sender else {
        return Ok(());
    };
    let extra = difference(
        &difference(after, before),
        &library.session_extensions(sender),
    );
    let names = describe(&extra);
    ensure!(
        extra.count() == 0,
        ErrorCode::Forbidden.message(crate::tf!(
            "A managed session can only grant extensions it already has; ask the user to mount them in the app or a regular terminal: {names}",
            "托管会话只能授予自身已挂载的扩展，请由用户在应用或普通终端中挂载：{names}"
        ))
    );
    Ok(())
}

pub fn check_skill_mentions(library: &Library, sender: Option<&str>, text: &str) -> Result<()> {
    if sender.is_some() && text.contains("[skill:") {
        let mut requested = ExtensionSelection::default();
        requested
            .skills
            .extend(crate::skills::mentions(text).into_iter().map(str::to_owned));
        link_required_tools(&mut requested);
        ensure_no_escalation(library, sender, &ExtensionSelection::default(), &requested)?;
    }
    Ok(())
}

/// 按 all、none 或逗号分隔名称替换传入的类别，并为内置技能补齐所需工具组。
pub fn update_selection(
    dir: &Path,
    selection: &mut ExtensionSelection,
    skills: Option<&str>,
    mcp_servers: Option<&str>,
    tools: Option<&str>,
) -> Result<Vec<String>> {
    let values = [
        (ExtensionKind::Skill, skills),
        (ExtensionKind::Mcp, mcp_servers),
        (ExtensionKind::Tool, tools),
    ];
    if values.iter().all(|(_, value)| value.is_none()) {
        return Ok(Vec::new());
    }
    let catalog = ExtensionCatalog::load(dir)?;
    for (kind, value) in values {
        if let Some(value) = value {
            *kind.get_mut(selection) = catalog.parse(kind, value)?;
        }
    }
    Ok(link_required_tools(selection))
}

/// 解析 session new 的扩展参数。三项都未传时返回 None，新会话跟随默认。
pub fn new_session_extensions(
    library: &Library,
    dir: &Path,
    sender: Option<&str>,
    args: &cli::ExtensionArgs,
) -> Result<Option<(ExtensionSelection, Vec<String>)>> {
    if args.is_empty() {
        return Ok(None);
    }
    let mut selection = ExtensionSelection::default();
    let linked = update_selection(
        dir,
        &mut selection,
        args.skills.as_deref(),
        args.mcp_servers.as_deref(),
        args.tools.as_deref(),
    )?;
    ensure_no_escalation(library, sender, &ExtensionSelection::default(), &selection)?;
    Ok(Some((selection, linked)))
}

pub fn add_extensions_receipt(
    receipt: &mut Value,
    selection: &ExtensionSelection,
    linked: &[String],
) {
    receipt["extensions"] = json!(selection);
    receipt["added_tools"] = json!(linked);
}

pub enum ExtensionsCommand {
    Now(Value),
    Save {
        slug: String,
        selection: Option<ExtensionSelection>,
        receipt: Value,
    },
}

fn extensions_value(
    slug: &str,
    task: &Conversation,
    custom: bool,
    selection: &ExtensionSelection,
    linked: &[String],
) -> Value {
    json!({
        "session_id": slug,
        "bot_id": task.bot_id,
        "custom": custom,
        "skills": selection.skills,
        "mcp_servers": selection.mcp_servers,
        "tools": selection.tools,
        "count": selection.count(),
        "added_tools": linked,
    })
}

/// 校验 session extensions 子命令并算出要保存的选择，由宿主用 Store 持久化。
pub fn prepare_extensions(
    library: &Library,
    dir: &Path,
    sender: Option<&str>,
    action: cli::SessionExtensions,
    resolve: impl FnOnce(&str) -> Result<String>,
) -> Result<ExtensionsCommand> {
    use cli::SessionExtensions as E;
    let (E::List { id }
    | E::Add { id, .. }
    | E::Remove { id, .. }
    | E::Clear { id }
    | E::Reset { id }) = &action;
    let slug = resolve(id)?;
    let (_, _, task) = library
        .session_workspace(&slug)
        .context(ErrorCode::SessionNotFound.message(t("Session not found", "找不到指定会话")))?;
    ensure!(
        !task.is_group_member() && library.member_group(&slug).is_none(),
        t(
            "Access group member sessions via the group command",
            "群成员会话请通过 group 命令访问"
        )
    );
    let current = library.session_extensions(&slug);
    let custom = task.extensions.is_some();
    if matches!(action, E::List { .. }) {
        return Ok(ExtensionsCommand::Now(extensions_value(
            &slug,
            task,
            custom,
            &current,
            &[],
        )));
    }
    ensure!(
        !task.archived,
        ErrorCode::SessionNotFound.message(t("Session is archived", "会话已归档"))
    );
    ensure!(
        sender != Some(slug.as_str()),
        ErrorCode::Forbidden.message(t(
            "A managed session cannot change its own extensions; ask the user to change them in the app or a regular terminal",
            "托管会话不能修改自身扩展，请由用户在应用或普通终端中修改"
        ))
    );
    let mut linked = Vec::new();
    let next = match action {
        E::Add { names, .. } => {
            let catalog = ExtensionCatalog::load(dir)?;
            let mut next = current.clone();
            for kind in ExtensionKind::ALL {
                for value in kind.names(&names) {
                    let parsed = catalog.parse(kind, value)?;
                    kind.get_mut(&mut next).extend(parsed);
                }
            }
            linked = link_required_tools(&mut next);
            Some(next)
        }
        E::Remove { names, .. } => {
            let mut next = current.clone();
            for kind in ExtensionKind::ALL {
                for value in kind.names(&names) {
                    if value.trim() == "all" {
                        kind.get_mut(&mut next).clear();
                        continue;
                    }
                    for name in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        let label = kind.label();
                        ensure!(
                            kind.get(&current).contains(name),
                            crate::tf!("{label} is not mounted: {name}", "未挂载该{label}：{name}")
                        );
                        kind.get_mut(&mut next).remove(name);
                    }
                }
            }
            for skill in &next.skills {
                for tool in required_tools(skill) {
                    ensure!(
                        next.tools.contains(*tool) || !current.tools.contains(*tool),
                        crate::tf!(
                            "Skill {skill} requires tool group {tool}; remove the skill as well or keep the tool group",
                            "技能 {skill} 依赖工具组 {tool}，请同时移除该技能或保留该工具组"
                        )
                    );
                }
            }
            Some(next)
        }
        E::Clear { .. } => Some(ExtensionSelection::default()),
        E::Reset { .. } => None,
        E::List { .. } => unreachable!(),
    };
    // None 跟随 Bot 默认，普通会话为空。
    let effective = next.clone().unwrap_or_else(|| {
        task.bot_id
            .and_then(|id| library.global_bot(id))
            .map(|bot| bot.defaults.extensions.clone())
            .unwrap_or_default()
    });
    ensure_no_escalation(library, sender, &current, &effective)?;
    let mut receipt = extensions_value(&slug, task, next.is_some(), &effective, &linked);
    receipt["changed"] = json!(effective != current || next.is_some() != custom);
    Ok(ExtensionsCommand::Save {
        slug,
        selection: next,
        receipt,
    })
}

#[cfg(test)]
mod watch_tests {
    use super::*;
    use crate::store::{Checkout, Store};

    fn revision(library: &Library, scope: &ListScope, status: &'static str) -> Result<Value> {
        list_snapshot(
            library,
            scope,
            |_| true,
            |_| ListState {
                status,
                queue_count: 0,
                updated_at: None,
                error: None,
                unread: false,
            },
        )
    }

    #[test]
    fn only_all_lists_track_available_providers_even_without_sessions() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path().to_owned())?;
        let library = &store.library;
        let snapshot = |scope: &ListScope, enabled| {
            list_snapshot(
                library,
                scope,
                |agent| agent != Agent::PiChat || enabled,
                |_| unreachable!(),
            )
        };
        assert_ne!(
            snapshot(&ListScope::All, true)?,
            snapshot(&ListScope::All, false)?
        );
        for scope in [
            ListScope::Directory,
            ListScope::Workspace {
                id: "scratch".into(),
                archived: false,
            },
        ] {
            assert_eq!(snapshot(&scope, true)?, snapshot(&scope, false)?);
        }
        Ok(())
    }

    #[test]
    fn list_revision_is_scoped_to_visible_sessions_and_directory_badges() -> Result<()> {
        let data = tempfile::tempdir()?;
        let repo = tempfile::tempdir()?;
        let mut store = Store::open(data.path().to_owned())?;
        store.add_with_name(repo.path(), Some("项目".into()))?;
        let project = store.library.selected.unwrap();
        store.create_workspace(project, "开发".into(), Checkout::Project)?;
        let id = store.library.workspace().unwrap().id.clone();
        let workspace = |archived| ListScope::Workspace {
            id: id.clone(),
            archived,
        };
        let directory = revision(&store.library, &ListScope::Directory, "ready")?;
        let active = revision(&store.library, &workspace(false), "ready")?;
        let archived = revision(&store.library, &workspace(true), "ready")?;
        store.create_session(
            &id,
            "one".into(),
            "新会话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        assert_eq!(
            directory,
            revision(&store.library, &ListScope::Directory, "ready")?
        );
        assert_ne!(
            directory,
            revision(&store.library, &ListScope::Directory, "unread")?
        );
        assert_ne!(
            active,
            revision(&store.library, &workspace(false), "ready")?
        );
        assert_eq!(
            archived,
            revision(&store.library, &workspace(true), "ready")?
        );
        store.archive("one", true)?;
        assert_eq!(
            active,
            revision(&store.library, &workspace(false), "ready")?
        );
        assert_ne!(
            archived,
            revision(&store.library, &workspace(true), "archived")?
        );
        store.delete_workspace(&id)?;
        assert!(revision(&store.library, &workspace(false), "ready").is_err());
        Ok(())
    }

    #[test]
    fn all_lists_track_idle_and_archived_sessions_across_workspaces() -> Result<()> {
        let data = tempfile::tempdir()?;
        let repo = tempfile::tempdir()?;
        let mut store = Store::open(data.path().to_owned())?;
        let all = |store: &Store| revision(&store.library, &ListScope::All, "offline");
        let initial = all(&store)?;
        store.add_with_name(repo.path(), Some("项目".into()))?;
        let project = store.library.selected.unwrap();
        let empty_project = all(&store)?;
        assert_ne!(initial, empty_project);
        store.create_workspace(project, "开发".into(), Checkout::Project)?;
        let empty_workspace = all(&store)?;
        assert_ne!(empty_project, empty_workspace);
        let id = store.library.workspace().unwrap().id.clone();
        store.edit_workspace(&id, "测试".into(), Checkout::Project)?;
        let renamed_workspace = all(&store)?;
        assert_ne!(empty_workspace, renamed_workspace);
        store.create_session(
            "scratch",
            "one".into(),
            "对话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        let scratch = all(&store)?;
        assert_ne!(renamed_workspace, scratch);
        store.create_session(
            &id,
            "two".into(),
            "新会话".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;
        let active = all(&store)?;
        assert_ne!(scratch, active);
        store.rename_session("two", "会话改名".into())?;
        let renamed = all(&store)?;
        assert_ne!(active, renamed);
        store.archive("two", true)?;
        let archived = all(&store)?;
        assert_ne!(renamed, archived);
        store.archive("two", false)?;
        assert_eq!(renamed, all(&store)?);
        store.delete_session("two")?;
        assert_eq!(scratch, all(&store)?);
        Ok(())
    }
}

#[cfg(test)]
mod extension_tests {
    use super::*;
    use crate::store::{Checkout, Store};
    use cli::SessionExtensions as E;

    fn names(skills: &[&str], tools: &[&str]) -> cli::ExtensionNames {
        cli::ExtensionNames {
            skills: skills.iter().map(|name| (*name).to_owned()).collect(),
            mcp_servers: Vec::new(),
            tools: tools.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    fn prepare(
        store: &Store,
        dir: &Path,
        sender: Option<&str>,
        action: cli::SessionExtensions,
    ) -> Result<ExtensionsCommand> {
        prepare_extensions(&store.library, dir, sender, action, |id| Ok(id.to_owned()))
    }

    #[test]
    fn session_extensions_link_tools_and_block_escalation() -> Result<()> {
        let data = tempfile::tempdir()?;
        let repo = tempfile::tempdir()?;
        let dir = data.path();
        let mut store = Store::open(dir.to_owned())?;
        store.add_with_name(repo.path(), Some("项目".into()))?;
        let project = store.library.selected.unwrap();
        store.create_workspace(project, "开发".into(), Checkout::Project)?;
        let id = store.library.workspace().unwrap().id.clone();
        for slug in ["chat-a", "chat-b"] {
            store.create_session(
                &id,
                slug.into(),
                "会话".into(),
                Agent::CodexChat,
                SessionLaunch::Active,
            )?;
        }
        let skill = "yi-orchestration";
        let required = required_tools(skill);

        // 终端用户挂载内置技能时联动补齐所需工具组。
        let ExtensionsCommand::Save {
            slug,
            selection,
            receipt,
        } = prepare(
            &store,
            dir,
            None,
            E::Add {
                id: "chat-a".into(),
                names: names(&[skill], &[]),
            },
        )?
        else {
            panic!("expected save");
        };
        let selection = selection.unwrap();
        assert!(selection.skills.contains(skill));
        assert!(required.iter().all(|tool| selection.tools.contains(*tool)));
        assert_eq!(
            receipt["added_tools"].as_array().unwrap().len(),
            required.len()
        );
        store.set_session_extensions(&slug, Some(selection))?;

        // 托管会话不能修改自身扩展。
        assert!(
            prepare(
                &store,
                dir,
                Some("chat-a"),
                E::Clear {
                    id: "chat-a".into()
                }
            )
            .is_err()
        );
        // 普通会话默认为空，不能授予自身没有的扩展。
        assert!(
            prepare(
                &store,
                dir,
                Some("chat-b"),
                E::Add {
                    id: "chat-a".into(),
                    names: names(&["yi-advisor"], &[]),
                },
            )
            .is_err()
        );
        // 发起会话可以授予自身已挂载的扩展。
        assert!(
            prepare(
                &store,
                dir,
                Some("chat-a"),
                E::Add {
                    id: "chat-b".into(),
                    names: names(&[skill], &[]),
                },
            )
            .is_ok()
        );
        // 仍被技能依赖的工具组不能单独移除。
        if let Some(tool) = required.first() {
            assert!(
                prepare(
                    &store,
                    dir,
                    None,
                    E::Remove {
                        id: "chat-a".into(),
                        names: names(&[], &[*tool]),
                    },
                )
                .is_err()
            );
        }
        // 未挂载或未知的名称会被拒绝。
        assert!(
            prepare(
                &store,
                dir,
                None,
                E::Remove {
                    id: "chat-b".into(),
                    names: names(&["yi-code"], &[]),
                },
            )
            .is_err()
        );
        assert!(
            prepare(
                &store,
                dir,
                None,
                E::Add {
                    id: "chat-a".into(),
                    names: names(&["missing-skill"], &[]),
                },
            )
            .is_err()
        );

        // reset 恢复跟随 Bot，普通会话为空。
        let ExtensionsCommand::Save {
            selection, receipt, ..
        } = prepare(
            &store,
            dir,
            None,
            E::Reset {
                id: "chat-a".into(),
            },
        )?
        else {
            panic!("expected save");
        };
        assert!(selection.is_none());
        assert_eq!(receipt["count"], 0);
        assert_eq!(receipt["custom"], false);
        Ok(())
    }

    #[test]
    fn new_session_extensions_expand_all_and_none() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path().to_owned())?;
        let args = cli::ExtensionArgs {
            skills: Some("all".into()),
            mcp_servers: Some("none".into()),
            tools: None,
        };
        let (selection, _) =
            new_session_extensions(&store.library, data.path(), None, &args)?.unwrap();
        let skills: BTreeSet<String> = crate::skills::list(data.path())?
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        assert_eq!(selection.skills, skills);
        assert!(selection.mcp_servers.is_empty());
        assert!(
            new_session_extensions(
                &store.library,
                data.path(),
                None,
                &cli::ExtensionArgs::default()
            )?
            .is_none()
        );
        Ok(())
    }
}
