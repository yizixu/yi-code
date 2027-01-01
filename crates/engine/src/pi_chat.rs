use crate::{
    acp::{self, ContextUsage, Event, Input, Restore, SavedSession, TokenBreakdown},
    command,
    i18n::t,
    question::{Answer, AnswerValue, ChoiceOption, FieldKind, Question, QuestionField},
    store::Conversation,
};
use agent_client_protocol::v1::schema::{
    AvailableCommand, AvailableCommandsUpdate, Content, ContentBlock, ContentChunk, Diff,
    ImageContent, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
    SessionId, SessionUpdate, StopReason, TextContent, ToolCall, ToolCallContent, ToolCallId,
    ToolCallLocation, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::{mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;
use yi_session::attachment::Attachments;

const CONFIG_MODEL_ID: &str = "model";
const CONFIG_THINKING_ID: &str = "thinking";

const THINKING_LEVELS: [(&str, &str, &str, &str, &str); 6] = [
    ("off", "Off", "关闭", "Disable reasoning", "关闭思考推理"),
    (
        "minimal",
        "Minimal",
        "极低",
        "Minimal reasoning budget",
        "极简推理预算",
    ),
    ("low", "Low", "低", "Light reasoning", "轻量推理"),
    ("medium", "Medium", "中", "Balanced reasoning", "均衡推理"),
    ("high", "High", "高", "Deep reasoning", "深度推理"),
    (
        "xhigh",
        "Extra High",
        "极高",
        "Maximum reasoning budget (supported by select models)",
        "最高推理预算（仅部分模型支持）",
    ),
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct PiModel {
    provider: String,
    id: String,
    name: String,
    reasoning: bool,
    context_window: Option<u64>,
}

impl PiModel {
    fn key(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }

    fn display_name(&self) -> String {
        let base = if self.name.trim().is_empty() {
            self.id.as_str()
        } else {
            self.name.trim()
        };
        if self.provider.is_empty()
            || base
                .to_ascii_lowercase()
                .contains(&self.provider.to_ascii_lowercase())
        {
            base.to_owned()
        } else {
            format!("{base} ({})", self.provider)
        }
    }

    fn description(&self) -> Option<String> {
        let mut parts = Vec::new();
        if !self.provider.is_empty() {
            parts.push(self.provider.clone());
        }
        if let Some(ctx) = self.context_window.filter(|&w| w > 0) {
            if ctx >= 1_000_000 {
                parts.push(crate::tf!(
                    "{:.1}M context",
                    "{:.1}M 上下文",
                    ctx as f64 / 1_000_000.0
                ));
            } else if ctx >= 1_000 {
                parts.push(crate::tf!("{}K context", "{}K 上下文", ctx / 1_000));
            } else {
                parts.push(format!("{ctx} tokens"));
            }
        }
        if self.reasoning {
            parts.push(t("Reasoning", "支持思考").into());
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UiMethod {
    Select,
    Confirm,
    Input,
    Editor,
}

struct PendingUiRequest {
    pi_id: String,
    method: UiMethod,
}

#[derive(Default)]
struct RunState {
    abort_requested: bool,
    last_stop_reason: Option<String>,
    last_error_message: Option<String>,
    message_seq: u64,
    compaction_seq: u64,
    active_message_id: Option<String>,
    active_thought_id: Option<String>,
    active_compaction_id: Option<String>,
    tool_args: HashMap<String, (String, Value)>,
    questions: HashMap<Uuid, PendingUiRequest>,
}

enum InternalEvent {
    AgentEnd {
        stop_reason: StopReason,
        error_message: Option<String>,
    },
    CompactionDone {
        result: Result<Value, String>,
    },
    ReaderClosed,
}

type RpcWaiter = oneshot::Sender<Result<Value, String>>;

struct PiRpc {
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    next_id: AtomicI64,
    pending: Arc<Mutex<HashMap<String, RpcWaiter>>>,
}

impl PiRpc {
    fn new(stdin: ChildStdin) -> Self {
        Self {
            stdin: Arc::new(tokio::sync::Mutex::new(stdin)),
            next_id: AtomicI64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn send_json(&self, value: &Value) -> Result<()> {
        let mut line = serde_json::to_string(value)?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn request(&self, mut command: Value, limit: Duration) -> Result<Value> {
        let id = format!("yi-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let cmd_name = command
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("command")
            .to_owned();
        if let Some(obj) = command.as_object_mut() {
            obj.insert("id".into(), Value::String(id.clone()));
        }
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        if let Err(error) = self.send_json(&command).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(error);
        }
        match timeout(limit, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(message))) => Err(anyhow!("{message}")),
            Ok(Err(_)) => Err(anyhow!(
                "{}",
                crate::tf!(
                    "Pi service exited before responding to {cmd_name}",
                    "Pi 服务在响应 {cmd_name} 前已退出"
                )
            )),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    crate::tf!(
                        "Timed out waiting for Pi {cmd_name} response",
                        "等待 Pi {cmd_name} 响应超时"
                    ),
                )
                .into())
            }
        }
    }
}

static PI_FORCE_NO_EXTENSIONS: AtomicBool = AtomicBool::new(false);

struct InitializedPi {
    _job: crate::command::Job,
    child: tokio::process::Child,
    rpc: Arc<PiRpc>,
    state: Arc<Mutex<RunState>>,
    internal_tx: mpsc::UnboundedSender<InternalEvent>,
    internal_rx: mpsc::UnboundedReceiver<InternalEvent>,
    reader_handle: tokio::task::JoinHandle<()>,
    stderr_handle: Option<tokio::task::JoinHandle<()>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    state_data: Value,
    models_data: Value,
    commands_res: Result<Value>,
}

fn should_retry_without_extensions(stderr_detail: &str, error_text: &str) -> bool {
    let combined = format!("{error_text}\n{stderr_detail}").to_ascii_lowercase();
    combined.contains("failed to load extension")
        || combined.contains("cannot find module")
        || combined.contains("err_module_not_found")
        || error_text.contains("响应 get_state 前已退出")
        || error_text.contains("exited before responding to get_state")
        || error_text.contains("Pi 进程已退出")
        || error_text.contains("Pi process exited")
        || error_text.contains("响应超时")
        || combined.contains("timed out waiting for pi")
}

async fn spawn_and_init_rpc(
    task: &Conversation,
    cwd: &Path,
    events: &async_channel::Sender<Event>,
    host: Option<&acp::ChatHost>,
    no_extensions: bool,
) -> Result<InitializedPi, (anyhow::Error, String)> {
    let mut command = command::pi_command().map_err(|e| (e, String::new()))?;
    command.env("PI_OFFLINE", "1");
    command.args(["--mode", "rpc"]);
    if no_extensions {
        command.arg("--no-extensions");
    }
    if let Some(saved) = &task.acp {
        let target = saved.id.0.as_ref();
        if !target.trim().is_empty() {
            command.args(["--session", target]);
        }
    }
    if let Some(host) = host {
        host.cli.configure(&mut command);
    }

    let job = command::process_job()
        .context(t("Failed to create Pi process job", "无法创建 Pi 进程作业"))
        .map_err(|e| (e, String::new()))?;
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = Command::from(command)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context(t("Failed to start Pi RPC process", "无法启动 Pi RPC 进程"))
        .map_err(|e| (e, String::new()))?;
    command::assign_child_job(&job, &child)
        .context(t(
            "Failed to bind Pi process to session lifecycle",
            "无法将 Pi 进程绑定到会话生命周期",
        ))
        .map_err(|e| (e, String::new()))?;

    let stdin = child
        .stdin
        .take()
        .context(t("Pi is missing standard input", "Pi 缺少标准输入"))
        .map_err(|e| (e, String::new()))?;
    let stdout = child
        .stdout
        .take()
        .context(t("Pi is missing standard output", "Pi 缺少标准输出"))
        .map_err(|e| (e, String::new()))?;
    let stderr = child.stderr.take();

    let stderr_tail = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(24)));
    let stderr_handle = stderr.map(|stream| {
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
                            let mut guard = tail.lock().unwrap();
                            if guard.len() >= 20 {
                                guard.pop_front();
                            }
                            guard.push_back(line);
                        }
                    }
                }
            }
        })
    });

    let rpc = Arc::new(PiRpc::new(stdin));
    let state = Arc::new(Mutex::new(RunState::default()));
    let (internal_tx, internal_rx) = mpsc::unbounded_channel::<InternalEvent>();

    let reader_rpc = rpc.clone();
    let reader_state = state.clone();
    let reader_events = events.clone();
    let reader_cwd = cwd.to_path_buf();
    let reader_internal = internal_tx.clone();
    let reader_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = trim_jsonl_line(&buf);
                    if line.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(line) else {
                        continue;
                    };
                    if msg.get("type").and_then(Value::as_str) == Some("response") {
                        if let Some(id) = msg.get("id").and_then(Value::as_str)
                            && let Some(tx) = reader_rpc.pending.lock().unwrap().remove(id)
                        {
                            if msg.get("success").and_then(Value::as_bool) == Some(true) {
                                let _ =
                                    tx.send(Ok(msg.get("data").cloned().unwrap_or(Value::Null)));
                            } else {
                                let err = msg
                                    .get("error")
                                    .and_then(Value::as_str)
                                    .unwrap_or_else(|| t("Pi command failed", "Pi 命令执行失败"))
                                    .to_owned();
                                let _ = tx.send(Err(err));
                            }
                        }
                        continue;
                    }
                    handle_event(
                        &msg,
                        &reader_cwd,
                        &reader_state,
                        &reader_events,
                        &reader_internal,
                    );
                }
            }
        }
        let waiters: Vec<_> = reader_rpc
            .pending
            .lock()
            .unwrap()
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        for tx in waiters {
            let _ = tx.send(Err(t("Pi process exited", "Pi 进程已退出").into()));
        }
        let _ = reader_internal.send(InternalEvent::ReaderClosed);
    });

    let init_result: Result<(Value, Value, Result<Value>)> = async {
        let (st, models, cmds) = tokio::join!(
            rpc.request(json!({"type": "get_state"}), Duration::from_secs(20)),
            rpc.request(
                json!({"type": "get_available_models"}),
                Duration::from_secs(20)
            ),
            rpc.request(json!({"type": "get_commands"}), Duration::from_secs(10)),
        );
        Ok((st?, models?, cmds))
    }
    .await;

    match init_result {
        Ok((state_data, models_data, commands_res)) => Ok(InitializedPi {
            _job: job,
            child,
            rpc,
            state,
            internal_tx,
            internal_rx,
            reader_handle,
            stderr_handle,
            stderr_tail,
            state_data,
            models_data,
            commands_res,
        }),
        Err(error) => {
            reader_handle.abort();
            if let Some(h) = stderr_handle {
                h.abort();
            }
            let _ = child.start_kill();
            let detail = format_stderr_tail(&stderr_tail);
            Err((error, detail))
        }
    }
}

