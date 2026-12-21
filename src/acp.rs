#[cfg(not(feature = "acp-smoke"))]
use crate::antigravity;
use crate::{
    attachment::Attachments,
    command,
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
        ElicitationScope, EnvVariable, ImageContent, Implementation, InitializeRequest,
        LoadSessionRequest, McpServer, McpServerStdio, NewSessionRequest, PermissionOptionId,
        PlanCapabilities, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
        RequestPermissionResponse, ResumeSessionRequest, SelectedPermissionOutcome,
        SessionConfigId, SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
        SessionConfigSelectOption, SessionConfigSelectOptions, SessionConfigValueId, SessionId,
        SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, StopReason, TextContent,
    },
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{process::Command, sync::oneshot, time::timeout};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use uuid::Uuid;
use yi_code::cli::HostContext;

pub mod worker;

#[derive(Serialize, Deserialize)]
pub struct ChatHost {
    pub cli: HostContext,
    pub memory: crate::memory::SessionMemory,
}

impl ChatHost {
    pub fn read_memory(&self, events: &async_channel::Sender<Event>) -> Option<String> {
        match self.memory.prompt_section() {
            Ok(section) => Some(section),
            Err(error) => {
                let _ = events.try_send(Event::PromptError(format!("读取记忆失败：{error:#}")));
                None
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedSession {
    pub id: SessionId,
    pub cwd: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Restore {
    Unavailable,
    Load,
    Resume,
}

#[derive(Serialize, Deserialize)]
pub enum Input {
    Prompt(String, Attachments),
    Steer {
        entry: usize,
        text: String,
        attachments: Attachments,
    },
    SetConfig(
        SessionConfigId,
        SessionConfigValueId,
        SessionConfigOptionCategory,
    ),
    Cancel,
    Decide(Uuid, PermissionOptionId),
    Answer(Uuid, Answer),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenBreakdown {
    pub total: u64,
    pub input: u64,
    pub cached_input: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub context_used: Option<u64>,
    pub context_size: Option<u64>,
    pub total: Option<TokenBreakdown>,
    pub last: Option<TokenBreakdown>,
    pub cost_amount: Option<f64>,
    pub cost_currency: Option<String>,
}

impl ContextUsage {
    pub fn merge(&mut self, next: Self) {
        if let Some(used) = next.context_used {
            self.context_used = Some(used);
        }
        if let Some(size) = next.context_size {
            self.context_size = Some(size);
        }
        if let Some(total) = next.total {
            self.total = Some(total);
        }
        if let Some(last) = next.last {
            self.last = Some(last);
        }
        if let Some(amount) = next.cost_amount {
            self.cost_amount = Some(amount);
        }
        if let Some(currency) = next.cost_currency {
            self.cost_currency = Some(currency);
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum Event {
    HistoryLoaded,
    InjectedPrompt(String),
    Ready(SavedSession, Restore, Option<Vec<SessionConfigOption>>),
    HistoryReply {
        id: String,
        completed_at: Option<chrono::DateTime<chrono::Utc>>,
        elapsed: Option<Duration>,
    },
    ConfigSet(Result<Vec<SessionConfigOption>, String>),
    SteerResult(usize, Result<(), String>),
    Update(Box<SessionUpdate>),
    Usage(ContextUsage),
    Permission(Uuid, Box<RequestPermissionRequest>),
    PermissionClosed(Uuid),
    Question(Uuid, Question),
    QuestionClosed(Uuid),
    End(StopReason),
    PromptError(String),
    Disconnected(String),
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
                    .context("无法启动聊天任务线程")
                    .and_then(|runtime| {
                        runtime.block_on(async {
                            tokio::select! {
                                biased;
                                _ = closed => Ok(()),
                                result = async {
                                    match task.agent {
                                        crate::agent::Agent::CodexChat => {
                                            crate::codex_chat::connect(task, directory, commands, &events, host.as_ref()).await
                                        }
                                        crate::agent::Agent::PiChat => {
                                            crate::pi_chat::connect(task, directory, commands, &events, host.as_ref()).await
                                        }
                                        _ => {
                                            connect(task, directory, commands, &events, host.as_ref()).await
                                        }
                                    }
                                } => result,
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

pub(crate) const ANTIGRAVITY_FULL_ACCESS: &str = "full-access";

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
            .description("以 --dangerously-skip-permissions 启动，自动跳过所有工具审批");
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
    saw_cli_prefix: bool,
    suppress_notifications: bool,
    pending: HashMap<Uuid, PendingPermission>,
    questions: HashMap<Uuid, oneshot::Sender<Answer>>,
}

struct PendingPermission {
    choices: Vec<PermissionOptionId>,
    reply: oneshot::Sender<PermissionOptionId>,
}

pub(crate) fn resolve_cwd(
    task: &Conversation,
    directory: &std::path::Path,
) -> Result<(PathBuf, PathBuf)> {
    ensure!(directory.is_dir(), "工作区目录不存在");
    let canonical = directory.canonicalize()?;
    if let Some(saved) = &task.acp {
        ensure!(canonical == saved.cwd, "已保存会话的工作目录已变化");
    }
    Ok((dunce::simplified(&canonical).to_owned(), canonical))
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

    loop {
        #[cfg(feature = "acp-smoke")]
        let mut command = {
            // This target is built separately for Windows GUI acceptance.
            let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/acp-fixture.py");
            let mut command = command::command(&command::executable("python.exe")?);
            command
                .arg(script)
                .env("YI_CODE_ACP_TEST_SESSION", &task.slug);
            if skip_permissions {
                command.env("YI_CODE_ACP_SKIP_PERMISSIONS", "1");
            }
            command
        };
        #[cfg(not(feature = "acp-smoke"))]
        let (mut command, _official_guard) = match agent {
            crate::agent::Agent::AntigravityChat => {
                let official = antigravity::installed()?;
                let mut command = command::command(&official.path);
                command.arg("acp");
                if skip_permissions {
                    command.arg("--dangerously-skip-permissions");
                }
                (command, Some(official))
            }
            crate::agent::Agent::OpenCodeChat => {
                let mut command = command::opencode_command()?;
                command.arg("acp");
                (command, None)
            }
            crate::agent::Agent::CodeBuddyChat => {
                let mut command = command::codebuddy_command()?;
                command.arg("--acp");
                (command, None)
            }
            crate::agent::Agent::CodexChat => {
                anyhow::bail!("Codex 使用 App-Server 协议，不通过 ACP 启动")
            }
            crate::agent::Agent::PiChat => {
                anyhow::bail!("Pi 使用 RPC 协议，不通过 ACP 启动")
            }
        };
        if let Some(host) = host {
            host.cli.configure(&mut command);
        }
        let job = crate::command::process_job().context("无法创建 ACP 进程作业")?;
        let mut child = Command::from(command)
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("无法启动 {} ACP", task.agent.name()))?;
        #[cfg(not(feature = "acp-smoke"))]
        drop(_official_guard);
        crate::command::assign_job(&job, child.raw_handle().context("ACP 进程已退出")?)
            .context("无法将 ACP 进程绑定到会话生命周期")?;
        let stdin = child.stdin.take().context("ACP 缺少标准输入")?;
        let stdout = child.stdout.take().context("ACP 缺少标准输出")?;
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
                            route.saw_cli_prefix = true;
                            let user_text = yi_code::cli::user_text(&text.text);
                            if user_text.len() < text.text.len() {
                                let prefix = &text.text[..text.text.len() - user_text.len()];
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
                    .client_info(Implementation::new("yi-code", env!("CARGO_PKG_VERSION")))
                    .client_capabilities(
                        ClientCapabilities::new()
                            .elicitation(
                                ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
                            )
                            .plan(PlanCapabilities::new()),
                    );
                let init = match timeout(Duration::from_secs(30), wire.send_request(hello).block_task()).await {
                    Ok(Ok(init)) => init,
                    Ok(Err(error)) => return Ok(Err(protocol_error(agent, "初始化", &error))),
                    Err(_) => return Ok(Err(anyhow::anyhow!("等待 ACP 初始化超时"))),
                };
                if init.protocol_version != ProtocolVersion::V1 {
                    return Ok(Err(anyhow::anyhow!("ACP 协议版本不受支持")));
                }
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
                    ("恢复会话", Duration::from_secs(120))
                } else {
                    ("创建会话", Duration::from_secs(30))
                };
                let opened = timeout(deadline, async {
                    let mut servers = Vec::new();
                    if let Some(host) = host {
                        let (command, args, env) = host.cli.mcp_command()?;
                        servers.push(McpServer::Stdio(McpServerStdio::new("yi-code", command).args(args).env(
                            env.into_iter().map(|(key, value)| EnvVariable::new(key, value)).collect(),
                        )));
                    }
                    let (id, config) = if let Some(saved_id) = load_id {
                        route.lock().unwrap().id = Some(saved_id.clone());
                        let config = match restore {
                            Restore::Load => {
                                wire.send_request(LoadSessionRequest::new(saved_id.clone(), &cwd).mcp_servers(servers))
                                    .block_task().await.map_err(|error| protocol_error(agent, "加载会话", &error))?.config_options
                            }
                            Restore::Resume => {
                                wire.send_request(ResumeSessionRequest::new(saved_id.clone(), &cwd).mcp_servers(servers))
                                    .block_task().await.map_err(|error| protocol_error(agent, "续接会话", &error))?.config_options
                            }
                            Restore::Unavailable => anyhow::bail!("当前运行时未声明恢复能力，原会话已保留"),
                        };
                        (saved_id, config)
                    } else {
                        let response = wire.send_request(NewSessionRequest::new(&cwd).mcp_servers(servers))
                            .block_task().await.map_err(|error| protocol_error(agent, "创建会话", &error))?;
                        (response.session_id, response.config_options)
                    };
                    ensure!(!id.0.is_empty(), "运行时未返回有效会话标识");
                    let mut guard = route.lock().unwrap();
                    guard.id = Some(id.clone());
                    guard.suppress_notifications = false;
                    Ok::<_, anyhow::Error>((id, config))
                }).await;
                let (id, mut config) = match opened {
                    Ok(Ok(opened)) => opened,
                    Ok(Err(error)) => return Ok(Err(error)),
                    Err(_) => return Ok(Err(anyhow::anyhow!("等待 ACP {operation}超时"))),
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
                                return Ok(Err(protocol_error(agent, "切换权限模式", &error)));
                            }
                            Err(_) => {
                                return Ok(Err(anyhow::anyhow!(
                                    "切换权限模式超时，请重新连接以核对当前设置"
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

                let mut latest_config = config.unwrap_or_default();
                let mut pending_host = match restart_pending_host {
                    Some(carried) => carried,
                    None => {
                        let already_injected = route.lock().unwrap().saw_cli_prefix
                            || (restored && restore == Restore::Resume);
                        host.filter(|_| !already_injected)
                    }
                };
                loop {
                    let input = tokio::select! {
                        biased;
                        _ = wire.incoming_closed() => return Ok(Err(anyhow::anyhow!("ACP 已断开连接"))),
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
                                "切换权限模式"
                            } else {
                                "切换模型"
                            };
                            let request = SetSessionConfigOptionRequest::new(
                                id.clone(),
                                config_id.clone(),
                                value.clone(),
                            );
                            let result = tokio::select! {
                                _ = wire.incoming_closed() => return Ok(Err(anyhow::anyhow!("{operation}时 ACP 已断开"))),
                                result = timeout(Duration::from_secs(30), wire.send_request(request).block_task()) => result,
                            };
                            let Ok(reply) = result else {
                                return Ok(Err(anyhow::anyhow!("{operation}超时，请重新连接以核对当前设置")));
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
                                    _ = wire.incoming_closed() => return Ok(Err(anyhow::anyhow!("切换模型时 ACP 已断开"))),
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
                            if let Some(host) = pending_host {
                                let Some(memory) = host.read_memory(events) else {
                                    continue;
                                };
                                let prefix = host.cli.prompt_prefix(&memory);
                                text.insert_str(0, &prefix);
                                let _ = events.try_send(Event::InjectedPrompt(prefix));
                                pending_host = None;
                            }
                            if let Err(error) = prompt(agent, &wire, &id, text, attachments, &commands, events, &route).await {
                                return Ok(Err(error));
                            }
                        }
                        Ok(Input::Steer { entry, .. }) => {
                            let _ = events.try_send(Event::SteerResult(entry, Err("本轮已结束".into())));
                        }
                        Err(_) => return Ok(Ok(SessionExit::Done)),
                        _ => {}
                    }
                }
            });
        let exit = tokio::select! {
            result = client => result.map_err(|error| protocol_error(agent, "连接", &error))??,
            _ = child.wait() => anyhow::bail!("ACP 进程已退出，连接已断开"),
        };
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
                let _ = child.start_kill();
                let _ = timeout(Duration::from_secs(2), child.wait()).await;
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

#[allow(clippy::too_many_arguments)]
async fn prompt(
    agent: crate::agent::Agent,
    wire: &sdk::v1::ConnectionTo<sdk::Agent>,
    id: &SessionId,
    text: String,
    attachments: Attachments,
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
    let mut replies = FuturesUnordered::new();
    replies.push(request(None, text, attachments));
    let mut cancel_deadline = None;
    let mut newest = None;
    while !replies.is_empty() {
        tokio::select! {
            biased;
            Some((entry, result)) = replies.next() => {
                if let Some(entry) = entry {
                    let reported = match &result {
                        Ok(reply) if reply.stop_reason == StopReason::Cancelled => Err("本轮已取消".into()),
                        Ok(_) => Ok(()),
                        Err(e) => Err(protocol_error(agent, "插话", e).to_string()),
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
            _ = wire.incoming_closed() => anyhow::bail!("ACP 在回复期间断开，可能已有工作树变更"),
            _ = async {
                if let Some(deadline) = cancel_deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => anyhow::bail!("运行时未确认取消，已关闭 ACP 连接"),
            input = commands.recv() => match input {
                Ok(Input::Steer { entry, text, attachments }) => {
                    let waiting = {
                        let route = route.lock().unwrap();
                        !route.pending.is_empty() || !route.questions.is_empty()
                    };
                    if cancel_deadline.is_some() || waiting {
                        let _ = events.try_send(Event::SteerResult(entry, Err("请先处理当前请求或等待取消完成".into())));
                    } else {
                        // Antigravity accepts another session/prompt as steering while this session is active.
                        replies.push(request(Some(entry), text, attachments));
                    }
                }
                Ok(Input::Cancel) if cancel_deadline.is_none() => {
                    end_turn(route);
                    wire.send_notification(CancelNotification::new(id.clone()))
                        .map_err(|error| protocol_error(agent, "取消", &error))?;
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
    end_turn(route);
    let (_, result) = newest.context("ACP 未返回本轮结果")?;
    let event = match result {
        Ok(result) => Event::End(result.stop_reason),
        Err(error) => Event::PromptError(protocol_error(agent, "发送消息", &error).to_string()),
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

fn protocol_error(
    agent: crate::agent::Agent,
    operation: &str,
    error: &sdk::Error,
) -> anyhow::Error {
    let code = i32::from(error.code);
    if code == -32000 {
        let message = match agent {
            crate::agent::Agent::AntigravityChat => {
                "Antigravity 需要登录。请点击「立即登录」完成浏览器认证后重试。"
            }
            crate::agent::Agent::CodeBuddyChat => {
                "CodeBuddy 登录已过期或尚未登录。请点击「立即登录」并在终端输入 /login 完成认证后重试。"
            }
            crate::agent::Agent::OpenCodeChat => {
                "OpenCode 尚未完成模型认证。请点击「立即登录」在终端完成配置后重试。"
            }
            crate::agent::Agent::CodexChat => "Codex 需要登录。请点击「立即登录」完成认证后重试。",
            crate::agent::Agent::PiChat => {
                "Pi 尚未完成模型认证。请点击「立即登录」并在终端输入 /login 完成配置后重试。"
            }
        };
        return anyhow::anyhow!("{message}");
    }
    // Runtime error payloads and stderr may contain authentication details.
    anyhow::anyhow!("{} {operation}失败（错误码 {code}）", agent.name())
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
}
