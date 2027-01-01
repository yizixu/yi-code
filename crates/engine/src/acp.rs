use crate::cli::HostContext;
use crate::{
    command,
    i18n::t,
    question::{self, Answer, Question},
    store::Conversation,
};
use agent_client_protocol::{
    self as sdk, ByteStreams,
    schema::ProtocolVersion,
    v1::schema::{
        CancelNotification, ClientCapabilities, ConfigOptionUpdate, ContentBlock,
        CreateElicitationRequest, CreateElicitationResponse, ElicitationAcceptAction,
        ElicitationAction, ElicitationCapabilities, ElicitationFormCapabilities, ElicitationMode,
        ElicitationScope, EnvVariable, HttpHeader, ImageContent, Implementation, InitializeRequest,
        LoadSessionRequest, McpServer, McpServerHttp, McpServerStdio, Meta, NewSessionRequest,
        PermissionOptionId, PlanCapabilities, PromptRequest, RequestPermissionOutcome,
        RequestPermissionRequest, RequestPermissionResponse, ResumeSessionRequest,
        SelectedPermissionOutcome, SessionConfigId, SessionConfigKind, SessionConfigOption,
        SessionConfigOptionCategory, SessionConfigSelectOption, SessionConfigSelectOptions,
        SessionConfigValueId, SessionId, SessionNotification, SessionUpdate,
        SetSessionConfigOptionRequest, StopReason, TextContent,
    },
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
#[cfg(feature = "acp-smoke")]
use std::process::Stdio;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
#[cfg(any(test, feature = "acp-smoke"))]
use tokio::io::{AsyncBufReadExt, BufReader};
#[cfg(feature = "acp-smoke")]
use tokio::process::Command;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::oneshot,
    time::timeout,
};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use uuid::Uuid;
use yi_session::attachment::Attachments;

#[cfg(test)]
mod completion_tests;
mod mounts;
pub mod mux;
pub mod worker;
pub use yi_session::{ContextUsage, Event, Input, Restore, SavedSession, TokenBreakdown};

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatHost {
    pub cli: HostContext,
    pub memory: crate::memory::SessionMemory,
}

impl ChatHost {
    pub fn new(library: &crate::store::Library, dir: &std::path::Path, slug: &str) -> Option<Self> {
        let (project, workspace, task) = library.session_workspace(slug)?;
        let mut cli = crate::cli::HostContext::new(dir, &workspace.id, slug)?;
        cli.extensions = library.session_extensions(slug);
        let bot = task.bot_id.and_then(|id| library.global_bot(id));
        if let Some(bot) = bot {
            let prompt = bot.prompt.trim();
            if !prompt.is_empty() {
                cli = cli.with_persona_section(crate::tf!(
                    "[Bot Persona]\nCurrent identity: {}\nAlways follow the persona and working guidelines below when responding to the user:\n{}",
                    "[Bot 角色设定]\n当前身份：{}\n请始终遵循以下角色设定与工作准则响应用户：\n{}",
                    bot.name,
                    prompt
                ));
            }
        }
        Some(Self {
            cli,
            memory: crate::memory::SessionMemory {
                store: crate::memory::MemoryStore::new(dir),
                project: (!project.scratch).then(|| (project.memory_key(), project.name())),
                bot: bot.map(|bot| (bot.id, bot.name.clone())),
            },
        })
    }

    pub fn read_memory(&self, events: &async_channel::Sender<Event>) -> Option<String> {
        match self.memory.prompt_section() {
            Ok(section) => Some(section),
            Err(error) => {
                let _ = events.try_send(Event::PromptError(crate::tf!(
                    "Failed to read memory: {error:#}",
                    "读取记忆失败：{error:#}"
                )));
                None
            }
        }
    }
}

pub struct Connection {
    input: async_channel::Sender<Input>,
    _lifetime: oneshot::Sender<()>,
}

impl Connection {
    pub fn open(
        task: Conversation,
        directory: PathBuf,
        host: Option<ChatHost>,
    ) -> Result<(Self, async_channel::Receiver<Event>)> {
        let (input, commands) = async_channel::unbounded();
        let (events, output) = async_channel::unbounded();
        let (lifetime, closed) = oneshot::channel();
        let thread_name = match task.agent {
            crate::agent::Agent::CodexChat => "codex-chat",
            crate::agent::Agent::PiChat => "pi-rpc",
            _ => "antigravity-acp",
        };
        std::thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context(t("Failed to start chat worker thread", "无法启动聊天任务线程"))
                    .and_then(|runtime| {
                        runtime.block_on(async {
                            tokio::select! {
                                biased;
                                _ = closed => Ok(()),
                                result = mounts::run(task, directory, host, commands, &events) => result,
                            }
                        })
                    });
                if let Err(error) = result {
                    let _ = events.try_send(Event::Disconnected(format!("{error:#}")));
                }
            })?;
        Ok((
            Self {
                input,
                _lifetime: lifetime,
            },
            output,
        ))
    }

    pub fn send(&self, command: Input) -> bool {
        self.input.try_send(command).is_ok()
    }
}

pub const ANTIGRAVITY_FULL_ACCESS: &str = "full-access";
pub const COMPACT_TOOL_TITLE: &str = "压缩会话上下文";
pub const COMPACT_COMPLETED_MESSAGE: &str = "已完成当前会话上下文压缩。";

pub fn compact_tool_title() -> &'static str {
    t("Compact session context", COMPACT_TOOL_TITLE)
}

pub fn compact_completed_message() -> &'static str {
    t(
        "Session context compaction completed.",
        COMPACT_COMPLETED_MESSAGE,
    )
}

/// Extracts the slash command name (without leading `/`) when `text` starts with a
/// valid slash command token (such as `/compact`, `/review`, `/skill:foo`), ignoring
/// Unix file paths like `/usr/bin/env`.
pub fn parse_slash_command_name(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    let cmd = rest.split_whitespace().next()?;
    if cmd.is_empty()
        || !cmd
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
    {
        return None;
    }
    Some(cmd)
}

/// Parses `/compact [instructions]` (case-insensitive), returning the trimmed optional
/// instructions slice.
pub(crate) fn parse_compact_command(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    let (cmd, tail) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    cmd.eq_ignore_ascii_case("compact").then_some(tail)
}

pub fn is_compact_command(text: &str) -> bool {
    parse_compact_command(text).is_some()
}

/// Returns `true` when `text` is a normal user message eligible for `[yi-code CLI]`
/// host prompt prepending. Leading slash commands (`/compact`, `/review`, `/skill:foo`, …)
/// must start at byte 0 so backend runtimes recognize them; host injection is deferred
/// until the next normal user message.
pub(crate) fn should_inject_host_prompt(text: &str) -> bool {
    parse_slash_command_name(text).is_none()
}

fn apply_pending_host_prefix<'a>(
    text: &mut String,
    pending_host: &mut Option<&'a ChatHost>,
    events: &async_channel::Sender<Event>,
) -> std::ops::ControlFlow<()> {
    if should_inject_host_prompt(text)
        && let Some(host) = *pending_host
    {
        let Some(memory) = host.read_memory(events) else {
            return std::ops::ControlFlow::Break(());
        };
        let prefix = host.cli.prompt_prefix(&memory);
        text.insert_str(0, &prefix);
        let _ = events.try_send(Event::InjectedPrompt(prefix));
        *pending_host = None;
    }
    std::ops::ControlFlow::Continue(())
}

fn is_antigravity_full_access(value: &str) -> bool {
    value.eq_ignore_ascii_case(ANTIGRAVITY_FULL_ACCESS)
}

fn augment_antigravity_config_options(options: &mut [SessionConfigOption], skip_permissions: bool) {
    for option in options {
        if option.category != Some(SessionConfigOptionCategory::Mode) {
            continue;
        }
        let SessionConfigKind::Select(select) = &mut option.kind else {
            continue;
        };
        let full_access = SessionConfigSelectOption::new(ANTIGRAVITY_FULL_ACCESS, "Full access")
            .description(t(
                "Launch with --dangerously-skip-permissions to automatically skip all tool approvals",
                "以 --dangerously-skip-permissions 启动，自动跳过所有工具审批",
            ));
        match &mut select.options {
            SessionConfigSelectOptions::Ungrouped(choices) => {
                if !choices
                    .iter()
                    .any(|c| is_antigravity_full_access(c.value.0.as_ref()))
                {
                    choices.push(full_access);
                }
            }
            SessionConfigSelectOptions::Grouped(groups) => {
                let exists = groups.iter().any(|group| {
                    group
                        .options
                        .iter()
                        .any(|c| is_antigravity_full_access(c.value.0.as_ref()))
                });
                if !exists && let Some(last) = groups.last_mut() {
                    last.options.push(full_access);
                }
            }
            _ => {}
        }
        if skip_permissions {
            select.current_value = SessionConfigValueId::new(ANTIGRAVITY_FULL_ACCESS);
        }
    }
}