pub(crate) async fn connect(
    task: Conversation,
    directory: PathBuf,
    commands: async_channel::Receiver<Input>,
    events: &async_channel::Sender<Event>,
    host: Option<&acp::ChatHost>,
) -> Result<()> {
    let (cwd, canonical) = acp::resolve_cwd(&task, &directory)?;
    let force_no_ext = PI_FORCE_NO_EXTENSIONS.load(Ordering::Relaxed);
    let initialized = match spawn_and_init_rpc(&task, &cwd, events, host, force_no_ext).await {
        Ok(init) => init,
        Err((error, detail))
            if !force_no_ext && should_retry_without_extensions(&detail, &format!("{error:#}")) =>
        {
            match spawn_and_init_rpc(&task, &cwd, events, host, true).await {
                Ok(init) => {
                    PI_FORCE_NO_EXTENSIONS.store(true, Ordering::Relaxed);
                    init
                }
                Err((retry_error, retry_detail)) => {
                    let tail = if !retry_detail.is_empty() {
                        retry_detail
                    } else {
                        detail
                    };
                    if tail.is_empty() {
                        return Err(retry_error.context(t(
                            "Failed to initialize Pi RPC session",
                            "初始化 Pi RPC 会话失败",
                        )));
                    }
                    return Err(anyhow!(
                        "{}",
                        crate::tf!(
                            "Failed to initialize Pi RPC session: {retry_error:#}\n{tail}",
                            "初始化 Pi RPC 会话失败：{retry_error:#}\n{tail}"
                        )
                    ));
                }
            }
        }
        Err((error, detail)) => {
            if detail.is_empty() {
                return Err(error.context(t(
                    "Failed to initialize Pi RPC session",
                    "初始化 Pi RPC 会话失败",
                )));
            }
            return Err(anyhow!(
                "{}",
                crate::tf!(
                    "Failed to initialize Pi RPC session: {error:#}\n{detail}",
                    "初始化 Pi RPC 会话失败：{error:#}\n{detail}"
                )
            ));
        }
    };
    let InitializedPi {
        _job,
        mut child,
        rpc,
        state,
        internal_tx,
        mut internal_rx,
        reader_handle,
        stderr_handle,
        stderr_tail,
        state_data,
        models_data,
        commands_res,
    } = initialized;

    let session_key = state_data
        .get("sessionFile")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            state_data
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    if task.acp.is_none() && !task.name.trim().is_empty() {
        let _ = rpc
            .request(
                json!({"type": "set_session_name", "name": task.name}),
                Duration::from_secs(5),
            )
            .await;
    }

    let mut cli_prefix = None;
    if task.acp.is_some() {
        if let Ok(messages_data) = rpc
            .request(json!({"type": "get_messages"}), Duration::from_secs(20))
            .await
            && let Some(messages) = messages_data.get("messages").and_then(Value::as_array)
            && !messages.is_empty()
        {
            cli_prefix = replay_messages(messages, &cwd, events);
            let _ = events.try_send(Event::HistoryLoaded);
        }
        if let Ok(stats) = rpc
            .request(
                json!({"type": "get_session_stats"}),
                Duration::from_secs(10),
            )
            .await
            && let Some(usage) = parse_session_stats_usage(&stats)
        {
            let _ = events.try_send(Event::Usage(usage));
        }
    }

    if let Ok(cmds_data) = commands_res {
        let available = parse_commands(&cmds_data);
        if !available.is_empty() {
            let _ = events.try_send(Event::Update(Box::new(
                SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(available)),
            )));
        }
    }

    let models = parse_models(&models_data);
    let mut current_model =
        parse_model_key(state_data.get("model")).or_else(|| models.first().map(PiModel::key));
    let mut current_thinking = state_data
        .get("thinkingLevel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "off".to_owned());

    let saved = SavedSession {
        id: SessionId::new(session_key),
        cwd: canonical,
    };
    let config = build_config_options(&models, current_model.as_deref(), &current_thinking);
    let _ = events.try_send(Event::Ready(
        saved,
        Restore::Load,
        (!config.is_empty()).then_some(config),
    ));

    let mut pending_host = host.filter(|host| host.cli.prompt_needed(cli_prefix.as_deref()));

    loop {
        tokio::select! {
            internal = internal_rx.recv() => {
                match internal {
                    Some(InternalEvent::AgentEnd { stop_reason, error_message }) => {
                        if let Ok(stats) = rpc
                            .request(json!({"type": "get_session_stats"}), Duration::from_secs(10))
                            .await
                            && let Some(usage) = parse_session_stats_usage(&stats)
                        {
                            let _ = events.try_send(Event::Usage(usage));
                        }
                        if let Some(err) = error_message {
                            let _ = events.try_send(Event::PromptError(format_pi_error(&err)));
                        }
                        let _ = events.try_send(Event::End(stop_reason));
                    }
                    Some(InternalEvent::CompactionDone { result }) => {
                        let (aborted, active_id) = {
                            let mut st = state.lock().unwrap();
                            let aborted = std::mem::take(&mut st.abort_requested);
                            let active_id = st.active_compaction_id.take();
                            (aborted, active_id)
                        };
                        match result {
                            Ok(data) => {
                                let summary_text = format_pi_compaction_message(Some(&data));
                                if let Some(call_id) = active_id {
                                    let fields = ToolCallUpdateFields::new()
                                        .status(ToolCallStatus::Completed)
                                        .content(vec![ToolCallContent::Content(Content::new(
                                            ContentBlock::Text(TextContent::new(
                                                summary_text.clone(),
                                            )),
                                        ))]);
                                    let _ = events.try_send(Event::Update(Box::new(
                                        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                                            ToolCallId::new(call_id),
                                            fields,
                                        )),
                                    )));
                                }
                                if let Ok(stats) = rpc
                                    .request(
                                        json!({"type": "get_session_stats"}),
                                        Duration::from_secs(10),
                                    )
                                    .await
                                    && let Some(usage) = parse_session_stats_usage(&stats)
                                {
                                    let _ = events.try_send(Event::Usage(usage));
                                }
                                let _ = events.try_send(Event::Update(Box::new(
                                    SessionUpdate::AgentMessageChunk(ContentChunk::new(
                                        ContentBlock::Text(TextContent::new(summary_text)),
                                    )),
                                )));
                                pending_host = host;
                                let _ = events.try_send(Event::End(StopReason::EndTurn));
                            }
                            Err(error) => {
                                if let Some(call_id) = active_id {
                                    let fields =
                                        ToolCallUpdateFields::new().status(ToolCallStatus::Failed);
                                    let _ = events.try_send(Event::Update(Box::new(
                                        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                                            ToolCallId::new(call_id),
                                            fields,
                                        )),
                                    )));
                                }
                                if aborted || error.to_ascii_lowercase().contains("abort") {
                                    let _ = events.try_send(Event::End(StopReason::Cancelled));
                                } else {
                                    let _ = events.try_send(Event::PromptError(crate::tf!(
                                        "Context compaction failed: {}",
                                        "上下文压缩失败：{}",
                                        format_pi_error(&error)
                                    )));
                                }
                            }
                        }
                    }
                    Some(InternalEvent::ReaderClosed) | None => {
                        let detail = format_stderr_tail(&stderr_tail);
                        let msg = if detail.is_empty() {
                            t("Pi process exited unexpectedly", "Pi 进程已意外退出").to_owned()
                        } else {
                            crate::tf!(
                                "Pi process exited unexpectedly: {detail}",
                                "Pi 进程已意外退出：{detail}"
                            )
                        };
                        let _ = events.try_send(Event::Disconnected(msg));
                        break;
                    }
                }
            }
            command = commands.recv() => {
                let Ok(input) = command else {
                    break;
                };
                match input {
                    Input::Extensions(_) => unreachable!("handled by the session worker"),
                    Input::Prompt(text, attachments) => {
                        if let Some(instructions) = acp::parse_compact_command(&text) {
                            if !attachments.images.is_empty() || !attachments.files.is_empty() {
                                let _ = events.try_send(Event::PromptError(
                                    t(
                                        "/compact does not support image or file attachments.",
                                        "/compact 命令不支持附带图片或文件。",
                                    )
                                    .into(),
                                ));
                                continue;
                            }
                            let call_id = start_compaction_tool(&state, events);
                            let _ = call_id;
                            let mut payload = json!({"type": "compact"});
                            if !instructions.is_empty() {
                                payload["customInstructions"] = Value::String(instructions.to_owned());
                            }
                            let rpc_clone = rpc.clone();
                            let tx_clone = internal_tx.clone();
                            tokio::spawn(async move {
                                let result = rpc_clone
                                    .request(payload, Duration::from_secs(600))
                                    .await
                                    .map_err(|error| format!("{error:#}"));
                                let _ = tx_clone.send(InternalEvent::CompactionDone { result });
                            });
                            continue;
                        }
                        let (mut message, images) = build_pi_prompt(&text, &attachments);
                        let mut injected_prompt = None;
                        if acp::should_inject_host_prompt(&text)
                            && let Some(host) = pending_host
                        {
                            let Some(memory) = host.read_memory(events) else {
                                let _ = events.try_send(Event::End(StopReason::EndTurn));
                                continue;
                            };
                            let prefix = host.cli.prompt_prefix(&memory);
                            message = format!("{prefix}{message}");
                            injected_prompt = Some(prefix);
                        }
                        let mut payload = json!({
                            "type": "prompt",
                            "message": message,
                        });
                        if !images.is_empty() {
                            payload["images"] = Value::Array(images);
                        }
                        match rpc.request(payload, Duration::from_secs(30)).await {
                            Ok(resp) => {
                                if let Some(prefix) = injected_prompt {
                                    let _ = events.try_send(Event::InjectedPrompt(prefix));
                                    pending_host = None;
                                }
                                if resp.get("disposition").and_then(Value::as_str)
                                    == Some("handled")
                                {
                                    let _ = events.try_send(Event::End(StopReason::EndTurn));
                                }
                            }
                            Err(error) => {
                                let _ = events.try_send(Event::PromptError(format_pi_error(&format!("{error:#}"))));
                            }
                        }
                    }
                    Input::Steer { entry, text, attachments } => {
                        let (message, images) = build_pi_prompt(&text, &attachments);
                        let mut payload = json!({
                            "type": "steer",
                            "message": message,
                        });
                        if !images.is_empty() {
                            payload["images"] = Value::Array(images);
                        }
                        let result = rpc
                            .request(payload, Duration::from_secs(15))
                            .await
                            .map(|_| ())
                            .map_err(|error| format!("{error:#}"));
                        let _ = events.try_send(Event::SteerResult(entry, result));
                    }
                    Input::SetConfig(id, value, category) => {
                        let outcome = if id.0.as_ref() == CONFIG_MODEL_ID
                            || category == SessionConfigOptionCategory::Model
                        {
                            let (provider, model_id) =
                                resolve_model_target(&models, value.0.as_ref());
                            match (provider, model_id) {
                                (Some(provider), Some(model_id)) => {
                                    match rpc
                                        .request(
                                            json!({
                                                "type": "set_model",
                                                "provider": provider,
                                                "modelId": model_id,
                                            }),
                                            Duration::from_secs(15),
                                        )
                                        .await
                                    {
                                        Ok(resp) => {
                                            current_model = parse_model_key(Some(&resp))
                                                .or_else(|| Some(format!("{provider}/{model_id}")));
                                            if let Ok(st) = rpc
                                                .request(
                                                    json!({"type": "get_state"}),
                                                    Duration::from_secs(10),
                                                )
                                                .await
                                                && let Some(level) =
                                                    st.get("thinkingLevel").and_then(Value::as_str)
                                            {
                                                current_thinking = level.to_owned();
                                            }
                                            Ok(build_config_options(
                                                &models,
                                                current_model.as_deref(),
                                                &current_thinking,
                                            ))
                                        }
                                        Err(error) => Err(format_pi_error(&format!("{error:#}"))),
                                    }
                                }
                                _ => Err(crate::tf!(
                                    "Invalid model identifier: {}",
                                    "无效的模型标识：{}",
                                    value.0
                                )),
                            }
                        } else if id.0.as_ref() == CONFIG_THINKING_ID
                            || category == SessionConfigOptionCategory::ThoughtLevel
                        {
                            match rpc
                                .request(
                                    json!({
                                        "type": "set_thinking_level",
                                        "level": value.0.as_ref(),
                                    }),
                                    Duration::from_secs(10),
                                )
                                .await
                            {
                                Ok(_) => {
                                    current_thinking = value.0.to_string();
                                    Ok(build_config_options(
                                        &models,
                                        current_model.as_deref(),
                                        &current_thinking,
                                    ))
                                }
                                Err(error) => Err(format_pi_error(&format!("{error:#}"))),
                            }
                        } else {
                            Ok(build_config_options(
                                &models,
                                current_model.as_deref(),
                                &current_thinking,
                            ))
                        };
                        let _ = events.try_send(Event::ConfigSet(outcome));
                    }
                    Input::Cancel => {
                        state.lock().unwrap().abort_requested = true;
                        let _ = rpc
                            .request(json!({"type": "abort"}), Duration::from_secs(10))
                            .await;
                    }
                    Input::Decide(token, _) => {
                        let _ = events.try_send(Event::PermissionClosed(token));
                    }
                    Input::Answer(token, answer) => {
                        let pending = state.lock().unwrap().questions.remove(&token);
                        if let Some(req) = pending {
                            let response = build_extension_ui_response(&req, &answer);
                            let _ = rpc.send_json(&response).await;
                        }
                        let _ = events.try_send(Event::QuestionClosed(token));
                    }
                }
            }
        }
    }

    reader_handle.abort();
    if let Some(h) = stderr_handle {
        h.abort();
    }
    let _ = child.start_kill();
    Ok(())
}

fn trim_jsonl_line(buf: &[u8]) -> &str {
    let mut slice = buf;
    if slice.ends_with(b"\n") {
        slice = &slice[..slice.len() - 1];
    }
    if slice.ends_with(b"\r") {
        slice = &slice[..slice.len() - 1];
    }
    std::str::from_utf8(slice).unwrap_or("").trim()
}

fn format_stderr_tail(tail: &Arc<Mutex<VecDeque<String>>>) -> String {
    let guard = tail.lock().unwrap();
    guard.iter().cloned().collect::<Vec<_>>().join("\n")
}

fn format_pi_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("no api key")
        || lower.contains("api key")
            && (lower.contains("missing")
                || lower.contains("not found")
                || lower.contains("invalid")
                || lower.contains("required"))
        || lower.contains("401")
        || lower.contains("unauthorized")
    {
        crate::tf!(
            "Pi model authentication is incomplete or API key is invalid ({raw}). Click \"Sign in now\" and run /login in the terminal or configure environment variables, then try again.",
            "Pi 尚未完成模型认证或 API Key 无效（{raw}）。请点击「立即登录」在终端输入 /login 或配置环境变量后重试。"
        )
    } else {
        raw.to_owned()
    }
}

fn build_pi_prompt(text: &str, attachments: &Attachments) -> (String, Vec<Value>) {
    let message = attachments.prompt_text(text).into_owned();
    let images = attachments
        .images
        .iter()
        .map(|image| {
            json!({
                "type": "image",
                "data": image.data,
                "mimeType": image.mime_type,
            })
        })
        .collect();
    (message, images)
}