fn preserved_non_mode_configs(
    options: &[SessionConfigOption],
) -> Vec<(SessionConfigId, SessionConfigValueId)> {
    options
        .iter()
        .filter(|option| option.category != Some(SessionConfigOptionCategory::Mode))
        .filter_map(|option| {
            let SessionConfigKind::Select(select) = &option.kind else {
                return None;
            };
            Some((option.id.clone(), select.current_value.clone()))
        })
        .collect()
}

fn current_select_value<'a>(
    options: &'a [SessionConfigOption],
    id: &SessionConfigId,
) -> Option<&'a SessionConfigValueId> {
    options.iter().find_map(|option| {
        if &option.id != id {
            return None;
        }
        let SessionConfigKind::Select(select) = &option.kind else {
            return None;
        };
        Some(&select.current_value)
    })
}

fn has_model_config(options: &[SessionConfigOption]) -> bool {
    options.iter().any(|option| {
        option.category == Some(SessionConfigOptionCategory::Model)
            && matches!(
                &option.kind,
                SessionConfigKind::Select(select) if !select.current_value.0.is_empty()
            )
    })
}

#[derive(Default)]
struct Route {
    id: Option<SessionId>,
    turn: Option<Uuid>,
    cli_prefix: Option<String>,
    suppress_notifications: bool,
    pending: HashMap<Uuid, PendingPermission>,
    questions: HashMap<Uuid, oneshot::Sender<Answer>>,
}

struct PendingPermission {
    choices: Vec<PermissionOptionId>,
    reply: oneshot::Sender<PermissionOptionId>,
}

pub fn resolve_cwd(task: &Conversation, directory: &std::path::Path) -> Result<(PathBuf, PathBuf)> {
    ensure!(
        directory.is_dir(),
        "{}",
        t("Workspace directory does not exist", "工作区目录不存在")
    );
    let canonical = directory.canonicalize()?;
    if let Some(saved) = &task.acp {
        ensure!(
            canonical == saved.cwd,
            "{}",
            t(
                "Saved session working directory has changed",
                "已保存会话的工作目录已变化",
            )
        );
    }
    Ok((dunce::simplified(&canonical).to_owned(), canonical))
}

fn mcp_servers(host: Option<&ChatHost>, http: bool) -> Vec<McpServer> {
    let mut servers = Vec::new();
    if let Some(host) = host {
        for (name, server) in &host.cli.servers {
            use crate::extensions::Transport;
            match server {
                Transport::Stdio { command, args, env } => {
                    let env = env
                        .iter()
                        .map(|(key, value)| EnvVariable::new(key, value))
                        .collect();
                    servers.push(McpServer::Stdio(
                        McpServerStdio::new(name, command)
                            .args(args.clone())
                            .env(env),
                    ));
                }
                Transport::Http { url, headers } if http => {
                    let headers = headers
                        .iter()
                        .map(|(key, value)| HttpHeader::new(key, value))
                        .collect();
                    servers.push(McpServer::Http(
                        McpServerHttp::new(name, url).headers(headers),
                    ));
                }
                Transport::Http { .. } => {}
            }
        }
    }
    servers
}