fn parse_model_key(value: Option<&Value>) -> Option<String> {
    let obj = value?.as_object()?;
    let id = obj.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let provider = obj
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if provider.is_empty() {
        Some(id.to_owned())
    } else {
        Some(format!("{provider}/{id}"))
    }
}

fn parse_models(data: &Value) -> Vec<PiModel> {
    let Some(list) = data.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for item in list {
        let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let provider = item
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        let key = if provider.is_empty() {
            id.to_owned()
        } else {
            format!("{provider}/{id}")
        };
        if !seen.insert(key) {
            continue;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let reasoning = item
            .get("reasoning")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let context_window = item.get("contextWindow").and_then(Value::as_u64);
        models.push(PiModel {
            provider,
            id: id.to_owned(),
            name,
            reasoning,
            context_window,
        });
    }
    models
}

fn resolve_model_target(models: &[PiModel], value: &str) -> (Option<String>, Option<String>) {
    let trimmed = value.trim();
    if let Some(model) = models
        .iter()
        .find(|m| m.key() == trimmed || m.id == trimmed)
    {
        return (Some(model.provider.clone()), Some(model.id.clone()));
    }
    if let Some((provider, model_id)) = trimmed.split_once('/') {
        let provider = provider.trim();
        let model_id = model_id.trim();
        if !provider.is_empty() && !model_id.is_empty() {
            return (Some(provider.to_owned()), Some(model_id.to_owned()));
        }
    }
    (None, None)
}

fn build_config_options(
    models: &[PiModel],
    current_model: Option<&str>,
    current_thinking: &str,
) -> Vec<SessionConfigOption> {
    let mut options = Vec::new();
    let mut model_choices: Vec<SessionConfigSelectOption> = models
        .iter()
        .map(|model| {
            let mut choice = SessionConfigSelectOption::new(model.key(), model.display_name());
            if let Some(desc) = model.description() {
                choice = choice.description(desc);
            }
            choice
        })
        .collect();

    if let Some(active) = current_model.filter(|s| !s.is_empty())
        && !models.iter().any(|m| m.key() == active)
    {
        model_choices.insert(
            0,
            SessionConfigSelectOption::new(active.to_owned(), active.to_owned()),
        );
    }

    if !model_choices.is_empty() {
        let active_value = current_model
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| model_choices[0].value.0.to_string());
        options.push(
            SessionConfigOption::select(
                CONFIG_MODEL_ID,
                t("Model", "模型"),
                active_value,
                model_choices,
            )
            .category(SessionConfigOptionCategory::Model),
        );
    }

    let supports_reasoning = current_model
        .and_then(|active| models.iter().find(|m| m.key() == active))
        .map(|m| m.reasoning)
        .unwrap_or(true);
    if supports_reasoning {
        let active_thinking = if THINKING_LEVELS
            .iter()
            .any(|(id, _, _, _, _)| *id == current_thinking)
        {
            current_thinking
        } else {
            "off"
        };
        let choices = THINKING_LEVELS
            .iter()
            .map(|(id, label_en, label_zh, desc_en, desc_zh)| {
                SessionConfigSelectOption::new(*id, t(label_en, label_zh))
                    .description(t(desc_en, desc_zh))
            })
            .collect::<Vec<_>>();
        options.push(
            SessionConfigOption::select(
                CONFIG_THINKING_ID,
                t("Thinking level", "思考强度"),
                active_thinking.to_owned(),
                choices,
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        );
    }

    options
}

fn parse_commands(data: &Value) -> Vec<AvailableCommand> {
    let Some(list) = data.get("commands").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut commands = Vec::new();
    for entry in list {
        let Some(name) = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(name.to_owned()) {
            continue;
        }
        let description = entry
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        commands.push(AvailableCommand::new(
            name.to_owned(),
            description.to_owned(),
        ));
    }
    commands
}

fn parse_session_stats_usage(stats: &Value) -> Option<ContextUsage> {
    let mut usage = ContextUsage::default();
    if let Some(ctx) = stats.get("contextUsage").and_then(Value::as_object) {
        usage.context_used = ctx.get("tokens").and_then(Value::as_u64);
        usage.context_size = ctx.get("contextWindow").and_then(Value::as_u64);
    }
    if let Some(tokens) = stats.get("tokens").and_then(Value::as_object) {
        let input = tokens.get("input").and_then(Value::as_u64).unwrap_or(0);
        let output = tokens.get("output").and_then(Value::as_u64).unwrap_or(0);
        let cached_input = tokens.get("cacheRead").and_then(Value::as_u64).unwrap_or(0);
        let cache_write = tokens
            .get("cacheWrite")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total = tokens
            .get("total")
            .and_then(Value::as_u64)
            .unwrap_or(input + output + cached_input + cache_write);
        if total > 0 {
            usage.total = Some(TokenBreakdown {
                total,
                input,
                cached_input,
                cache_write,
                output,
                reasoning: 0,
            });
        }
    }
    if let Some(cost) = stats
        .get("cost")
        .and_then(Value::as_f64)
        .filter(|&c| c > 0.0)
    {
        usage.cost_amount = Some(cost);
        usage.cost_currency = Some("USD".into());
    }
    if usage.context_used.is_some()
        || usage.context_size.is_some()
        || usage.total.is_some()
        || usage.cost_amount.is_some()
    {
        Some(usage)
    } else {
        None
    }
}

fn parse_message_usage(message: &Value) -> Option<ContextUsage> {
    let raw = message.get("usage")?.as_object()?;
    let input = raw.get("input").and_then(Value::as_u64).unwrap_or(0);
    let output = raw.get("output").and_then(Value::as_u64).unwrap_or(0);
    let cached_input = raw.get("cacheRead").and_then(Value::as_u64).unwrap_or(0);
    let cache_write = raw.get("cacheWrite").and_then(Value::as_u64).unwrap_or(0);
    let total = raw
        .get("totalTokens")
        .and_then(Value::as_u64)
        .unwrap_or(input + output + cached_input + cache_write);
    if total == 0 {
        return None;
    }
    Some(ContextUsage {
        last: Some(TokenBreakdown {
            total,
            input,
            cached_input,
            cache_write,
            output,
            reasoning: 0,
        }),
        ..ContextUsage::default()
    })
}

fn pi_stream_chunk_id(
    prefix: &str,
    msg: &Value,
    delta_event: &Value,
    state: &Arc<Mutex<RunState>>,
    is_thought: bool,
) -> String {
    if let Some(ts) = msg.pointer("/message/timestamp").and_then(Value::as_i64) {
        if let Some(idx) = delta_event.get("contentIndex").and_then(Value::as_u64) {
            return format!("{prefix}-{ts}-{idx}");
        }
        return format!("{prefix}-{ts}");
    }
    let mut st = state.lock().unwrap();
    let slot = if is_thought {
        &mut st.active_thought_id
    } else {
        &mut st.active_message_id
    };
    if let Some(existing) = slot.clone() {
        return existing;
    }
    st.message_seq += 1;
    let id = format!("{prefix}-{}", st.message_seq);
    if is_thought {
        st.active_thought_id = Some(id.clone());
    } else {
        st.active_message_id = Some(id.clone());
    }
    id
}

fn handle_event(
    msg: &Value,
    cwd: &Path,
    state: &Arc<Mutex<RunState>>,
    events: &async_channel::Sender<Event>,
    internal_tx: &mpsc::UnboundedSender<InternalEvent>,
) {
    let Some(kind) = msg.get("type").and_then(Value::as_str) else {
        return;
    };
    match kind {
        "agent_start" => {
            let mut st = state.lock().unwrap();
            st.abort_requested = false;
            st.last_stop_reason = None;
            st.last_error_message = None;
            st.active_message_id = None;
            st.active_thought_id = None;
            st.tool_args.clear();
        }
        "message_start" => {
            if msg.pointer("/message/role").and_then(Value::as_str) == Some("assistant") {
                let mut st = state.lock().unwrap();
                st.active_message_id = None;
                st.active_thought_id = None;
            }
        }
        "message_update" => {
            let Some(delta_event) = msg.get("assistantMessageEvent") else {
                return;
            };
            let Some(delta_type) = delta_event.get("type").and_then(Value::as_str) else {
                return;
            };
            match delta_type {
                "text_delta" => {
                    if let Some(delta) = delta_event.get("delta").and_then(Value::as_str)
                        && !delta.is_empty()
                    {
                        let mut chunk =
                            ContentChunk::new(ContentBlock::Text(TextContent::new(delta)));
                        chunk.message_id = Some(
                            pi_stream_chunk_id("pi-msg", msg, delta_event, state, false).into(),
                        );
                        let _ = events.try_send(Event::Update(Box::new(
                            SessionUpdate::AgentMessageChunk(chunk),
                        )));
                    }
                }
                "thinking_delta" => {
                    if let Some(delta) = delta_event.get("delta").and_then(Value::as_str)
                        && !delta.is_empty()
                    {
                        let mut chunk =
                            ContentChunk::new(ContentBlock::Text(TextContent::new(delta)));
                        chunk.message_id = Some(
                            pi_stream_chunk_id("pi-thought", msg, delta_event, state, true).into(),
                        );
                        let _ = events.try_send(Event::Update(Box::new(
                            SessionUpdate::AgentThoughtChunk(chunk),
                        )));
                    }
                }
                "done" => {
                    if let Some(reason) = delta_event.get("reason").and_then(Value::as_str) {
                        state.lock().unwrap().last_stop_reason = Some(reason.to_owned());
                    }
                }
                "error" => {
                    let mut st = state.lock().unwrap();
                    if let Some(reason) = delta_event.get("reason").and_then(Value::as_str) {
                        st.last_stop_reason = Some(reason.to_owned());
                    }
                    if let Some(err) = delta_event
                        .pointer("/error/errorMessage")
                        .or_else(|| delta_event.get("errorMessage"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        st.last_error_message = Some(err.to_owned());
                    }
                }
                _ => {}
            }
        }
        "message_end" => {
            if let Some(message) = msg.get("message")
                && message.get("role").and_then(Value::as_str) == Some("assistant")
            {
                let mut st = state.lock().unwrap();
                st.active_message_id = None;
                st.active_thought_id = None;
                if let Some(reason) = message.get("stopReason").and_then(Value::as_str) {
                    st.last_stop_reason = Some(reason.to_owned());
                }
                if let Some(err) = message
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    st.last_error_message = Some(err.to_owned());
                }
                drop(st);
                if let Some(usage) = parse_message_usage(message) {
                    let _ = events.try_send(Event::Usage(usage));
                }
            }
        }
        "tool_execution_start" => {
            let Some(call_id) = msg.get("toolCallId").and_then(Value::as_str) else {
                return;
            };
            let tool_name = msg
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let args = msg.get("args").cloned().unwrap_or(Value::Null);
            {
                let mut st = state.lock().unwrap();
                st.active_message_id = None;
                st.active_thought_id = None;
                st.tool_args
                    .insert(call_id.to_owned(), (tool_name.to_owned(), args.clone()));
            }
            let call = build_tool_call(call_id, tool_name, &args, cwd, ToolCallStatus::InProgress);
            let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCall(call))));
        }
        "tool_execution_update" => {
            let Some(call_id) = msg.get("toolCallId").and_then(Value::as_str) else {
                return;
            };
            let partial_text = msg
                .get("partialResult")
                .map(extract_tool_result_text)
                .unwrap_or_default();
            if partial_text.is_empty() {
                return;
            }
            let fields = ToolCallUpdateFields::new()
                .status(ToolCallStatus::InProgress)
                .content(vec![ToolCallContent::Content(Content::new(
                    ContentBlock::Text(TextContent::new(partial_text)),
                ))]);
            let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                ToolCallUpdate::new(ToolCallId::new(call_id), fields),
            ))));
        }
        "tool_execution_end" => {
            let Some(call_id) = msg.get("toolCallId").and_then(Value::as_str) else {
                return;
            };
            let fallback_name = msg
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let (tool_name, args) = state
                .lock()
                .unwrap()
                .tool_args
                .remove(call_id)
                .unwrap_or_else(|| (fallback_name.to_owned(), Value::Null));
            let is_error = msg.get("isError").and_then(Value::as_bool).unwrap_or(false);
            let result = msg.get("result").cloned().unwrap_or(Value::Null);
            let update =
                build_tool_call_end_update(call_id, &tool_name, &args, &result, is_error, cwd);
            let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                update,
            ))));
        }
        "agent_end" => {
            let mut st = state.lock().unwrap();
            let last_assistant = msg
                .get("messages")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .rev()
                        .find(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
                });
            let stop_str = last_assistant
                .and_then(|m| m.get("stopReason").and_then(Value::as_str))
                .map(str::to_owned)
                .or_else(|| st.last_stop_reason.take());
            let error_message = last_assistant
                .and_then(|m| m.get("errorMessage").and_then(Value::as_str))
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| st.last_error_message.take());
            let aborted = st.abort_requested || stop_str.as_deref() == Some("aborted");
            st.abort_requested = false;
            st.active_message_id = None;
            st.active_thought_id = None;
            drop(st);

            let stop_reason = if aborted {
                StopReason::Cancelled
            } else if stop_str.as_deref() == Some("length") {
                StopReason::MaxTokens
            } else {
                StopReason::EndTurn
            };
            let error_to_report = if aborted { None } else { error_message };
            let _ = internal_tx.send(InternalEvent::AgentEnd {
                stop_reason,
                error_message: error_to_report,
            });
        }
        "compaction_start" => {
            start_compaction_tool(state, events);
        }
        "compaction_end" => {
            let aborted = msg.get("aborted").and_then(Value::as_bool).unwrap_or(false);
            let error_message = msg
                .get("errorMessage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let result = msg.get("result");
            let call_id = {
                let mut st = state.lock().unwrap();
                st.active_compaction_id.take().unwrap_or_else(|| {
                    st.compaction_seq += 1;
                    format!("pi-compact-{}", st.compaction_seq)
                })
            };
            let status = if aborted || error_message.is_some() {
                ToolCallStatus::Failed
            } else {
                ToolCallStatus::Completed
            };
            let detail = if aborted {
                t("Context compaction cancelled.", "上下文压缩已取消。").to_owned()
            } else if let Some(err) = error_message {
                crate::tf!("Context compaction failed: {err}", "上下文压缩失败：{err}")
            } else {
                format_pi_compaction_message(result)
            };
            let fields =
                ToolCallUpdateFields::new()
                    .status(status)
                    .content(vec![ToolCallContent::Content(Content::new(
                        ContentBlock::Text(TextContent::new(detail)),
                    ))]);
            let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                ToolCallUpdate::new(ToolCallId::new(call_id), fields),
            ))));
        }
        "extension_ui_request" => {
            let Some(pi_id) = msg.get("id").and_then(Value::as_str) else {
                return;
            };
            let Some(method) = msg.get("method").and_then(Value::as_str) else {
                return;
            };
            if let Some((ui_method, question)) = parse_extension_ui_question(method, msg) {
                let token = Uuid::new_v4();
                state.lock().unwrap().questions.insert(
                    token,
                    PendingUiRequest {
                        pi_id: pi_id.to_owned(),
                        method: ui_method,
                    },
                );
                let _ = events.try_send(Event::Question(token, question));
            } else if method == "notify"
                && msg.get("notifyType").and_then(Value::as_str) == Some("error")
                && let Some(text) = msg.get("message").and_then(Value::as_str)
                && !text.trim().is_empty()
            {
                let _ = events.try_send(Event::PromptError(text.to_owned()));
            }
        }
        _ => {}
    }
}

fn tool_kind(name: &str) -> ToolKind {
    match name.to_ascii_lowercase().as_str() {
        "read" => ToolKind::Read,
        "edit" | "write" => ToolKind::Edit,
        "bash" | "shell" => ToolKind::Execute,
        "grep" | "find" | "ls" | "glob" => ToolKind::Search,
        "fetch" | "web_fetch" | "web_search" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

fn tool_arg_path(args: &Value) -> Option<&str> {
    args.get("path")
        .or_else(|| args.get("file_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn resolve_tool_path(raw: &str, cwd: &Path) -> PathBuf {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn tool_title(name: &str, args: &Value, cwd: &Path) -> String {
    match name.to_ascii_lowercase().as_str() {
        "bash" | "shell" => args
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.lines().next().unwrap_or(s).to_owned())
            .unwrap_or_else(|| "Run bash".into()),
        "read" | "edit" | "write" => tool_arg_path(args)
            .map(|raw| format!("File {}", resolve_tool_path(raw, cwd).display()))
            .unwrap_or_else(|| format!("Run {name}")),
        "grep" => {
            let pattern = args.get("pattern").and_then(Value::as_str).unwrap_or("");
            if pattern.is_empty() {
                "Grep".into()
            } else {
                format!("Grep {pattern}")
            }
        }
        "find" => {
            let pattern = args.get("pattern").and_then(Value::as_str).unwrap_or("");
            if pattern.is_empty() {
                "Find files".into()
            } else {
                format!("Find {pattern}")
            }
        }
        "ls" => tool_arg_path(args)
            .map(|p| format!("List {p}"))
            .unwrap_or_else(|| "List directory".into()),
        _ => format!("Run {name}"),
    }
}

fn build_tool_call(
    call_id: &str,
    tool_name: &str,
    args: &Value,
    cwd: &Path,
    status: ToolCallStatus,
) -> ToolCall {
    let mut call = ToolCall::new(ToolCallId::new(call_id), tool_title(tool_name, args, cwd))
        .kind(tool_kind(tool_name))
        .status(status);
    if !args.is_null() {
        call = call.raw_input(args.clone());
    }
    if let Some(raw_path) = tool_arg_path(args) {
        let mut loc = ToolCallLocation::new(resolve_tool_path(raw_path, cwd));
        if let Some(offset) = args.get("offset").and_then(Value::as_u64) {
            loc = loc.line(offset as u32);
        }
        call = call.locations(vec![loc]);
    }
    call
}

fn extract_tool_result_text(result: &Value) -> String {
    if let Some(text) = result.as_str() {
        return text.to_owned();
    }
    let Some(blocks) = result.get("content").and_then(Value::as_array) else {
        return String::new();
    };
    let mut out = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text")
            && let Some(text) = block.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            out.push(text);
        }
    }
    out.join("\n")
}

fn build_tool_diffs(tool_name: &str, args: &Value, cwd: &Path) -> Vec<ToolCallContent> {
    let Some(raw_path) = tool_arg_path(args) else {
        return Vec::new();
    };
    let path = resolve_tool_path(raw_path, cwd);
    match tool_name.to_ascii_lowercase().as_str() {
        "edit" => {
            let mut diffs = Vec::new();
            if let Some(edits) = args.get("edits").and_then(Value::as_array) {
                for edit in edits {
                    if let (Some(old_text), Some(new_text)) = (
                        edit.get("oldText").and_then(Value::as_str),
                        edit.get("newText").and_then(Value::as_str),
                    ) {
                        diffs.push(ToolCallContent::Diff(
                            Diff::new(path.clone(), new_text).old_text(old_text),
                        ));
                    }
                }
            }
            if diffs.is_empty()
                && let (Some(old_text), Some(new_text)) = (
                    args.get("oldText").and_then(Value::as_str),
                    args.get("newText").and_then(Value::as_str),
                )
            {
                diffs.push(ToolCallContent::Diff(
                    Diff::new(path, new_text).old_text(old_text),
                ));
            }
            diffs
        }
        "write" => {
            if let Some(content) = args.get("content").and_then(Value::as_str) {
                vec![ToolCallContent::Diff(Diff::new(path, content))]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

fn build_tool_call_end_update(
    call_id: &str,
    tool_name: &str,
    args: &Value,
    result: &Value,
    is_error: bool,
    cwd: &Path,
) -> ToolCallUpdate {
    let status = if is_error {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    };
    let mut fields = ToolCallUpdateFields::new().status(status);
    if !result.is_null() {
        fields = fields.raw_output(result.clone());
    }
    let mut contents = if !is_error {
        build_tool_diffs(tool_name, args, cwd)
    } else {
        Vec::new()
    };
    let text = extract_tool_result_text(result);
    if !text.is_empty() && (contents.is_empty() || is_error) {
        contents.push(ToolCallContent::Content(Content::new(ContentBlock::Text(
            TextContent::new(text),
        ))));
    }
    if !contents.is_empty() {
        fields = fields.content(contents);
    }
    ToolCallUpdate::new(ToolCallId::new(call_id), fields)
}

fn replay_messages(
    messages: &[Value],
    cwd: &Path,
    events: &async_channel::Sender<Event>,
) -> Option<String> {
    let mut cli_prefix = None;
    let mut tool_calls: HashMap<String, (String, Value)> = HashMap::new();
    let mut resolved_tools: HashSet<String> = HashSet::new();

    for (msg_idx, msg) in messages.iter().enumerate() {
        let Some(role) = msg.get("role").and_then(Value::as_str) else {
            continue;
        };
        match role {
            "user" => {
                let user_msg_id = format!("pi-user-{msg_idx}");
                if let Some(text) = msg.get("content").and_then(Value::as_str) {
                    if let Some(prefix) =
                        emit_replayed_user_text(text, Some(user_msg_id.as_str()), events)
                    {
                        cli_prefix = Some(prefix);
                    }
                } else if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(text) = block.get("text").and_then(Value::as_str)
                                    && let Some(prefix) = emit_replayed_user_text(
                                        text,
                                        Some(user_msg_id.as_str()),
                                        events,
                                    )
                                {
                                    cli_prefix = Some(prefix);
                                }
                            }
                            Some("image") => {
                                if let (Some(data), Some(mime)) = (
                                    block.get("data").and_then(Value::as_str),
                                    block.get("mimeType").and_then(Value::as_str),
                                ) {
                                    let mut chunk = ContentChunk::new(ContentBlock::Image(
                                        ImageContent::new(data, mime),
                                    ));
                                    chunk.message_id = Some(user_msg_id.clone().into());
                                    let _ = events.try_send(Event::Update(Box::new(
                                        SessionUpdate::UserMessageChunk(chunk),
                                    )));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "assistant" => {
                let ts = msg.get("timestamp").and_then(Value::as_i64);
                if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                    for (block_idx, block) in blocks.iter().enumerate() {
                        match block.get("type").and_then(Value::as_str) {
                            Some("thinking") => {
                                if let Some(thought) = block.get("thinking").and_then(Value::as_str)
                                    && !thought.is_empty()
                                {
                                    let mut chunk = ContentChunk::new(ContentBlock::Text(
                                        TextContent::new(thought),
                                    ));
                                    if let Some(ts) = ts {
                                        chunk.message_id =
                                            Some(format!("pi-thought-{ts}-{block_idx}").into());
                                    }
                                    let _ = events.try_send(Event::Update(Box::new(
                                        SessionUpdate::AgentThoughtChunk(chunk),
                                    )));
                                }
                            }
                            Some("text") => {
                                if let Some(text) = block.get("text").and_then(Value::as_str)
                                    && !text.is_empty()
                                {
                                    let mut chunk = ContentChunk::new(ContentBlock::Text(
                                        TextContent::new(text),
                                    ));
                                    if let Some(ts) = ts {
                                        chunk.message_id =
                                            Some(format!("pi-msg-{ts}-{block_idx}").into());
                                    }
                                    let _ = events.try_send(Event::Update(Box::new(
                                        SessionUpdate::AgentMessageChunk(chunk),
                                    )));
                                }
                            }
                            Some("toolCall") => {
                                let Some(call_id) = block.get("id").and_then(Value::as_str) else {
                                    continue;
                                };
                                let tool_name =
                                    block.get("name").and_then(Value::as_str).unwrap_or("tool");
                                let args = block.get("arguments").cloned().unwrap_or(Value::Null);
                                tool_calls.insert(
                                    call_id.to_owned(),
                                    (tool_name.to_owned(), args.clone()),
                                );
                                let call = build_tool_call(
                                    call_id,
                                    tool_name,
                                    &args,
                                    cwd,
                                    ToolCallStatus::InProgress,
                                );
                                let _ = events.try_send(Event::Update(Box::new(
                                    SessionUpdate::ToolCall(call),
                                )));
                            }
                            _ => {}
                        }
                    }
                }
            }
            "toolResult" => {
                let Some(call_id) = msg.get("toolCallId").and_then(Value::as_str) else {
                    continue;
                };
                let fallback_name = msg
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let (tool_name, args) = tool_calls
                    .get(call_id)
                    .cloned()
                    .unwrap_or_else(|| (fallback_name.to_owned(), Value::Null));
                let is_error = msg.get("isError").and_then(Value::as_bool).unwrap_or(false);
                resolved_tools.insert(call_id.to_owned());
                let update =
                    build_tool_call_end_update(call_id, &tool_name, &args, msg, is_error, cwd);
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                    update,
                ))));
            }
            "compactionSummary" => {
                let summary_text = format_pi_compaction_message(Some(msg));
                let call_id = format!("pi-compact-replay-{msg_idx}");
                let call = ToolCall::new(ToolCallId::new(call_id), acp::compact_tool_title())
                    .kind(ToolKind::Other)
                    .status(ToolCallStatus::Completed)
                    .content(vec![ToolCallContent::Content(Content::new(
                        ContentBlock::Text(TextContent::new(summary_text.clone())),
                    ))]);
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCall(call))));
                let mut chunk =
                    ContentChunk::new(ContentBlock::Text(TextContent::new(summary_text)));
                chunk.message_id = Some(format!("pi-compact-msg-{msg_idx}").into());
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
                    chunk,
                ))));
            }
            "bashExecution" => {
                let cmd = msg.get("command").and_then(Value::as_str).unwrap_or("bash");
                let output = msg.get("output").and_then(Value::as_str).unwrap_or("");
                let exit_code = msg.get("exitCode").and_then(Value::as_i64).unwrap_or(0);
                let call_id = format!("bash-{}", Uuid::new_v4());
                let status = if exit_code == 0 {
                    ToolCallStatus::Completed
                } else {
                    ToolCallStatus::Failed
                };
                let mut call = ToolCall::new(ToolCallId::new(call_id), cmd.to_owned())
                    .kind(ToolKind::Execute)
                    .status(status);
                if !output.is_empty() {
                    call = call.content(vec![ToolCallContent::Content(Content::new(
                        ContentBlock::Text(TextContent::new(output)),
                    ))]);
                }
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCall(call))));
            }
            _ => {}
        }
    }

    for call_id in tool_calls.keys() {
        if !resolved_tools.contains(call_id) {
            let fields = ToolCallUpdateFields::new().status(ToolCallStatus::Completed);
            let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                ToolCallUpdate::new(ToolCallId::new(call_id.clone()), fields),
            ))));
        }
    }

    cli_prefix
}