async fn connect(
    task: Conversation,
    directory: PathBuf,
    commands: async_channel::Receiver<Input>,
    events: &async_channel::Sender<Event>,
    host: Option<&ChatHost>,
) -> Result<()> {
    let (cwd, canonical) = resolve_cwd(&task, &directory)?;
    let agent = task.agent;
    let is_antigravity = agent == crate::agent::Agent::AntigravityChat;
    let mut skip_permissions = is_antigravity
        && task
            .permission_mode
            .as_ref()
            .is_some_and(|mode| is_antigravity_full_access(mode.value.0.as_ref()));
    let mut active_session: Option<SessionId> = task.acp.as_ref().map(|saved| saved.id.clone());
    let mut restarting = false;
    let mut target_mode: Option<(SessionConfigId, SessionConfigValueId)> = None;
    let mut preserve_configs: Vec<(SessionConfigId, SessionConfigValueId)> = Vec::new();
    let mut carry_pending_host: Option<Option<&ChatHost>> = None;
    let mut carry_pending_model: Option<(SessionConfigId, SessionConfigValueId)> = None;

    enum SessionExit<'a> {
        Done,
        RestartAntigravity {
            session_id: SessionId,
            skip_permissions: bool,
            target_mode: Option<(SessionConfigId, SessionConfigValueId)>,
            preserve_configs: Vec<(SessionConfigId, SessionConfigValueId)>,
            pending_host: Option<&'a ChatHost>,
            pending_model: Option<(SessionConfigId, SessionConfigValueId)>,
        },
    }

    match agent {
        crate::agent::Agent::CodexChat => {
            anyhow::bail!(
                "{}",
                t(
                    "Codex uses the App-Server protocol and is not launched via ACP",
                    "Codex 使用 App-Server 协议，不通过 ACP 启动",
                )
            )
        }
        crate::agent::Agent::PiChat => {
            anyhow::bail!(
                "{}",
                t(
                    "Pi uses the RPC protocol and is not launched via ACP",
                    "Pi 使用 RPC 协议，不通过 ACP 启动",
                )
            )
        }
        crate::agent::Agent::AntigravityChat
        | crate::agent::Agent::OpenCodeChat
        | crate::agent::Agent::CodeBuddyChat => {}
    }

    struct AcpTransport {
        stdin: Pin<Box<dyn AsyncWrite + Send>>,
        stdout: Pin<Box<dyn AsyncRead + Send>>,
        child: Option<(tokio::process::Child, crate::command::Job)>,
        stderr_handle: Option<tokio::task::JoinHandle<()>>,
    }

    loop {
        let stderr_tail = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(24)));
        let AcpTransport {
            stdin,
            stdout,
            child: mut spawned_child,
            stderr_handle,
        } = {
            #[cfg(not(feature = "acp-smoke"))]
            {
                let kind = match agent {
                    crate::agent::Agent::AntigravityChat => {
                        mux::MuxKind::Antigravity { skip_permissions }
                    }
                    crate::agent::Agent::OpenCodeChat => mux::MuxKind::OpenCode,
                    crate::agent::Agent::CodeBuddyChat => mux::MuxKind::CodeBuddy,
                    crate::agent::Agent::CodexChat | crate::agent::Agent::PiChat => unreachable!(),
                };
                let data_dir = host.map_or_else(crate::cli::default_data_dir, |h| {
                    h.cli.data_dir().to_owned()
                });
                let cli_exe = host.map(|h| h.cli.executable());
                let stream = mux::connect_kind(&data_dir, cli_exe, kind).await?;
                let (reader, writer) = tokio::io::split(stream);
                AcpTransport {
                    stdin: Box::pin(writer),
                    stdout: Box::pin(reader),
                    child: None,
                    stderr_handle: None,
                }
            }
            #[cfg(feature = "acp-smoke")]
            {
                // Use the fixture only in isolated acceptance builds.
                let script =
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/acp-fixture.py");
                let mut command = command::command(&command::executable(if cfg!(windows) {
                    "python.exe"
                } else {
                    "python3"
                })?);
                command
                    .arg(script)
                    .env("YI_CODE_ACP_TEST_SESSION", &task.slug);
                if skip_permissions {
                    command.env("YI_CODE_ACP_SKIP_PERMISSIONS", "1");
                }
                if let Some(host) = host {
                    host.cli.configure(&mut command);
                }
                let job = crate::command::process_job().context(t(
                    "Failed to create ACP process job",
                    "无法创建 ACP 进程作业",
                ))?;
                #[cfg(unix)]
                std::os::unix::process::CommandExt::process_group(&mut command, 0);
                let mut child = Command::from(command)
                    .current_dir(&cwd)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()
                    .with_context(|| {
                        crate::tf!(
                            "Failed to start {} ACP",
                            "无法启动 {} ACP",
                            task.agent.name()
                        )
                    })?;
                crate::command::assign_child_job(&job, &child).context(t(
                    "Failed to bind ACP process to session lifecycle",
                    "无法将 ACP 进程绑定到会话生命周期",
                ))?;
                let stdin = child
                    .stdin
                    .take()
                    .context(t("ACP is missing standard input", "ACP 缺少标准输入"))?;
                let stdout = child
                    .stdout
                    .take()
                    .context(t("ACP is missing standard output", "ACP 缺少标准输出"))?;
                let stderr_handle = child.stderr.take().map(|stream| {
                    let tail = stderr_tail.clone();
                    tokio::spawn(async move {
                        let mut reader = BufReader::new(stream);
                        let mut buf = Vec::new();
                        loop {
                            buf.clear();
                            match reader.read_until(b'\n', &mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    let line = String::from_utf8_lossy(&buf)
                                        .trim_end_matches(['\r', '\n'])
                                        .trim()
                                        .to_owned();
                                    if !line.is_empty() {
                                        let clipped: String = line.chars().take(240).collect();
                                        let mut guard = tail.lock().unwrap();
                                        if guard.len() >= 20 {
                                            guard.pop_front();
                                        }
                                        guard.push_back(clipped);
                                    }
                                }
                            }
                        }
                    })
                });
                AcpTransport {
                    stdin: Box::pin(stdin),
                    stdout: Box::pin(stdout),
                    child: Some((child, job)),
                    stderr_handle,
                }
            }
        };
        let transport = ByteStreams::new(stdin.compat_write(), stdout.compat());

        let route = Arc::new(Mutex::new(Route {
            suppress_notifications: restarting,
            ..Route::default()
        }));
        let updates = route.clone();
        let permissions = route.clone();
        let questions = route.clone();
        let update_events = events.clone();
        let permission_events = events.clone();
        let question_events = events.clone();
        let load_id = active_session.clone();
        let restart_target_mode = target_mode.take();
        let restart_preserve_configs = std::mem::take(&mut preserve_configs);
        let restart_pending_host = carry_pending_host.take();
        let mut pending_model = carry_pending_model.take();
        let client = sdk::Client.v1()
            .on_receive_notification(
                async move |mut event: SessionNotification, _| {
                    let mut route = updates.lock().unwrap();
                    if route.id.as_ref() == Some(&event.session_id) {
                        if route.suppress_notifications {
                            return Ok(());
                        }
                        if is_antigravity
                            && let SessionUpdate::ConfigOptionUpdate(update) = &mut event.update
                        {
                            augment_antigravity_config_options(
                                &mut update.config_options,
                                skip_permissions,
                            );
                        }
                        if let SessionUpdate::UserMessageChunk(chunk) = &event.update
                            && let ContentBlock::Text(text) = &chunk.content
                            && text.text.contains("[yi-code CLI]")
                        {
                            let user_text = crate::cli::user_text(&text.text);
                            if user_text.len() < text.text.len() {
                                let prefix = &text.text[..text.text.len() - user_text.len()];
                                route.cli_prefix = Some(prefix.to_owned());
                                let _ = update_events.try_send(Event::InjectedPrompt(prefix.to_owned()));
                            }
                        }
                        let _ = update_events.try_send(Event::Update(Box::new(event.update)));
                    }
                    Ok(())
                },
                sdk::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: RequestPermissionRequest, responder, connection| {
                    let token = Uuid::new_v4();
                    let cancellation = responder.cancellation();
                    let (reply, selected) = oneshot::channel();
                    let turn = {
                        let mut route = permissions.lock().unwrap();
                        if let Some(turn) = route.turn
                            && route.id.as_ref() == Some(&request.session_id)
                            && !request.options.is_empty()
                        {
                            route.pending.insert(token, PendingPermission {
                                choices: request.options.iter().map(|choice| choice.option_id.clone()).collect(),
                                reply,
                            });
                            permission_events.try_send(Event::Permission(token, Box::new(request))).ok().map(|()| turn)
                        } else {
                            None
                        }
                    };
                    let Some(turn) = turn else {
                        permissions.lock().unwrap().pending.remove(&token);
                        return responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                    };
                    // Keep the SDK's incoming message loop available during human review.
                    let permissions = permissions.clone();
                    let events = permission_events.clone();
                    connection.spawn(async move {
                        let selected = tokio::select! {
                            biased;
                            _ = cancellation.cancelled() => None,
                            choice = selected => choice.ok(),
                        };
                        let mut route = permissions.lock().unwrap();
                        route.pending.remove(&token);
                        let _ = events.try_send(Event::PermissionClosed(token));
                        let outcome = if route.turn == Some(turn) {
                            selected.map(|id| RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id)))
                        } else {
                            None
                        };
                        responder.respond(RequestPermissionResponse::new(
                            outcome.unwrap_or(RequestPermissionOutcome::Cancelled),
                        ))
                    })
                },
                sdk::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: CreateElicitationRequest, responder, connection| {
                    let ElicitationMode::Form(form) = request.mode else {
                        return responder.respond_with_error(sdk::Error::invalid_params());
                    };
                    let ElicitationScope::Session(scope) = form.scope else {
                        return responder.respond(CreateElicitationResponse::new(ElicitationAction::Cancel));
                    };
                    let Some(question) = Question::from_schema(String::new(), request.message, &form.requested_schema) else {
                        return responder.respond_with_error(sdk::Error::invalid_params());
                    };
                    let cancellation = responder.cancellation();
                    let token = Uuid::new_v4();
                    let (reply, answer) = oneshot::channel();
                    let turn = {
                        let mut route = questions.lock().unwrap();
                        if let Some(turn) = route.turn
                            && route.id.as_ref() == Some(&scope.session_id)
                            && question_events.try_send(Event::Question(token, question)).is_ok()
                        {
                            route.questions.insert(token, reply);
                            Some(turn)
                        } else {
                            None
                        }
                    };
                    let Some(turn) = turn else {
                        return responder.respond(CreateElicitationResponse::new(ElicitationAction::Cancel));
                    };
                    let questions = questions.clone();
                    let events = question_events.clone();
                    connection.spawn(async move {
                        let answer = tokio::select! {
                            biased;
                            _ = cancellation.cancelled() => Answer::Cancel,
                            answer = answer => answer.unwrap_or(Answer::Cancel),
                        };
                        let mut route = questions.lock().unwrap();
                        route.questions.remove(&token);
                        let _ = events.try_send(Event::QuestionClosed(token));
                        let action = match answer {
                            Answer::Submit(ref values) if route.turn == Some(turn) => {
                                ElicitationAction::Accept(ElicitationAcceptAction::new().content(question::acp_content(values)))
                            }
                            Answer::Decline if route.turn == Some(turn) => ElicitationAction::Decline,
                            _ => ElicitationAction::Cancel,
                        };
                        responder.respond(CreateElicitationResponse::new(action))
                    })
                },
                sdk::on_receive_request!(),
            )
            .connect_with(transport, async |wire: sdk::v1::ConnectionTo<sdk::Agent>| {
                let hello = InitializeRequest::new(ProtocolVersion::V1)
                    .client_info(Implementation::new("yi-code", crate::VERSION))
                    .client_capabilities(
                        ClientCapabilities::new()
                            .elicitation(
                                ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
                            )
                            .plan(PlanCapabilities::new()),
                    );
                let init = match timeout(Duration::from_secs(30), wire.send_request(hello).block_task()).await {
                    Ok(Ok(init)) => init,
                    Ok(Err(error)) => {
                        let summary = format_stderr_summary(&stderr_tail);
                        return Ok(Err(protocol_error_with_stderr(
                            agent,
                            t("initialization", "初始化"),
                            &error,
                            summary.as_deref(),
                        )));
                    }
                    Err(_) => {
                        return Ok(Err(anyhow::anyhow!(
                            "{}",
                            t("Timed out waiting for ACP initialization", "等待 ACP 初始化超时")
                        )));
                    }
                };
                if init.protocol_version != ProtocolVersion::V1 {
                    return Ok(Err(anyhow::anyhow!(
                        "{}",
                        t("Unsupported ACP protocol version", "ACP 协议版本不受支持")
                    )));
                }
                let use_steering_extension = supports_steering_extension(&init);
                let caps = init.agent_capabilities;
                let restore = if caps.load_session {
                    Restore::Load
                } else if caps.session_capabilities.resume.is_some() {
                    Restore::Resume
                } else {
                    Restore::Unavailable
                };
                // Loading a session may stream its history before the runtime acknowledges it.
                let restored = load_id.is_some();
                let (operation, deadline) = if restored {
                    (t("session restore", "恢复会话"), Duration::from_secs(120))
                } else {
                    (t("session creation", "创建会话"), Duration::from_secs(30))
                };
                let opened = timeout(deadline, async {
                    let servers = mcp_servers(host, caps.mcp_capabilities.http);
                    let (id, config) = if let Some(saved_id) = load_id {
                        route.lock().unwrap().id = Some(saved_id.clone());
                        let config = match restore {
                            Restore::Load => {
                                wire.send_request(LoadSessionRequest::new(saved_id.clone(), &cwd).mcp_servers(servers))
                                    .block_task().await.map_err(|error| protocol_error(agent, t("session loading", "加载会话"), &error))?.config_options
                            }
                            Restore::Resume => {
                                wire.send_request(ResumeSessionRequest::new(saved_id.clone(), &cwd).mcp_servers(servers))
                                    .block_task().await.map_err(|error| protocol_error(agent, t("session resume", "续接会话"), &error))?.config_options
                            }
                            Restore::Unavailable => anyhow::bail!(
                                "{}",
                                t(
                                    "The current runtime does not declare restore support; original session preserved",
                                    "当前运行时未声明恢复能力，原会话已保留",
                                )
                            ),
                        };
                        (saved_id, config)
                    } else {
                        let response = wire.send_request(NewSessionRequest::new(&cwd).mcp_servers(servers))
                            .block_task().await.map_err(|error| protocol_error(agent, t("session creation", "创建会话"), &error))?;
                        (response.session_id, response.config_options)
                    };
                    ensure!(
                        !id.0.is_empty(),
                        "{}",
                        t("Runtime did not return a valid session ID", "运行时未返回有效会话标识")
                    );
                    let mut guard = route.lock().unwrap();
                    guard.id = Some(id.clone());
                    guard.suppress_notifications = false;
                    Ok::<_, anyhow::Error>((id, config))
                }).await;
                let (id, mut config) = match opened {
                    Ok(Ok(opened)) => opened,
                    Ok(Err(error)) => return Ok(Err(error)),
                    Err(_) => {
                        return Ok(Err(anyhow::anyhow!(
                            "{}",
                            crate::tf!(
                                "Timed out waiting for ACP {operation}",
                                "等待 ACP {operation}超时"
                            )
                        )));
                    }
                };

                if restarting {
                    let mut latest = config.unwrap_or_default();
                    for (cfg_id, cfg_val) in restart_preserve_configs {
                        if current_select_value(&latest, &cfg_id) != Some(&cfg_val) {
                            let req = SetSessionConfigOptionRequest::new(id.clone(), cfg_id, cfg_val);
                            if let Ok(Ok(reply)) =
                                timeout(Duration::from_secs(15), wire.send_request(req).block_task())
                                    .await
                            {
                                latest = reply.config_options;
                            }
                        }
                    }
                    if let Some((model_id, model_val)) = pending_model.clone() {
                        if current_select_value(&latest, &model_id) == Some(&model_val) {
                            pending_model = None;
                        } else {
                            let req = SetSessionConfigOptionRequest::new(
                                id.clone(),
                                model_id,
                                model_val,
                            );
                            if let Ok(Ok(reply)) =
                                timeout(Duration::from_secs(15), wire.send_request(req).block_task())
                                    .await
                            {
                                latest = reply.config_options;
                                if has_model_config(&latest) {
                                    pending_model = None;
                                }
                            }
                        }
                    }
                    if let Some((mode_id, mode_val)) = restart_target_mode
                        && current_select_value(&latest, &mode_id) != Some(&mode_val)
                    {
                        let req = SetSessionConfigOptionRequest::new(id.clone(), mode_id, mode_val);
                        let reply = match timeout(
                            Duration::from_secs(30),
                            wire.send_request(req).block_task(),
                        )
                        .await
                        {
                            Ok(Ok(reply)) => reply,
                            Ok(Err(error)) => {
                                return Ok(Err(protocol_error(
                                    agent,
                                    t("permission mode switch", "切换权限模式"),
                                    &error,
                                )));
                            }
                            Err(_) => {
                                return Ok(Err(anyhow::anyhow!(
                                    "{}",
                                    t(
                                        "Timed out switching permission mode; reconnect to verify current settings",
                                        "切换权限模式超时，请重新连接以核对当前设置",
                                    )
                                )));
                            }
                        };
                        latest = reply.config_options;
                    } else if is_antigravity
                        && skip_permissions
                        && let Some((mode_id, fallback)) = latest.iter().find_map(|option| {
                            if option.category != Some(SessionConfigOptionCategory::Mode) {
                                return None;
                            }
                            let SessionConfigKind::Select(select) = &option.kind else {
                                return None;
                            };
                            if !select.current_value.0.eq_ignore_ascii_case("plan") {
                                return None;
                            }
                            let next = match &select.options {
                                SessionConfigSelectOptions::Ungrouped(choices) => choices
                                    .iter()
                                    .find(|c| c.value.0.eq_ignore_ascii_case("auto"))
                                    .or_else(|| {
                                        choices
                                            .iter()
                                            .find(|c| c.value.0.eq_ignore_ascii_case("default"))
                                    })
                                    .map(|c| c.value.clone()),
                                _ => None,
                            }?;
                            Some((option.id.clone(), next))
                        })
                    {
                        // Ensure switching from Plan -> Full access also exits plan-only execution.
                        let req = SetSessionConfigOptionRequest::new(id.clone(), mode_id, fallback);
                        if let Ok(Ok(reply)) =
                            timeout(Duration::from_secs(15), wire.send_request(req).block_task())
                                .await
                        {
                            latest = reply.config_options;
                        }
                    }
                    if is_antigravity {
                        augment_antigravity_config_options(&mut latest, skip_permissions);
                    }
                    if events.try_send(Event::ConfigSet(Ok(latest.clone()))).is_err() {
                        return Ok(Ok(SessionExit::Done));
                    }
                    config = Some(latest);
                } else {
                    if is_antigravity && let Some(opts) = &mut config {
                        augment_antigravity_config_options(opts, skip_permissions);
                    }
                    let session = SavedSession { id: id.clone(), cwd: canonical.clone() };
                    if events.try_send(Event::Ready(session, restore, config.clone())).is_err() {
                        return Ok(Ok(SessionExit::Done));
                    }
                }
                let _ = events.try_send(Event::SteeringSupported(
                    use_steering_extension || is_antigravity,
                ));

                let mut latest_config = config.unwrap_or_default();
                let mut pending_host = match restart_pending_host {
                    Some(carried) => carried,
                    None => {
                        let prefix = route.lock().unwrap().cli_prefix.take();
                        host.filter(|host| {
                            if restored && restore == Restore::Resume {
                                host.cli.refresh_prompt || !host.cli.skill_summaries.is_empty()
                            } else {
                                host.cli.prompt_needed(prefix.as_deref())
                            }
                        })
                    }
                };
                loop {
                    let input = tokio::select! {
                        biased;
                        _ = wire.incoming_closed() => return Ok(Err(anyhow::anyhow!("{}", t("ACP disconnected", "ACP 已断开连接")))),
                        input = commands.recv() => input,
                    };
                    match input {
                        Ok(Input::SetConfig(config_id, value, category)) => {
                            if is_antigravity && category == SessionConfigOptionCategory::Mode {
                                let want_skip = is_antigravity_full_access(value.0.as_ref());
                                if want_skip != skip_permissions {
                                    return Ok(Ok(SessionExit::RestartAntigravity {
                                        session_id: id,
                                        skip_permissions: want_skip,
                                        target_mode: (!want_skip).then_some((config_id, value)),
                                        preserve_configs: preserved_non_mode_configs(&latest_config),
                                        pending_host,
                                        pending_model,
                                    }));
                                }
                                if want_skip {
                                    augment_antigravity_config_options(&mut latest_config, true);
                                    let _ = events.try_send(Event::ConfigSet(Ok(latest_config.clone())));
                                    continue;
                                }
                            }
                            let operation = if category == SessionConfigOptionCategory::Mode {
                                t("permission mode switch", "切换权限模式")
                            } else {
                                t("model switch", "切换模型")
                            };
                            let request = SetSessionConfigOptionRequest::new(
                                id.clone(),
                                config_id.clone(),
                                value.clone(),
                            );
                            let result = tokio::select! {
                                _ = wire.incoming_closed() => return Ok(Err(anyhow::anyhow!(
                                    "{}",
                                    crate::tf!(
                                        "ACP disconnected during {operation}",
                                        "{operation}时 ACP 已断开"
                                    )
                                ))),
                                result = timeout(Duration::from_secs(30), wire.send_request(request).block_task()) => result,
                            };
                            let Ok(reply) = result else {
                                return Ok(Err(anyhow::anyhow!(
                                    "{}",
                                    crate::tf!(
                                        "Timed out during {operation}; reconnect to verify current settings",
                                        "{operation}超时，请重新连接以核对当前设置"
                                    )
                                )));
                            };
                            let config = match reply {
                                Ok(mut r) => {
                                    if is_antigravity {
                                        augment_antigravity_config_options(
                                            &mut r.config_options,
                                            skip_permissions,
                                        );
                                    }
                                    latest_config = r.config_options.clone();
                                    if category == SessionConfigOptionCategory::Model {
                                        if has_model_config(&latest_config) {
                                            pending_model = None;
                                        } else {
                                            pending_model = Some((config_id, value));
                                        }
                                    }
                                    Ok(r.config_options)
                                }
                                Err(e) => {
                                    if category == SessionConfigOptionCategory::Model
                                        && !has_model_config(&latest_config)
                                    {
                                        pending_model = Some((config_id, value));
                                    }
                                    Err(protocol_error(agent, operation, &e).to_string())
                                }
                            };
                            let _ = events.try_send(Event::ConfigSet(config));
                        }
                        Ok(Input::Prompt(mut text, attachments)) => {
                            if !has_model_config(&latest_config)
                                && let Some((model_id, model_val)) = pending_model.clone()
                            {
                                let req = SetSessionConfigOptionRequest::new(
                                    id.clone(),
                                    model_id,
                                    model_val,
                                );
                                let applied = tokio::select! {
                                    _ = wire.incoming_closed() => return Ok(Err(anyhow::anyhow!(
                                        "{}",
                                        t("ACP disconnected during model switch", "切换模型时 ACP 已断开")
                                    ))),
                                    result = timeout(Duration::from_secs(15), wire.send_request(req).block_task()) => result,
                                };
                                if let Ok(Ok(mut r)) = applied {
                                    if is_antigravity {
                                        augment_antigravity_config_options(
                                            &mut r.config_options,
                                            skip_permissions,
                                        );
                                    }
                                    latest_config = r.config_options.clone();
                                    if has_model_config(&latest_config) {
                                        pending_model = None;
                                    }
                                    let _ = events.try_send(Event::Update(Box::new(
                                        SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(
                                            r.config_options,
                                        )),
                                    )));
                                }
                            }
                            let is_compact = is_compact_command(&text);
                            if apply_pending_host_prefix(&mut text, &mut pending_host, events)
                                .is_break()
                            {
                                continue;
                            }
                            if let Err(error) = prompt(
                                agent,
                                &wire,
                                &id,
                                text,
                                attachments,
                                use_steering_extension,
                                &commands,
                                events,
                                &route,
                            )
                            .await
                            {
                                return Ok(Err(error));
                            }
                            if is_compact {
                                pending_host = host;
                            }
                        }
                        Ok(Input::Steer { entry, .. }) => {
                            let _ = events.try_send(Event::SteerResult(
                                entry,
                                Err(t("Turn has already ended", "本轮已结束").into()),
                            ));
                        }
                        Err(_) => return Ok(Ok(SessionExit::Done)),
                        _ => {}
                    }
                }
            });
        let exit = if let Some((ref mut child, _)) = spawned_child {
            match acp_client_result(client, child.wait()).await {
                Ok(result) => match result {
                    Ok(Ok(exit)) => exit,
                    Ok(Err(err)) => {
                        let exit_status = timeout(Duration::from_millis(200), child.wait())
                            .await
                            .ok()
                            .and_then(Result::ok);
                        if let Some(handle) = stderr_handle {
                            let _ = timeout(Duration::from_millis(100), handle).await;
                        }
                        let detail = format_exit_and_stderr(exit_status, &stderr_tail);
                        if let Some(detail) = detail {
                            let base = format!("{err:#}");
                            if !base.contains(&detail) {
                                anyhow::bail!(
                                    "{}",
                                    crate::tf!("{base} ({detail})", "{base}（{detail}）")
                                );
                            }
                        }
                        return Err(err);
                    }
                    Err(error) => {
                        let exit_status = timeout(Duration::from_millis(200), child.wait())
                            .await
                            .ok()
                            .and_then(Result::ok);
                        if let Some(handle) = stderr_handle {
                            let _ = timeout(Duration::from_millis(100), handle).await;
                        }
                        let summary = format_exit_and_stderr(exit_status, &stderr_tail);
                        return Err(protocol_error_with_stderr(
                            agent,
                            t("connection", "连接"),
                            &error,
                            summary.as_deref(),
                        ));
                    }
                },
                Err(status) => {
                    if let Some(handle) = stderr_handle {
                        let _ = timeout(Duration::from_millis(100), handle).await;
                    }
                    let detail = format_exit_and_stderr(status, &stderr_tail);
                    match detail {
                        Some(detail) => anyhow::bail!(
                            "{}",
                            crate::tf!(
                                "{} ACP process exited ({detail})",
                                "{} ACP 进程已退出（{detail}）",
                                agent.name()
                            )
                        ),
                        None => anyhow::bail!(
                            "{}",
                            crate::tf!(
                                "{} ACP process exited and disconnected",
                                "{} ACP 进程已退出，连接已断开",
                                agent.name()
                            )
                        ),
                    }
                }
            }
        } else {
            match client.await {
                Ok(Ok(exit)) => exit,
                Ok(Err(err)) => return Err(err),
                Err(error) => {
                    return Err(protocol_error(agent, t("connection", "连接"), &error));
                }
            }
        };
        if let Some(handle) = stderr_handle {
            handle.abort();
        }
        match exit {
            SessionExit::Done => return Ok(()),
            SessionExit::RestartAntigravity {
                session_id,
                skip_permissions: next_skip,
                target_mode: next_target,
                preserve_configs: next_preserve,
                pending_host: next_pending_host,
                pending_model: next_pending_model,
            } => {
                if let Some((mut child, _job)) = spawned_child {
                    let _ = child.start_kill();
                    let _ = timeout(Duration::from_secs(2), child.wait()).await;
                }
                active_session = Some(session_id);
                skip_permissions = next_skip;
                target_mode = next_target;
                preserve_configs = next_preserve;
                carry_pending_host = Some(next_pending_host);
                carry_pending_model = next_pending_model;
                restarting = true;
            }
        }
    }
}