fn start_compaction_tool(
    state: &Arc<Mutex<RunState>>,
    events: &async_channel::Sender<Event>,
) -> String {
    let mut st = state.lock().unwrap();
    if let Some(existing) = st.active_compaction_id.clone() {
        return existing;
    }
    st.compaction_seq += 1;
    let call_id = format!("pi-compact-{}", st.compaction_seq);
    st.active_compaction_id = Some(call_id.clone());
    drop(st);
    let call = ToolCall::new(ToolCallId::new(call_id.clone()), acp::compact_tool_title())
        .kind(ToolKind::Other)
        .status(ToolCallStatus::InProgress);
    let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCall(call))));
    call_id
}

fn format_pi_compaction_message(data: Option<&Value>) -> String {
    let before = data
        .and_then(|v| v.get("tokensBefore"))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0);
    let after = data
        .and_then(|v| v.get("estimatedTokensAfter"))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0);
    match (before, after) {
        (Some(b), Some(a)) => crate::tf!(
            "Session context compaction completed ({b} → ~{a} tokens).",
            "已完成当前会话上下文压缩（{b} → 约 {a} tokens）。"
        ),
        (Some(b), None) => crate::tf!(
            "Session context compaction completed ({b} tokens before compaction).",
            "已完成当前会话上下文压缩（压缩前 {b} tokens）。"
        ),
        _ => acp::compact_completed_message().to_owned(),
    }
}