async fn acp_client_result<T>(
    client: impl Future<Output = T>,
    process_exit: impl Future<Output = std::io::Result<std::process::ExitStatus>>,
) -> std::result::Result<T, Option<std::process::ExitStatus>> {
    tokio::pin!(client);
    tokio::select! {
        biased;
        result = &mut client => Ok(result),
        status = process_exit => {
            if status.is_ok() {
                // The exited process may have written the final response before closing stdout.
                let _ = timeout(Duration::from_millis(200), client).await;
            }
            Err(status.ok())
        }
    }
}

fn build_prompt_blocks(text: String, attachments: Attachments) -> Vec<ContentBlock> {
    let mut blocks = Vec::with_capacity(attachments.images.len() + 1);
    let text = attachments.prompt_text(&text);
    if !text.is_empty() || attachments.images.is_empty() {
        blocks.push(ContentBlock::Text(TextContent::new(text.into_owned())));
    }
    for image in attachments.images {
        blocks.push(ContentBlock::Image(ImageContent::new(
            image.data,
            image.mime_type,
        )));
    }
    blocks
}

const SESSION_STEERING_METHOD: &str = "_session/steering";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionSteeringParams {
    session_id: SessionId,
    prompt: Vec<ContentBlock>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionSteeringResponse {
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

fn meta_supports_steering(meta: Option<&Meta>) -> bool {
    meta.and_then(|m| m.get("steering"))
        .and_then(|v| v.get("supported"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn supports_steering_extension(init: &sdk::v1::schema::InitializeResponse) -> bool {
    meta_supports_steering(init.meta.as_ref())
        || meta_supports_steering(init.agent_capabilities.meta.as_ref())
}

fn interpret_steering_response(
    agent: crate::agent::Agent,
    result: Result<serde_json::Value, sdk::Error>,
) -> Result<(), String> {
    match result {
        Ok(value) => {
            let parsed = serde_json::from_value::<SessionSteeringResponse>(value).ok();
            match parsed.as_ref().and_then(|r| r.outcome.as_deref()) {
                Some("injected") | Some("startedNewTurn") | None => Ok(()),
                Some("promptRequired") => {
                    let reason = parsed
                        .as_ref()
                        .and_then(|r| r.reason.as_deref())
                        .map(str::trim)
                        .filter(|r| !r.is_empty());
                    match reason {
                        Some("noRunningTurn") | None => {
                            Err(t("Turn has already ended", "本轮已结束").into())
                        }
                        Some(reason) => Err(crate::tf!(
                            "{} cannot steer right now ({reason})",
                            "{} 当前无法插话（{reason}）",
                            agent.name()
                        )),
                    }
                }
                Some("failed") => {
                    let reason = parsed
                        .as_ref()
                        .and_then(|r| r.reason.as_deref())
                        .map(str::trim)
                        .filter(|r| !r.is_empty());
                    match reason {
                        Some(reason) => Err(crate::tf!(
                            "{} steering failed: {reason}",
                            "{} 插话失败：{reason}",
                            agent.name()
                        )),
                        None => Err(crate::tf!(
                            "{} steering failed",
                            "{} 插话失败",
                            agent.name()
                        )),
                    }
                }
                Some(other) => Err(crate::tf!(
                    "{} did not confirm steering ({other})",
                    "{} 未确认插话（{other}）",
                    agent.name()
                )),
            }
        }
        Err(error) => Err(protocol_error(agent, t("steering", "插话"), &error).to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn prompt(
    agent: crate::agent::Agent,
    wire: &sdk::v1::ConnectionTo<sdk::Agent>,
    id: &SessionId,
    text: String,
    attachments: Attachments,
    use_steering_extension: bool,
    commands: &async_channel::Receiver<Input>,
    events: &async_channel::Sender<Event>,
    route: &Mutex<Route>,
) -> Result<()> {
    route.lock().unwrap().turn = Some(Uuid::new_v4());
    let request = |entry: Option<usize>, text: String, attachments: Attachments| {
        let reply = wire.send_request(PromptRequest::new(
            id.clone(),
            build_prompt_blocks(text, attachments),
        ));
        async move { (entry, reply.block_task().await) }
    };
    let steer_request = |entry: usize, text: String, attachments: Attachments| {
        let message = sdk::UntypedMessage::new(
            SESSION_STEERING_METHOD,
            SessionSteeringParams {
                session_id: id.clone(),
                prompt: build_prompt_blocks(text, attachments),
            },
        );
        let reply = message.map(|msg| wire.send_request(msg));
        async move {
            let result = match reply {
                Ok(reply) => reply.block_task().await,
                Err(error) => Err(error),
            };
            (entry, interpret_steering_response(agent, result))
        }
    };
    let mut replies = FuturesUnordered::new();
    let mut steers = FuturesUnordered::new();
    let mut pending_steers = HashSet::new();
    replies.push(request(None, text, attachments));
    let mut cancel_deadline = None;
    let mut newest = None;
    while !replies.is_empty() {
        tokio::select! {
            biased;
            Some((entry, reported)) = steers.next(), if !steers.is_empty() => {
                pending_steers.remove(&entry);
                let _ = events.try_send(Event::SteerResult(entry, reported));
            }
            Some((entry, result)) = replies.next() => {
                if let Some(entry) = entry {
                    let reported = match &result {
                        Ok(reply) if reply.stop_reason == StopReason::Cancelled => {
                            Err(t("Turn was cancelled", "本轮已取消").into())
                        }
                        Ok(_) => Ok(()),
                        Err(e) => Err(protocol_error(agent, t("steering", "插话"), e).to_string()),
                    };
                    let _ = events.try_send(Event::SteerResult(entry, reported));
                }
                let order = entry.map_or(0, |entry| entry + 1);
                if (entry.is_none() || result.is_ok())
                    && newest.as_ref().is_none_or(|(previous, _)| order > *previous)
                {
                    newest = Some((order, result));
                }
            }
            _ = wire.incoming_closed() => anyhow::bail!(
                "{}",
                t(
                    "ACP disconnected during reply; the worktree may have partial changes",
                    "ACP 在回复期间断开，可能已有工作树变更",
                )
            ),
            _ = async {
                if let Some(deadline) = cancel_deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => anyhow::bail!(
                "{}",
                t(
                    "Runtime did not confirm cancellation; closed ACP connection",
                    "运行时未确认取消，已关闭 ACP 连接",
                )
            ),
            input = commands.recv() => match input {
                Ok(Input::Steer { entry, text, attachments }) => {
                    let waiting = {
                        let route = route.lock().unwrap();
                        !route.pending.is_empty() || !route.questions.is_empty()
                    };
                    if cancel_deadline.is_some() || waiting {
                        let _ = events.try_send(Event::SteerResult(
                            entry,
                            Err(t(
                                "Please resolve the current request or wait for cancellation to finish first",
                                "请先处理当前请求或等待取消完成",
                            )
                            .into()),
                        ));
                    } else if use_steering_extension {
                        pending_steers.insert(entry);
                        steers.push(steer_request(entry, text, attachments));
                    } else if agent == crate::agent::Agent::AntigravityChat {
                        // Antigravity accepts another session/prompt as steering while this session is active.
                        replies.push(request(Some(entry), text, attachments));
                    } else {
                        let _ = events.try_send(Event::SteerResult(
                            entry,
                            Err(crate::tf!(
                                "{} does not support steering during a reply; please queue your message instead",
                                "{} 当前不支持在回复期间直接插话，请改用排队发送",
                                agent.name()
                            )),
                        ));
                    }
                }
                Ok(Input::Cancel) if cancel_deadline.is_none() => {
                    end_turn(route);
                    wire.send_notification(CancelNotification::new(id.clone()))
                        .map_err(|error| protocol_error(agent, t("cancellation", "取消"), &error))?;
                    cancel_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(5));
                }
                Ok(Input::Decide(token, choice)) => {
                    let mut route = route.lock().unwrap();
                    if route.turn.is_some() && route.pending.get(&token).is_some_and(|p| p.choices.contains(&choice))
                        && let Some(pending) = route.pending.remove(&token)
                    {
                        let _ = pending.reply.send(choice);
                    }
                }
                Ok(Input::Answer(token, answer)) => {
                    if let Some(reply) = route.lock().unwrap().questions.remove(&token) {
                        let _ = reply.send(answer);
                    }
                }
                Err(_) => return Ok(()),
                _ => {}
            },
        }
    }
    if !steers.is_empty() {
        let drain_deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while !steers.is_empty() {
            tokio::select! {
                biased;
                Some((entry, reported)) = steers.next() => {
                    pending_steers.remove(&entry);
                    let _ = events.try_send(Event::SteerResult(entry, reported));
                }
                _ = wire.incoming_closed() => break,
                _ = tokio::time::sleep_until(drain_deadline) => break,
            }
        }
    }
    for entry in pending_steers {
        let _ = events.try_send(Event::SteerResult(
            entry,
            Err(t("Turn has already ended", "本轮已结束").into()),
        ));
    }
    end_turn(route);
    let (_, result) =
        newest.context(t("ACP did not return a turn result", "ACP 未返回本轮结果"))?;
    let event = match result {
        Ok(result) => Event::End(result.stop_reason),
        Err(error)
            if sdk::is_incoming_transport_closed(&error)
                || sdk::is_connection_terminated(&error) =>
        {
            return Err(protocol_error(agent, t("message send", "发送消息"), &error));
        }
        Err(error) => Event::PromptError(
            protocol_error(agent, t("message send", "发送消息"), &error).to_string(),
        ),
    };
    let _ = events.try_send(event);
    Ok(())
}

fn end_turn(route: &Mutex<Route>) {
    let mut route = route.lock().unwrap();
    route.turn = None;
    route.pending.clear();
    route.questions.clear();
}

fn format_stderr_summary(tail: &Mutex<VecDeque<String>>) -> Option<String> {
    let lines: Vec<String> = {
        let guard = tail.lock().unwrap();
        guard
            .iter()
            .rev()
            .filter(|line| !line.trim().is_empty())
            .take(3)
            .cloned()
            .collect()
    };
    if lines.is_empty() {
        return None;
    }
    let joined = lines.into_iter().rev().collect::<Vec<_>>().join(" | ");
    let redacted = command::redact_sensitive_text(&joined);
    let trimmed = redacted.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clipped: String = trimmed.chars().take(280).collect();
    Some(clipped)
}

fn format_exit_status(status: std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) if !(0..0x10000).contains(&code) => {
            crate::tf!(
                "exit code {code} / 0x{:08X}",
                "退出码 {code} / 0x{:08X}",
                code as u32
            )
        }
        Some(code) => crate::tf!("exit code {code}", "退出码 {code}"),
        None => t("process terminated abnormally", "进程异常终止").to_owned(),
    }
}

fn format_exit_and_stderr(
    status: Option<std::process::ExitStatus>,
    tail: &Mutex<VecDeque<String>>,
) -> Option<String> {
    let exit_str = status.map(format_exit_status);
    let stderr_str = format_stderr_summary(tail);
    match (exit_str, stderr_str) {
        (Some(exit), Some(stderr)) => Some(crate::tf!("{exit}; {stderr}", "{exit}；{stderr}")),
        (Some(exit), None) => Some(exit),
        (None, Some(stderr)) => Some(stderr),
        (None, None) => None,
    }
}

#[cfg(any(test, not(feature = "acp-smoke")))]
fn merge_opencode_todo_flag(existing: Option<&str>) -> String {
    let Some(raw) = existing.map(str::trim).filter(|s| !s.is_empty()) else {
        return "todo".to_owned();
    };
    let mentions_todo = raw
        .split(',')
        .map(str::trim)
        .any(|token| token.eq_ignore_ascii_case("todo") || token.eq_ignore_ascii_case("-todo"));
    if mentions_todo {
        raw.to_owned()
    } else {
        format!("{raw},todo")
    }
}

fn protocol_error(
    agent: crate::agent::Agent,
    operation: &str,
    error: &sdk::Error,
) -> anyhow::Error {
    protocol_error_with_stderr(agent, operation, error, None)
}

fn protocol_error_with_stderr(
    agent: crate::agent::Agent,
    operation: &str,
    error: &sdk::Error,
    stderr_summary: Option<&str>,
) -> anyhow::Error {
    let code = i32::from(error.code);
    if code == -32000 {
        let message = match agent {
            crate::agent::Agent::AntigravityChat => t(
                "Antigravity requires sign-in. Click \"Sign in now\" to complete browser authentication and try again.",
                "Antigravity 需要登录。请点击「立即登录」完成浏览器认证后重试。",
            ),
            crate::agent::Agent::CodeBuddyChat => t(
                "CodeBuddy sign-in has expired or is missing. Click \"Sign in now\" and run /login in the terminal to authenticate, then try again.",
                "CodeBuddy 登录已过期或尚未登录。请点击「立即登录」并在终端输入 /login 完成认证后重试。",
            ),
            crate::agent::Agent::OpenCodeChat => t(
                "OpenCode model authentication is incomplete. Click \"Sign in now\" to finish setup in the terminal and try again.",
                "OpenCode 尚未完成模型认证。请点击「立即登录」在终端完成配置后重试。",
            ),
            crate::agent::Agent::CodexChat => t(
                "Codex requires sign-in. Click \"Sign in now\" to authenticate and try again.",
                "Codex 需要登录。请点击「立即登录」完成认证后重试。",
            ),
            crate::agent::Agent::PiChat => t(
                "Pi model authentication is incomplete. Click \"Sign in now\" and run /login in the terminal to finish setup, then try again.",
                "Pi 尚未完成模型认证。请点击「立即登录」并在终端输入 /login 完成配置后重试。",
            ),
        };
        return anyhow::anyhow!("{message}");
    }
    if sdk::is_incoming_transport_closed(error) || sdk::is_connection_terminated(error) {
        return match stderr_summary {
            Some(detail) => anyhow::anyhow!(
                "{}",
                crate::tf!(
                    "{} {operation} failed: process connection closed unexpectedly ({detail})",
                    "{} {operation}失败：进程连接意外中断（{detail}）",
                    agent.name()
                )
            ),
            None => anyhow::anyhow!(
                "{}",
                crate::tf!(
                    "{} {operation} failed: process exited or closed connection before responding (code {code})",
                    "{} {operation}失败：进程在响应前提前退出或关闭连接（错误码 {code}）",
                    agent.name()
                )
            ),
        };
    }
    let msg = command::redact_sensitive_text(error.message.trim());
    let useful_msg = (!msg.is_empty()
        && !msg.eq_ignore_ascii_case("internal error")
        && !msg.eq_ignore_ascii_case("incoming transport closed")
        && !msg.eq_ignore_ascii_case("connection terminated"))
    .then_some(msg);
    match (useful_msg, stderr_summary) {
        (Some(msg), Some(detail)) => {
            let clipped: String = msg.chars().take(180).collect();
            anyhow::anyhow!(
                "{}",
                crate::tf!(
                    "{} {operation} failed (code {code}): {clipped} ({detail})",
                    "{} {operation}失败（错误码 {code}）：{clipped}（{detail}）",
                    agent.name()
                )
            )
        }
        (Some(msg), None) => {
            let clipped: String = msg.chars().take(200).collect();
            anyhow::anyhow!(
                "{}",
                crate::tf!(
                    "{} {operation} failed (code {code}): {clipped}",
                    "{} {operation}失败（错误码 {code}）：{clipped}",
                    agent.name()
                )
            )
        }
        (None, Some(detail)) => anyhow::anyhow!(
            "{}",
            crate::tf!(
                "{} {operation} failed (code {code}): {detail}",
                "{} {operation}失败（错误码 {code}）：{detail}",
                agent.name()
            )
        ),
        (None, None) => anyhow::anyhow!(
            "{}",
            crate::tf!(
                "{} {operation} failed (code {code})",
                "{} {operation}失败（错误码 {code}）",
                agent.name()
            )
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_config_augments_full_access_option_and_preserves_non_mode_values() {
        let mut options = vec![
            SessionConfigOption::select(
                "model",
                "Model",
                "gemini-4-neon",
                vec![
                    SessionConfigSelectOption::new("gemini-4-neon", "Gemini 4 Neon"),
                    SessionConfigSelectOption::new("claude-opus-5-5", "Claude Opus 5.5"),
                ],
            )
            .category(SessionConfigOptionCategory::Model),
            SessionConfigOption::select(
                "mode",
                "Mode",
                "auto",
                vec![
                    SessionConfigSelectOption::new("default", "Default"),
                    SessionConfigSelectOption::new("auto", "Auto"),
                    SessionConfigSelectOption::new("plan", "Plan"),
                ],
            )
            .category(SessionConfigOptionCategory::Mode),
        ];

        augment_antigravity_config_options(&mut options, false);
        assert_eq!(
            current_select_value(&options, &SessionConfigId::new("mode")).map(|v| v.0.as_ref()),
            Some("auto")
        );
        let SessionConfigKind::Select(select) = &options[1].kind else {
            panic!("mode must be select");
        };
        let SessionConfigSelectOptions::Ungrouped(choices) = &select.options else {
            panic!("mode choices must be ungrouped");
        };
        assert_eq!(choices.len(), 4);
        assert_eq!(choices[3].value.0.as_ref(), ANTIGRAVITY_FULL_ACCESS);

        // Idempotent when called again with skip_permissions = true.
        augment_antigravity_config_options(&mut options, true);
        assert_eq!(
            current_select_value(&options, &SessionConfigId::new("mode")).map(|v| v.0.as_ref()),
            Some(ANTIGRAVITY_FULL_ACCESS)
        );
        let SessionConfigKind::Select(select) = &options[1].kind else {
            panic!("mode must be select");
        };
        let SessionConfigSelectOptions::Ungrouped(choices) = &select.options else {
            panic!("mode choices must be ungrouped");
        };
        assert_eq!(choices.len(), 4);

        let preserved = preserved_non_mode_configs(&options);
        assert_eq!(
            preserved,
            vec![(
                SessionConfigId::new("model"),
                SessionConfigValueId::new("gemini-4-neon")
            )]
        );
        assert!(has_model_config(&options));
        assert!(!has_model_config(&options[1..]));
    }

    #[test]
    fn parses_slash_and_compact_commands_without_matching_paths() {
        assert_eq!(parse_compact_command("/compact"), Some(""));
        assert_eq!(parse_compact_command("  /COMPACT   "), Some(""));
        assert_eq!(
            parse_compact_command("/compact 保留关键决策"),
            Some("保留关键决策")
        );
        assert!(is_compact_command("/compact"));
        assert!(!is_compact_command("请帮我 /compact"));
        assert!(!is_compact_command("/compact-extra"));

        assert_eq!(parse_slash_command_name("/compact"), Some("compact"));
        assert_eq!(parse_slash_command_name("/status"), Some("status"));
        assert_eq!(
            parse_slash_command_name("/skill:review-pr"),
            Some("skill:review-pr")
        );
        assert_eq!(parse_slash_command_name("/usr/bin/env"), None);
        assert_eq!(parse_slash_command_name("/path/to/file.rs"), None);
        assert_eq!(parse_slash_command_name("normal text"), None);
    }

    #[test]
    fn defers_host_prompt_injection_across_slash_commands_until_normal_message() {
        let dir = tempfile::tempdir().unwrap();
        let cli: crate::cli::HostContext = serde_json::from_value(serde_json::json!({
            "executable": dir.path().join("yi.exe"),
            "data_dir": dir.path(),
            "workspace": "ws-1",
            "session": "chat-1",
            "extensions": yi_session::ExtensionSelection::default(),
        }))
        .unwrap();
        let cli = cli.with_persona_section("[Bot 角色设定]\n当前身份：秘书");
        let chat_host = ChatHost {
            cli,
            memory: crate::memory::SessionMemory {
                store: crate::memory::MemoryStore::new(dir.path()),
                project: None,
                bot: None,
            },
        };
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let mut pending_host = Some(&chat_host);

        // 1. `/compact` and other slash commands must not receive `[yi-code CLI]` prefix,
        // and must leave `pending_host` armed for the next normal message.
        for slash in ["/compact", "  /compact 保留待办  ", "/skill:review-pr"] {
            let mut text = slash.to_owned();
            assert!(apply_pending_host_prefix(&mut text, &mut pending_host, &ev_tx).is_continue());
            assert_eq!(text, slash);
            assert!(pending_host.is_some());
            assert!(ev_rx.is_empty());
        }

        // 2. The next normal user prompt receives `[yi-code CLI]` and clears `pending_host`.
        let mut normal = "今天有什么待办".to_owned();
        assert!(apply_pending_host_prefix(&mut normal, &mut pending_host, &ev_tx).is_continue());
        assert!(normal.starts_with("[yi-code CLI]\n"));
        assert!(normal.contains("[Bot 角色设定]\n当前身份：秘书"));
        assert!(normal.ends_with("[/yi-code CLI]\n\n今天有什么待办"));
        assert_eq!(crate::cli::user_text(&normal), "今天有什么待办");
        assert!(pending_host.is_none());
        assert!(matches!(ev_rx.try_recv(), Ok(Event::InjectedPrompt(_))));

        // 3. Unix paths are not slash commands and still allow host prompt injection.
        pending_host = Some(&chat_host);
        let mut path_msg = "/usr/bin/env python3 报错了".to_owned();
        assert!(apply_pending_host_prefix(&mut path_msg, &mut pending_host, &ev_tx).is_continue());
        assert!(path_msg.starts_with("[yi-code CLI]\n"));
        assert!(pending_host.is_none());
    }

    #[test]
    fn context_usage_tracks_and_clears_pending_compact_refresh() {
        let mut usage = ContextUsage {
            context_used: Some(226_926),
            context_size: Some(1_048_576),
            cost_amount: Some(0.12),
            cost_currency: Some("USD".into()),
            ..Default::default()
        };

        usage.mark_compacted_pending_refresh();
        assert_eq!(usage.context_used, None);
        assert_eq!(usage.context_size, Some(1_048_576));
        assert_eq!(usage.cost_amount, Some(0.12));
        assert!(usage.pending_compact_refresh);

        // Merging size/cost-only updates preserves pending_compact_refresh.
        usage.merge(ContextUsage {
            context_size: Some(1_048_576),
            cost_amount: Some(0.15),
            ..Default::default()
        });
        assert_eq!(usage.context_used, None);
        assert!(usage.pending_compact_refresh);
        assert_eq!(usage.cost_amount, Some(0.15));

        // Next real turn's usage clears pending_compact_refresh.
        usage.merge(ContextUsage {
            context_used: Some(25_985),
            context_size: Some(1_048_576),
            ..Default::default()
        });
        assert_eq!(usage.context_used, Some(25_985));
        assert!(!usage.pending_compact_refresh);

        // Merging a replayed pending-compact usage clears stale cached context_used.
        usage.merge(ContextUsage {
            context_size: Some(1_048_576),
            pending_compact_refresh: true,
            ..Default::default()
        });
        assert_eq!(usage.context_used, None);
        assert!(usage.pending_compact_refresh);
    }

    #[test]
    fn detects_steering_extension_capability_from_init_meta() {
        let mut init = sdk::v1::schema::InitializeResponse::new(ProtocolVersion::V1);
        assert!(!supports_steering_extension(&init));

        init.meta = serde_json::json!({ "steering": { "supported": true } })
            .as_object()
            .cloned();
        assert!(supports_steering_extension(&init));

        let mut cap_init = sdk::v1::schema::InitializeResponse::new(ProtocolVersion::V1);
        cap_init.agent_capabilities.meta = serde_json::json!({ "steering": { "supported": true } })
            .as_object()
            .cloned();
        assert!(supports_steering_extension(&cap_init));

        let mut disabled = sdk::v1::schema::InitializeResponse::new(ProtocolVersion::V1);
        disabled.meta = serde_json::json!({ "steering": { "supported": false } })
            .as_object()
            .cloned();
        assert!(!supports_steering_extension(&disabled));
    }

    #[test]
    fn interprets_session_steering_outcomes_and_errors() {
        let agent = crate::agent::Agent::OpenCodeChat;
        assert_eq!(
            interpret_steering_response(agent, Ok(serde_json::json!({ "outcome": "injected" }))),
            Ok(())
        );
        assert_eq!(
            interpret_steering_response(
                agent,
                Ok(serde_json::json!({ "outcome": "startedNewTurn" }))
            ),
            Ok(())
        );
        assert_eq!(
            interpret_steering_response(
                agent,
                Ok(serde_json::json!({
                    "outcome": "promptRequired",
                    "reason": "noRunningTurn"
                }))
            ),
            Err("Turn has already ended".into())
        );
        assert_eq!(
            interpret_steering_response(
                agent,
                Ok(serde_json::json!({
                    "outcome": "failed",
                    "reason": "queue full"
                }))
            ),
            Err("OpenCode steering failed: queue full".into())
        );
        let rpc_err =
            interpret_steering_response(agent, Err(sdk::Error::internal_error().data("boom")));
        assert!(rpc_err.is_err());
    }

    #[tokio::test]
    async fn prompt_uses_session_steering_extension_without_concurrent_prompt() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let server = tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(server_read).lines();
            let mut active_prompt_id: Option<serde_json::Value> = None;
            let mut saw_steering = false;

            while let Ok(Some(line)) = lines.next_line().await {
                let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
                let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let id = msg.get("id").cloned();
                match method {
                    "session/prompt" => {
                        assert!(
                            active_prompt_id.is_none(),
                            "must not send concurrent session/prompt when steering extension is enabled"
                        );
                        assert_eq!(msg["params"]["sessionId"], "ses_test");
                        active_prompt_id = id;
                    }
                    "_session/steering" => {
                        assert_eq!(msg["params"]["sessionId"], "ses_test");
                        assert_eq!(msg["params"]["prompt"][0]["text"], "请先别改代码");
                        saw_steering = true;
                        let resp = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id.unwrap(),
                            "result": { "outcome": "injected" }
                        });
                        server_write
                            .write_all(format!("{resp}\n").as_bytes())
                            .await
                            .unwrap();
                        server_write.flush().await.unwrap();

                        let prompt_resp = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": active_prompt_id.take().unwrap(),
                            "result": { "stopReason": "end_turn" }
                        });
                        server_write
                            .write_all(format!("{prompt_resp}\n").as_bytes())
                            .await
                            .unwrap();
                        server_write.flush().await.unwrap();
                        break;
                    }
                    other => panic!("unexpected ACP method: {other}"),
                }
            }
            assert!(saw_steering);
        });

        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let route = Mutex::new(Route::default());
        let transport = ByteStreams::new(client_write.compat_write(), client_read.compat());

        let client_result = sdk::Client
            .v1()
            .connect_with(
                transport,
                async |wire: sdk::v1::ConnectionTo<sdk::Agent>| {
                    let steer_sender = cmd_tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        let _ = steer_sender
                            .send(Input::Steer {
                                entry: 3,
                                text: "请先别改代码".into(),
                                attachments: Attachments::default(),
                            })
                            .await;
                    });
                    prompt(
                        crate::agent::Agent::OpenCodeChat,
                        &wire,
                        &SessionId::new("ses_test"),
                        "模拟任务计划".into(),
                        Attachments::default(),
                        true,
                        &cmd_rx,
                        &ev_tx,
                        &route,
                    )
                    .await
                    .map_err(|e| sdk::Error::internal_error().data(e.to_string()))
                },
            )
            .await;

        assert!(client_result.is_ok(), "client failed: {client_result:?}");
        server.await.unwrap();

        let first = ev_rx.recv().await.unwrap();
        assert!(matches!(first, Event::SteerResult(3, Ok(()))));
        let second = ev_rx.recv().await.unwrap();
        assert!(matches!(second, Event::End(StopReason::EndTurn)));
    }

    #[test]
    fn merge_opencode_todo_flag_enables_todo_while_preserving_existing_overrides() {
        assert_eq!(merge_opencode_todo_flag(None), "todo");
        assert_eq!(merge_opencode_todo_flag(Some("")), "todo");
        assert_eq!(merge_opencode_todo_flag(Some("   ")), "todo");
        assert_eq!(merge_opencode_todo_flag(Some("todo")), "todo");
        assert_eq!(merge_opencode_todo_flag(Some("all")), "all,todo");
        assert_eq!(
            merge_opencode_todo_flag(Some("machines, artifacts")),
            "machines, artifacts,todo"
        );
        // Preserve explicit opt-out or already-present token without duplicating.
        assert_eq!(merge_opencode_todo_flag(Some("-todo")), "-todo");
        assert_eq!(
            merge_opencode_todo_flag(Some("machines, -todo")),
            "machines, -todo"
        );
        assert_eq!(
            merge_opencode_todo_flag(Some("machines, todo")),
            "machines, todo"
        );
    }
}