fn emit_replayed_user_text(
    text: &str,
    message_id: Option<&str>,
    events: &async_channel::Sender<Event>,
) -> Option<String> {
    let display_text = crate::cli::user_text(text);
    let prefix = (display_text.len() < text.len())
        .then(|| text[..text.len() - display_text.len()].to_owned());
    if let Some(prefix) = &prefix {
        let _ = events.try_send(Event::InjectedPrompt(prefix.clone()));
    }
    if !display_text.is_empty() {
        let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(display_text)));
        if let Some(id) = message_id {
            chunk.message_id = Some(id.to_owned().into());
        }
        let _ = events.try_send(Event::Update(Box::new(SessionUpdate::UserMessageChunk(
            chunk,
        ))));
    }
    prefix
}

fn parse_extension_ui_question(method: &str, msg: &Value) -> Option<(UiMethod, Question)> {
    let title = msg
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_else(|| t("Pi extension request", "Pi 扩展请求"))
        .trim()
        .to_owned();
    match method {
        "select" => {
            let options: Vec<ChoiceOption> = msg
                .get("options")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(Value::as_str)
                .map(|opt| ChoiceOption {
                    value: opt.to_owned(),
                    label: opt.to_owned(),
                    description: None,
                })
                .collect();
            if options.is_empty() {
                return None;
            }
            Some((
                UiMethod::Select,
                Question {
                    source: "Pi".into(),
                    message: title.clone(),
                    fields: vec![QuestionField {
                        id: "value".into(),
                        label: title,
                        description: None,
                        kind: FieldKind::Choice {
                            options,
                            multiple: false,
                            other: None,
                            default: Vec::new(),
                            min: None,
                            max: None,
                        },
                        required: true,
                    }],
                },
            ))
        }
        "confirm" => {
            let detail = msg
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Some((
                UiMethod::Confirm,
                Question {
                    source: "Pi".into(),
                    message: detail.clone().unwrap_or_else(|| title.clone()),
                    fields: vec![QuestionField {
                        id: "confirmed".into(),
                        label: title,
                        description: detail,
                        kind: FieldKind::Choice {
                            options: vec![
                                ChoiceOption {
                                    value: "yes".into(),
                                    label: t("Confirm", "确认").into(),
                                    description: None,
                                },
                                ChoiceOption {
                                    value: "no".into(),
                                    label: t("Cancel", "取消").into(),
                                    description: None,
                                },
                            ],
                            multiple: false,
                            other: None,
                            default: vec!["yes".into()],
                            min: None,
                            max: None,
                        },
                        required: true,
                    }],
                },
            ))
        }
        "input" | "editor" => {
            let default = msg
                .get("prefill")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let placeholder = msg
                .get("placeholder")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let ui_method = if method == "editor" {
                UiMethod::Editor
            } else {
                UiMethod::Input
            };
            Some((
                ui_method,
                Question {
                    source: "Pi".into(),
                    message: title.clone(),
                    fields: vec![QuestionField {
                        id: "value".into(),
                        label: title,
                        description: placeholder,
                        kind: FieldKind::Text {
                            secret: false,
                            default,
                            min: None,
                            max: None,
                            note: false,
                        },
                        required: true,
                    }],
                },
            ))
        }
        _ => None,
    }
}

fn build_extension_ui_response(req: &PendingUiRequest, answer: &Answer) -> Value {
    match answer {
        Answer::Decline | Answer::Cancel => json!({
            "type": "extension_ui_response",
            "id": req.pi_id,
            "cancelled": true,
        }),
        Answer::Submit(values) => {
            let first = values.first().map(|(_, v)| v);
            match req.method {
                UiMethod::Confirm => {
                    let confirmed = match first {
                        Some(AnswerValue::Bool(b)) => *b,
                        Some(AnswerValue::Text(s)) => s == "yes" || s.eq_ignore_ascii_case("true"),
                        _ => false,
                    };
                    json!({
                        "type": "extension_ui_response",
                        "id": req.pi_id,
                        "confirmed": confirmed,
                    })
                }
                UiMethod::Select | UiMethod::Input | UiMethod::Editor => {
                    let value = match first {
                        Some(AnswerValue::Text(s) | AnswerValue::Note(s)) => s.clone(),
                        Some(AnswerValue::Many(list)) => list.first().cloned().unwrap_or_default(),
                        Some(AnswerValue::Integer(n)) => n.to_string(),
                        Some(AnswerValue::Number(n)) => n.to_string(),
                        Some(AnswerValue::Bool(b)) => b.to_string(),
                        None => String::new(),
                    };
                    json!({
                        "type": "extension_ui_response",
                        "id": req.pi_id,
                        "value": value,
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_models_and_builds_config_options_with_thinking() {
        let payload = json!({
            "models": [
                {
                    "id": "deepseek-reasoner",
                    "name": "DeepSeek Reasoner",
                    "provider": "deepseek",
                    "reasoning": true,
                    "contextWindow": 131072
                },
                {
                    "id": "deepseek-chat",
                    "name": "DeepSeek Chat",
                    "provider": "deepseek",
                    "reasoning": false,
                    "contextWindow": 65536
                }
            ]
        });
        let models = parse_models(&payload);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].key(), "deepseek/deepseek-reasoner");

        let opts_reasoning =
            build_config_options(&models, Some("deepseek/deepseek-reasoner"), "high");
        assert_eq!(opts_reasoning.len(), 2);
        assert_eq!(opts_reasoning[0].id.0.as_ref(), CONFIG_MODEL_ID);
        assert_eq!(opts_reasoning[1].id.0.as_ref(), CONFIG_THINKING_ID);

        let opts_non_reasoning =
            build_config_options(&models, Some("deepseek/deepseek-chat"), "off");
        assert_eq!(opts_non_reasoning.len(), 1);
        assert_eq!(opts_non_reasoning[0].id.0.as_ref(), CONFIG_MODEL_ID);
    }

    #[test]
    fn builds_diffs_for_pi_edit_and_write_tools() {
        let cwd = Path::new("D:/code/yi-code");
        let edit_args = json!({
            "path": "src/main.rs",
            "edits": [
                { "oldText": "fn a() {}", "newText": "fn a() {\n    println!(\"hi\");\n}" },
                { "oldText": "let x = 1;", "newText": "let x = 2;" }
            ]
        });
        let diffs = build_tool_diffs("edit", &edit_args, cwd);
        assert_eq!(diffs.len(), 2);
        match &diffs[0] {
            ToolCallContent::Diff(diff) => {
                assert_eq!(diff.path, PathBuf::from("D:/code/yi-code/src/main.rs"));
                assert_eq!(diff.old_text.as_deref(), Some("fn a() {}"));
                assert!(diff.new_text.contains("println!"));
            }
            other => panic!("expected Diff, got {other:?}"),
        }

        let write_args = json!({
            "path": "README.md",
            "content": "# Hello\n"
        });
        let write_diffs = build_tool_diffs("write", &write_args, cwd);
        assert_eq!(write_diffs.len(), 1);
    }

    #[test]
    fn parses_session_stats_usage() {
        let stats = json!({
            "tokens": {
                "input": 50000,
                "output": 10000,
                "cacheRead": 40000,
                "cacheWrite": 5000,
                "total": 105000
            },
            "cost": 0.45,
            "contextUsage": {
                "tokens": 60000,
                "contextWindow": 200000,
                "percent": 30
            }
        });
        let usage = parse_session_stats_usage(&stats).expect("usage");
        assert_eq!(usage.context_used, Some(60000));
        assert_eq!(usage.context_size, Some(200000));
        assert_eq!(usage.cost_amount, Some(0.45));
        assert_eq!(usage.cost_currency.as_deref(), Some("USD"));
        let total = usage.total.expect("total");
        assert_eq!(total.total, 105000);
        assert_eq!(total.cached_input, 40000);
    }

    #[test]
    fn replays_messages_and_maps_extension_ui_dialog() {
        let (tx, rx) = async_channel::unbounded();
        let messages = vec![
            json!({
                "role": "user",
                "content": "hello pi"
            }),
            json!({
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "planning"},
                    {"type": "toolCall", "id": "call-1", "name": "read", "arguments": {"path": "Cargo.toml"}},
                    {"type": "text", "text": "done"}
                ]
            }),
            json!({
                "role": "toolResult",
                "toolCallId": "call-1",
                "toolName": "read",
                "content": [{"type": "text", "text": "[package]"}],
                "isError": false
            }),
        ];
        assert!(replay_messages(&messages, Path::new("D:/repo"), &tx).is_none());
        let mut count = 0;
        while rx.try_recv().is_ok() {
            count += 1;
        }
        assert_eq!(count, 5);

        let req_msg = json!({
            "id": "ext-1",
            "method": "confirm",
            "title": "Run dangerous command?",
            "message": "rm -rf dist"
        });
        let (method, question) =
            parse_extension_ui_question("confirm", &req_msg).expect("confirm question");
        assert_eq!(method, UiMethod::Confirm);
        assert_eq!(question.fields.len(), 1);
        let resp = build_extension_ui_response(
            &PendingUiRequest {
                pi_id: "ext-1".into(),
                method,
            },
            &Answer::Submit(vec![("confirmed".into(), AnswerValue::Text("yes".into()))]),
        );
        assert_eq!(resp["confirmed"], true);
        assert_eq!(resp["id"], "ext-1");
    }

    #[test]
    fn detects_extension_startup_failures_for_no_extensions_fallback() {
        assert!(should_retry_without_extensions(
            "Error: Failed to load extension \"pi-subagents\": Cannot find module '@earendil-works/pi-coding-agent'",
            "Pi 服务在响应 get_state 前已退出"
        ));
        assert!(should_retry_without_extensions(
            "added 122 packages in 18s",
            "等待 Pi get_state 响应超时"
        ));
        assert!(!should_retry_without_extensions("", "找不到目录"));
    }

    #[test]
    fn stream_deltas_share_message_id_until_message_end_and_match_replay() {
        let state = Arc::new(Mutex::new(RunState::default()));
        let (events_tx, events_rx) = async_channel::unbounded();
        let (internal_tx, _internal_rx) = mpsc::unbounded_channel();
        let cwd = Path::new("D:/repo");

        // 1. Timestamped deltas share one stable ID matching replay_messages.
        handle_event(
            &json!({
                "type": "message_update",
                "message": {"role": "assistant", "timestamp": 1700000001},
                "assistantMessageEvent": {"type": "text_delta", "contentIndex": 1, "delta": "**预"}
            }),
            cwd,
            &state,
            &events_tx,
            &internal_tx,
        );
        handle_event(
            &json!({
                "type": "message_update",
                "message": {"role": "assistant", "timestamp": 1700000001},
                "assistantMessageEvent": {"type": "text_delta", "contentIndex": 1, "delta": "研**"}
            }),
            cwd,
            &state,
            &events_tx,
            &internal_tx,
        );
        handle_event(
            &json!({
                "type": "message_end",
                "message": {"role": "assistant", "stopReason": "stop"}
            }),
            cwd,
            &state,
            &events_tx,
            &internal_tx,
        );

        let extract_id = |rx: &async_channel::Receiver<Event>| match rx.try_recv().unwrap() {
            Event::Update(u) => match *u {
                SessionUpdate::AgentMessageChunk(chunk) => {
                    chunk.message_id.map(|id| id.0.to_string())
                }
                _ => panic!("expected AgentMessageChunk"),
            },
            _ => panic!("expected Event::Update"),
        };
        let first_id = extract_id(&events_rx);
        let second_id = extract_id(&events_rx);
        assert_eq!(first_id.as_deref(), Some("pi-msg-1700000001-1"));
        assert_eq!(first_id, second_id);

        // Replay produces the exact same ID.
        let (replay_tx, replay_rx) = async_channel::unbounded();
        let replayed = vec![json!({
            "role": "assistant",
            "timestamp": 1700000001,
            "content": [
                {"type": "thinking", "thinking": "思考"},
                {"type": "text", "text": "**预研**"}
            ]
        })];
        replay_messages(&replayed, cwd, &replay_tx);
        let _ = replay_rx.try_recv().unwrap(); // thinking chunk
        assert_eq!(extract_id(&replay_rx), first_id);

        // 2. Fallback sequence IDs stay consistent within one message and rotate after message_end.
        handle_event(
            &json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "text_delta", "delta": "甲"}
            }),
            cwd,
            &state,
            &events_tx,
            &internal_tx,
        );
        handle_event(
            &json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "text_delta", "delta": "乙"}
            }),
            cwd,
            &state,
            &events_tx,
            &internal_tx,
        );
        handle_event(
            &json!({
                "type": "message_end",
                "message": {"role": "assistant", "stopReason": "stop"}
            }),
            cwd,
            &state,
            &events_tx,
            &internal_tx,
        );
        handle_event(
            &json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "text_delta", "delta": "丙"}
            }),
            cwd,
            &state,
            &events_tx,
            &internal_tx,
        );
        let a = extract_id(&events_rx);
        let b = extract_id(&events_rx);
        let c = extract_id(&events_rx);
        assert!(a.is_some());
        assert_eq!(a, b);
        assert_ne!(b, c);
    }

    #[test]
    fn handles_pi_compaction_events_and_replays_distinct_user_ids() {
        let state = Arc::new(Mutex::new(RunState::default()));
        let (events_tx, events_rx) = async_channel::unbounded();
        let (internal_tx, _internal_rx) = mpsc::unbounded_channel();
        let cwd = Path::new(".");

        handle_event(
            &json!({"type": "compaction_start", "reason": "manual"}),
            cwd,
            &state,
            &events_tx,
            &internal_tx,
        );
        handle_event(
            &json!({
                "type": "compaction_end",
                "reason": "manual",
                "result": {
                    "summary": "summary",
                    "tokensBefore": 120000,
                    "estimatedTokensAfter": 24000
                },
                "aborted": false
            }),
            cwd,
            &state,
            &events_tx,
            &internal_tx,
        );

        let mut saw_start = false;
        let mut saw_done = false;
        while let Ok(event) = events_rx.try_recv() {
            if let Event::Update(update) = event {
                match *update {
                    SessionUpdate::ToolCall(call) => {
                        assert_eq!(call.title, acp::compact_tool_title());
                        assert_eq!(call.status, ToolCallStatus::InProgress);
                        saw_start = true;
                    }
                    SessionUpdate::ToolCallUpdate(upd) => {
                        assert_eq!(upd.fields.status, Some(ToolCallStatus::Completed));
                        saw_done = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_start && saw_done);

        // Replay: consecutive user messages get distinct message_ids and compactionSummary emits status.
        let (replay_tx, replay_rx) = async_channel::unbounded();
        let messages = vec![
            json!({"role": "compactionSummary", "summary": "s", "tokensBefore": 90000}),
            json!({"role": "user", "content": "/compact"}),
            json!({"role": "user", "content": "继续任务"}),
        ];
        replay_messages(&messages, cwd, &replay_tx);

        let mut user_ids = Vec::new();
        let mut saw_compaction_summary = false;
        while let Ok(event) = replay_rx.try_recv() {
            if let Event::Update(update) = event {
                match *update {
                    SessionUpdate::UserMessageChunk(chunk) => {
                        user_ids.push(chunk.message_id.map(|id| id.0.to_string()));
                    }
                    SessionUpdate::AgentMessageChunk(chunk) => {
                        if let ContentBlock::Text(t) = chunk.content
                            && t.text.contains("90000")
                        {
                            saw_compaction_summary = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_compaction_summary);
        assert_eq!(user_ids.len(), 2);
        assert!(user_ids[0].is_some() && user_ids[1].is_some());
        assert_ne!(user_ids[0], user_ids[1]);
    }
}
