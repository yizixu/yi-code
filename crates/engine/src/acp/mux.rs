//! Shared JSON-RPC stdio multiplexer for ACP providers (`Antigravity`, `OpenCode`, `CodeBuddy`)
//! and `Codex` (`codex app-server --stdio`).
//!
//! Running one shared daemon process per `(data_dir, MuxKind)` keeps memory to a single runtime
//! instance per active provider and eliminates cold-start initialization latency when creating
//! or restoring sessions.

use crate::{
    agent::Agent,
    cli::{
        CLI_PATH, DATA_DIR, MANAGED_RUNTIME, SESSION_ID, WORKSPACE_ID,
        background::engine_worker,
        ipc::{self, ClientStream, Listener, ServerStream},
    },
    command,
    i18n::t,
    question::{self, Answer},
};
use agent_client_protocol::v1::schema::{
    CreateElicitationResponse, ElicitationAction, RequestPermissionOutcome,
    RequestPermissionResponse,
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    process::Child,
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

const MUX_FLAG: &str = "--provider-mux";
const LEGACY_AGY_MUX_FLAG: &str = "--antigravity-mux";
const SKIP_PERMISSIONS_ARG: &str = "skip-permissions";
const SHUTDOWN_METHOD: &str = "_yi_code/shutdown";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(3);
const STANDALONE_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const SECONDARY_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const UNCLOSED_RECYCLE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const UNCLOSED_RECYCLE_SESSION_THRESHOLD: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MuxKind {
    Antigravity { skip_permissions: bool },
    OpenCode,
    CodeBuddy,
    Codex,
}

impl MuxKind {
    fn slug(self) -> &'static str {
        match self {
            Self::Antigravity {
                skip_permissions: false,
            } => "agy-std",
            Self::Antigravity {
                skip_permissions: true,
            } => "agy-full",
            Self::OpenCode => "opencode",
            Self::CodeBuddy => "codebuddy",
            Self::Codex => "codex",
        }
    }

    fn from_slug(slug: &str) -> Option<Self> {
        match slug {
            "agy-std" => Some(Self::Antigravity {
                skip_permissions: false,
            }),
            "agy-full" => Some(Self::Antigravity {
                skip_permissions: true,
            }),
            "opencode" => Some(Self::OpenCode),
            "codebuddy" => Some(Self::CodeBuddy),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }

    fn lock_name(self) -> &'static str {
        match self {
            Self::Antigravity {
                skip_permissions: false,
            } => "agy-mux.lock",
            Self::Antigravity {
                skip_permissions: true,
            } => "agy-mux-full.lock",
            Self::OpenCode => "opencode-mux.lock",
            Self::CodeBuddy => "codebuddy-mux.lock",
            Self::Codex => "codex-mux.lock",
        }
    }

    fn pipe_prefix(self) -> &'static str {
        match self {
            Self::Antigravity {
                skip_permissions: false,
            } => "agy-mux-std",
            Self::Antigravity {
                skip_permissions: true,
            } => "agy-mux-full",
            Self::OpenCode => "opencode-mux",
            Self::CodeBuddy => "codebuddy-mux",
            Self::Codex => "codex-mux",
        }
    }

    pub fn for_agent(agent: Agent) -> &'static [Self] {
        match agent {
            Agent::AntigravityChat => &[
                Self::Antigravity {
                    skip_permissions: false,
                },
                Self::Antigravity {
                    skip_permissions: true,
                },
            ],
            Agent::OpenCodeChat => &[Self::OpenCode],
            Agent::CodeBuddyChat => &[Self::CodeBuddy],
            Agent::CodexChat => &[Self::Codex],
            Agent::PiChat => &[],
        }
    }

    const ALL: [Self; 5] = [
        Self::Antigravity {
            skip_permissions: false,
        },
        Self::Antigravity {
            skip_permissions: true,
        },
        Self::OpenCode,
        Self::CodeBuddy,
        Self::Codex,
    ];

    fn display_name(self) -> &'static str {
        match self {
            Self::Antigravity { .. } => "Antigravity ACP",
            Self::OpenCode => "OpenCode ACP",
            Self::CodeBuddy => "CodeBuddy ACP",
            Self::Codex => "Codex",
        }
    }

    /// Returns `(method, id_param_key)` used to unload a disconnected session from memory
    /// without deleting persisted history on disk.
    ///
    /// Note: OpenCode's `session/close` deletes the session from disk, and CodeBuddy does not
    /// implement `session/close`, so neither sends a close RPC on disconnect.
    fn unload_rpc(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Antigravity { .. } => Some(("session/close", "sessionId")),
            Self::Codex => Some(("thread/unsubscribe", "threadId")),
            Self::OpenCode | Self::CodeBuddy => None,
        }
    }
}

pub fn is_mux_worker() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == MUX_FLAG || arg == LEGACY_AGY_MUX_FLAG)
}

pub fn mux_args() -> Option<(PathBuf, MuxKind)> {
    let mut args = std::env::args_os().skip(1);
    let flag = args.next()?;
    if flag == MUX_FLAG {
        let dir = PathBuf::from(args.next()?);
        let slug = args.next()?;
        let kind = MuxKind::from_slug(slug.to_str()?)?;
        Some((dir, kind))
    } else if flag == LEGACY_AGY_MUX_FLAG {
        let dir = PathBuf::from(args.next()?);
        let skip_permissions = args.next().is_some_and(|arg| arg == SKIP_PERMISSIONS_ARG);
        Some((dir, MuxKind::Antigravity { skip_permissions }))
    } else {
        None
    }
}

fn lock_file(dir: &Path, name: &str) -> Result<File> {
    Ok(File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))?)
}

fn try_acquire(file: &File) -> Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

fn is_file_locked(dir: &Path, name: &str) -> bool {
    let path = dir.join(name);
    if !path.is_file() {
        return false;
    }
    let Ok(file) = File::options().read(true).write(true).open(path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(fs::TryLockError::WouldBlock) => true,
        Err(fs::TryLockError::Error(_)) => false,
    }
}

fn is_workbench_running(dir: &Path) -> bool {
    is_file_locked(dir, "window.lock") || is_file_locked(dir, "controller.lock")
}

fn pipe_path(dir: &Path, kind: MuxKind) -> Result<String> {
    fs::create_dir_all(dir)?;
    let canonical = dir.canonicalize().context(t(
        "Failed to resolve application data directory",
        "无法解析应用数据目录",
    ))?;
    let digest = Sha256::digest(canonical.to_string_lossy().to_lowercase().as_bytes());
    let hex = format!("{digest:x}");
    Ok(ipc::endpoint(&format!(
        "{}-{}",
        kind.pipe_prefix(),
        &hex[..24]
    )))
}

pub async fn connect(
    data_dir: &Path,
    cli_executable: Option<&Path>,
    skip_permissions: bool,
) -> Result<ClientStream> {
    connect_kind(
        data_dir,
        cli_executable,
        MuxKind::Antigravity { skip_permissions },
    )
    .await
}

pub async fn connect_kind(
    data_dir: &Path,
    cli_executable: Option<&Path>,
    kind: MuxKind,
) -> Result<ClientStream> {
    let pipe = pipe_path(data_dir, kind)?;
    let label = kind.display_name();
    timeout(CONNECT_TIMEOUT, async {
        let mut child: Option<std::process::Child> = None;
        loop {
            match ipc::connect(&pipe).await {
                Ok(stream) => {
                    #[cfg(target_os = "macos")]
                    if let Some(child) = child {
                        command::reap_worker(child);
                    }
                    return Ok(stream);
                }
                Err(error) if error.raw_os_error() == Some(231) => {
                    sleep(Duration::from_millis(20)).await;
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    let need_spawn = match &mut child {
                        None => true,
                        Some(proc) => proc.try_wait()?.is_some(),
                    };
                    if need_spawn {
                        let executable = engine_worker()?;
                        let mut cmd = command::worker_command(&executable);
                        cmd.arg(MUX_FLAG).arg(data_dir).arg(kind.slug());
                        cmd.current_dir(data_dir)
                            .env(DATA_DIR, data_dir)
                            .env(MANAGED_RUNTIME, "1")
                            .env_remove(SESSION_ID)
                            .env_remove(WORKSPACE_ID)
                            .env_remove(crate::cli::SKILLS_ENV)
                            .env_remove(crate::cli::TOOLS_ENV)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null());
                        if let Some(cli) = cli_executable {
                            cmd.env(CLI_PATH, cli);
                        } else if let Some(cli) = std::env::var_os(CLI_PATH) {
                            cmd.env(CLI_PATH, cli);
                        }
                        child = Some(cmd.spawn().with_context(|| {
                            crate::tf!(
                                "Failed to start shared {label} service",
                                "无法启动 {label} 共享服务进程"
                            )
                        })?);
                    }
                    sleep(Duration::from_millis(25)).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
    })
    .await
    .with_context(|| {
        crate::tf!(
            "Timed out connecting to shared {label} service",
            "连接 {label} 共享服务超时"
        )
    })?
}

pub fn shutdown_kinds(data_dir: &Path, kinds: &[MuxKind]) {
    if !data_dir.is_dir() || kinds.is_empty() {
        return;
    }
    let active: Vec<MuxKind> = kinds
        .iter()
        .copied()
        .filter(|kind| is_file_locked(data_dir, kind.lock_name()))
        .collect();
    if active.is_empty() {
        return;
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    rt.block_on(async {
        for kind in active {
            if let Ok(pipe) = pipe_path(data_dir, kind)
                && let Ok(Ok(mut stream)) =
                    timeout(Duration::from_millis(500), ipc::connect(&pipe)).await
            {
                let req = format!(
                    "{}\n",
                    json!({"jsonrpc": "2.0", "id": 1, "method": SHUTDOWN_METHOD})
                );
                if stream.write_all(req.as_bytes()).await.is_ok() && stream.flush().await.is_ok() {
                    let mut reader = BufReader::new(stream);
                    let mut line = Vec::new();
                    let _ =
                        timeout(Duration::from_secs(3), reader.read_until(b'\n', &mut line)).await;
                }
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while is_file_locked(data_dir, kind.lock_name()) && Instant::now() < deadline {
                sleep(Duration::from_millis(15)).await;
            }
        }
    });
}

/// Synchronously shuts down any running Antigravity multiplexer daemons for `data_dir`.
pub fn shutdown(data_dir: &Path) {
    shutdown_agent(data_dir, Agent::AntigravityChat);
}

/// Synchronously shuts down any running multiplexer daemons for `agent` in `data_dir`.
pub fn shutdown_agent(data_dir: &Path, agent: Agent) {
    shutdown_kinds(data_dir, MuxKind::for_agent(agent));
}

/// Synchronously shuts down all running provider multiplexer daemons for `data_dir`.
pub fn shutdown_all(data_dir: &Path) {
    shutdown_kinds(data_dir, &MuxKind::ALL);
}

pub fn shutdown_agent_async(data_dir: PathBuf, agent: Agent) {
    if MuxKind::for_agent(agent).is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("provider-mux-shutdown".into())
        .spawn(move || shutdown_agent(&data_dir, agent));
}

pub fn run(data_dir: PathBuf, kind: MuxKind) -> Result<()> {
    fs::create_dir_all(&data_dir)?;
    let lock = lock_file(&data_dir, kind.lock_name())?;
    if !try_acquire(&lock)? {
        return Ok(());
    }
    let pipe = pipe_path(&data_dir, kind)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(run_daemon(data_dir, kind, &pipe));
    drop(lock);
    result
}

struct SpawnedBackend {
    child: Child,
    _job: command::Job,
    stdin: mpsc::UnboundedSender<String>,
    stdin_writer: JoinHandle<()>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_handle: Option<JoinHandle<()>>,
}

async fn spawn_backend_process(
    data_dir: PathBuf,
    kind: MuxKind,
    events_tx: mpsc::UnboundedSender<MuxEvent>,
) -> Result<SpawnedBackend> {
    #[cfg(feature = "acp-smoke")]
    if !matches!(kind, MuxKind::Codex) {
        let _ = (data_dir, events_tx);
        anyhow::bail!("ACP mux is disabled in acp-smoke builds");
    }

    #[cfg(not(feature = "acp-smoke"))]
    let (mut cmd, official_guard) = match kind {
        MuxKind::Antigravity { skip_permissions } => {
            let official = tokio::task::spawn_blocking(crate::antigravity::installed)
                .await
                .context(t(
                    "Failed to verify Antigravity CLI",
                    "校验 Antigravity CLI 失败",
                ))??;
            let mut c = command::command(&official.path);
            c.arg("acp");
            if skip_permissions {
                c.arg("--dangerously-skip-permissions");
            }
            (c, Some(official))
        }
        MuxKind::OpenCode => {
            let mut c = tokio::task::spawn_blocking(command::opencode_command)
                .await
                .context(t("Failed to locate OpenCode CLI", "定位 OpenCode CLI 失败"))??;
            c.arg("acp");
            let flags =
                super::merge_opencode_todo_flag(std::env::var("OPENCODE_FLAGS").ok().as_deref());
            c.env("OPENCODE_FLAGS", flags);
            (c, None)
        }
        MuxKind::CodeBuddy => {
            let mut c = tokio::task::spawn_blocking(command::codebuddy_command)
                .await
                .context(t(
                    "Failed to locate CodeBuddy CLI",
                    "定位 CodeBuddy CLI 失败",
                ))??;
            c.arg("--acp");
            (c, None)
        }
        MuxKind::Codex => {
            let mut c = tokio::task::spawn_blocking(command::codex_command)
                .await
                .context(t("Failed to locate Codex CLI", "定位 Codex CLI 失败"))??;
            c.args([
                "--enable",
                "default_mode_request_user_input",
                "app-server",
                "--stdio",
            ]);
            (c, None)
        }
    };

    #[cfg(feature = "acp-smoke")]
    let mut cmd = {
        let mut c = tokio::task::spawn_blocking(command::codex_command)
            .await
            .context(t("Failed to locate Codex CLI", "定位 Codex CLI 失败"))??;
        c.args([
            "--enable",
            "default_mode_request_user_input",
            "app-server",
            "--stdio",
        ]);
        c
    };

    cmd.env(DATA_DIR, &data_dir)
        .env(MANAGED_RUNTIME, "1")
        .env_remove(SESSION_ID)
        .env_remove(WORKSPACE_ID)
        .env_remove(crate::cli::SKILLS_ENV)
        .env_remove(crate::cli::TOOLS_ENV);
    if let Some(cli) = std::env::var_os(CLI_PATH) {
        cmd.env(CLI_PATH, cli);
    }

    let label = kind.display_name();
    let job = command::process_job().context(t(
        "Failed to create runtime process job",
        "无法创建运行时进程作业",
    ))?;
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = tokio::process::Command::from(cmd)
        .current_dir(&data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| crate::tf!("Failed to start {label}", "无法启动 {label}"))?;
    #[cfg(not(feature = "acp-smoke"))]
    drop(official_guard);
    command::assign_child_job(&job, &child).context(t(
        "Failed to bind runtime process to mux lifecycle",
        "无法将运行时进程绑定到共享服务生命周期",
    ))?;

    let child_stdin = child
        .stdin
        .take()
        .context(t("Runtime is missing standard input", "运行时缺少标准输入"))?;
    let child_stdout = child.stdout.take().context(t(
        "Runtime is missing standard output",
        "运行时缺少标准输出",
    ))?;
    let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let stderr_handle = child.stderr.take().map(|stderr| {
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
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

    let stdin_writer = spawn_line_writer(child_stdin);
    spawn_agent_reader(child_stdout, events_tx);

    Ok(SpawnedBackend {
        child,
        _job: job,
        stdin: stdin_writer.0,
        stdin_writer: stdin_writer.1,
        stderr_tail,
        stderr_handle,
    })
}

fn spawn_line_writer<W>(mut writer: W) -> (mpsc::UnboundedSender<String>, JoinHandle<()>)
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let handle = tokio::spawn(async move {
        while let Some(mut line) = rx.recv().await {
            if !line.ends_with('\n') {
                line.push('\n');
            }
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
    (tx, handle)
}

fn spawn_agent_reader<R>(reader: R, events_tx: mpsc::UnboundedSender<MuxEvent>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => {
                    let _ = events_tx.send(MuxEvent::AgentClosed);
                    break;
                }
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    let trimmed = line.trim();
                    if !trimmed.is_empty()
                        && events_tx
                            .send(MuxEvent::AgentLine(trimmed.to_owned()))
                            .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
}

fn spawn_client_io<S>(
    client_id: u64,
    stream: S,
    events_tx: mpsc::UnboundedSender<MuxEvent>,
) -> (mpsc::UnboundedSender<String>, JoinHandle<()>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read_half, write_half) = tokio::io::split(stream);
    let (out_tx, writer_handle) = spawn_line_writer(write_half);
    tokio::spawn(async move {
        let mut reader = BufReader::new(read_half);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    let trimmed = line.trim();
                    if !trimmed.is_empty()
                        && events_tx
                            .send(MuxEvent::ClientLine(client_id, trimmed.to_owned()))
                            .is_err()
                    {
                        return;
                    }
                }
            }
        }
        let _ = events_tx.send(MuxEvent::ClientDisconnected(client_id));
    });
    (out_tx, writer_handle)
}

enum MuxEvent {
    BackendReady(Box<SpawnedBackend>),
    BackendFailed(String),
    ClientConnected(ServerStream),
    ClientLine(u64, String),
    ClientDisconnected(u64),
    AgentLine(String),
    AgentClosed,
}

enum InitState {
    Uninitialized,
    Pending { waiters: Vec<(u64, Value)> },
    Ready(Value),
}

enum ClientReqKind {
    Initialize,
    NewSession,
    AcpPrompt(String),
    CodexTurnStart(String),
    InternalCleanup,
    Other,
}

struct PendingClientReq {
    client_id: u64,
    client_req_id: Value,
    kind: ClientReqKind,
}

struct PendingAgentReq {
    orig_id: Value,
    method: String,
    session_id: Option<String>,
}

fn extract_session_id(kind: MuxKind, params: &Value) -> Option<&str> {
    if matches!(kind, MuxKind::Codex) {
        return params
            .get("threadId")
            .or_else(|| params.get("conversationId"))
            .and_then(Value::as_str);
    }
    params
        .get("sessionId")
        .and_then(Value::as_str)
        .or_else(|| {
            params
                .get("scope")
                .and_then(|s| s.get("sessionId"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            params
                .get("mode")
                .and_then(|m| m.get("scope"))
                .and_then(|s| s.get("sessionId"))
                .and_then(Value::as_str)
        })
}

fn extract_created_session_id(kind: MuxKind, msg: &Value) -> Option<String> {
    let result = msg.get("result")?;
    if matches!(kind, MuxKind::Codex) {
        result
            .get("thread")
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    } else {
        result
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }
}

fn cancel_agent_request_payload(orig_id: &Value, method: &str) -> String {
    match method {
        "session/request_permission" => json!({
            "jsonrpc": "2.0",
            "id": orig_id,
            "result": RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled),
        })
        .to_string(),
        "elicitation/create" => json!({
            "jsonrpc": "2.0",
            "id": orig_id,
            "result": CreateElicitationResponse::new(ElicitationAction::Cancel),
        })
        .to_string(),
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => json!({
            "jsonrpc": "2.0",
            "id": orig_id,
            "result": { "decision": "decline" },
        })
        .to_string(),
        "item/tool/requestUserInput" => json!({
            "jsonrpc": "2.0",
            "id": orig_id,
            "result": question::codex_user_input_response(&Answer::Cancel),
        })
        .to_string(),
        "mcpServer/elicitation/request" => json!({
            "jsonrpc": "2.0",
            "id": orig_id,
            "result": question::codex_mcp_response(&Answer::Cancel),
        })
        .to_string(),
        _ => json!({
            "jsonrpc": "2.0",
            "id": orig_id,
            "error": { "code": -32800, "message": "Client disconnected" },
        })
        .to_string(),
    }
}

struct Router {
    kind: MuxKind,
    next_mux_id: u64,
    init_state: InitState,
    clients: HashMap<u64, mpsc::UnboundedSender<String>>,
    client_writers: HashMap<u64, JoinHandle<()>>,
    sessions: HashMap<String, u64>,
    subagent_parents: HashMap<String, String>,
    active_acp_prompts: HashMap<String, usize>,
    active_codex_turns: HashMap<String, String>,
    pending_client_reqs: HashMap<u64, PendingClientReq>,
    pending_agent_reqs: HashMap<(u64, String), PendingAgentReq>,
    retired_unclosed_sessions: usize,
}

enum ControlFlow {
    Continue,
    Exit,
    ShutdownAck {
        client_id: u64,
        req_id: Option<Value>,
    },
}

impl Router {
    fn new(kind: MuxKind) -> Self {
        Self {
            kind,
            next_mux_id: 1,
            init_state: InitState::Uninitialized,
            clients: HashMap::new(),
            client_writers: HashMap::new(),
            sessions: HashMap::new(),
            subagent_parents: HashMap::new(),
            active_acp_prompts: HashMap::new(),
            active_codex_turns: HashMap::new(),
            pending_client_reqs: HashMap::new(),
            pending_agent_reqs: HashMap::new(),
            retired_unclosed_sessions: 0,
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_mux_id;
        self.next_mux_id += 1;
        id
    }

    fn send_to_client(&self, client_id: u64, payload: &Value) {
        if let Some(tx) = self.clients.get(&client_id) {
            let _ = tx.send(payload.to_string());
        }
    }

    fn send_internal_request(
        &mut self,
        method: &str,
        params: Value,
        agent_stdin: &mpsc::UnboundedSender<String>,
    ) {
        let id = self.alloc_id();
        self.pending_client_reqs.insert(
            id,
            PendingClientReq {
                client_id: 0,
                client_req_id: Value::Null,
                kind: ClientReqKind::InternalCleanup,
            },
        );
        let _ = agent_stdin.send(
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            })
            .to_string(),
        );
    }

    fn cancel_agent_reqs_for_client(
        &mut self,
        client_id: u64,
        only_session: Option<&str>,
        agent_stdin: &mpsc::UnboundedSender<String>,
    ) {
        let keys: Vec<(u64, String)> = self
            .pending_agent_reqs
            .iter()
            .filter(|((cid, _), req)| {
                *cid == client_id
                    && only_session.is_none_or(|sid| {
                        req.session_id.as_deref() == Some(sid)
                            || req
                                .session_id
                                .as_deref()
                                .and_then(|sub| self.subagent_parents.get(sub))
                                .is_some_and(|parent| parent == sid)
                    })
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            if let Some(pending) = self.pending_agent_reqs.remove(&key) {
                let _ = agent_stdin.send(cancel_agent_request_payload(
                    &pending.orig_id,
                    &pending.method,
                ));
            }
        }
    }

    fn interrupt_and_unload_session(
        &mut self,
        sid: &str,
        agent_stdin: &mpsc::UnboundedSender<String>,
    ) {
        self.subagent_parents.retain(|_, parent| parent != sid);
        if matches!(self.kind, MuxKind::Codex) {
            if let Some(turn_id) = self.active_codex_turns.remove(sid) {
                self.send_internal_request(
                    "turn/interrupt",
                    json!({ "threadId": sid, "turnId": turn_id }),
                    agent_stdin,
                );
            }
        } else if self.active_acp_prompts.remove(sid).unwrap_or(0) > 0 {
            let _ = agent_stdin.send(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/cancel",
                    "params": { "sessionId": sid },
                })
                .to_string(),
            );
        }

        if let Some((method, key)) = self.kind.unload_rpc() {
            self.send_internal_request(method, json!({ key: sid }), agent_stdin);
        } else {
            self.retired_unclosed_sessions = self.retired_unclosed_sessions.saturating_add(1);
        }
    }

    fn record_codex_subagents(&mut self, method: &str, params: &Value) {
        if !matches!(self.kind, MuxKind::Codex) {
            return;
        }
        if method == "thread/started"
            && let Some(thread) = params.get("thread")
            && let Some(sub_id) = thread.get("id").and_then(Value::as_str)
            && let Some(parent_id) = thread
                .get("parentThreadId")
                .and_then(Value::as_str)
                .or_else(|| {
                    thread
                        .get("source")
                        .and_then(|s| s.get("subAgent"))
                        .and_then(|s| s.get("parentThreadId"))
                        .and_then(Value::as_str)
                })
        {
            self.subagent_parents
                .insert(sub_id.to_owned(), parent_id.to_owned());
            return;
        }
        if !matches!(method, "item/started" | "item/completed") {
            return;
        }
        let Some(parent_tid) = params.get("threadId").and_then(Value::as_str) else {
            return;
        };
        let Some(item) = params.get("item") else {
            return;
        };
        if let Some(states) = item.get("agentsStates").and_then(Value::as_object) {
            for child_tid in states.keys() {
                if !child_tid.is_empty() {
                    self.subagent_parents
                        .insert(child_tid.clone(), parent_tid.to_owned());
                }
            }
        }
        if let Some(child_tid) = item.get("agentThreadId").and_then(Value::as_str)
            && !child_tid.is_empty()
        {
            self.subagent_parents
                .insert(child_tid.to_owned(), parent_tid.to_owned());
        }
        if let Some(receivers) = item.get("receiverThreadIds").and_then(Value::as_array) {
            for r in receivers.iter().filter_map(Value::as_str) {
                if !r.is_empty() {
                    self.subagent_parents
                        .insert(r.to_owned(), parent_tid.to_owned());
                }
            }
        }
    }

    fn resolve_target_client(&self, sid: &str, allow_subagent_fallback: bool) -> Option<u64> {
        self.sessions
            .get(sid)
            .copied()
            .or_else(|| {
                allow_subagent_fallback
                    .then(|| {
                        self.subagent_parents
                            .get(sid)
                            .and_then(|parent| self.sessions.get(parent).copied())
                    })
                    .flatten()
            })
            .filter(|cid| self.clients.contains_key(cid))
    }

    fn handle_client_line(
        &mut self,
        client_id: u64,
        line: &str,
        agent_stdin: &mpsc::UnboundedSender<String>,
    ) -> ControlFlow {
        let Ok(mut msg) = serde_json::from_str::<Value>(line) else {
            return ControlFlow::Continue;
        };
        let method = msg.get("method").and_then(Value::as_str).map(str::to_owned);
        let req_id = msg.get("id").cloned();

        if method.as_deref() == Some(SHUTDOWN_METHOD) {
            return ControlFlow::ShutdownAck { client_id, req_id };
        }

        match (method, req_id) {
            (Some(method), Some(req_id)) => {
                if method == "initialize" {
                    match &mut self.init_state {
                        InitState::Ready(result) => {
                            let reply = json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": result,
                            });
                            self.send_to_client(client_id, &reply);
                        }
                        InitState::Pending { waiters } => {
                            waiters.push((client_id, req_id));
                        }
                        InitState::Uninitialized => {
                            let mux_id = self.alloc_id();
                            self.init_state = InitState::Pending {
                                waiters: vec![(client_id, req_id)],
                            };
                            self.pending_client_reqs.insert(
                                mux_id,
                                PendingClientReq {
                                    client_id,
                                    client_req_id: Value::Null,
                                    kind: ClientReqKind::Initialize,
                                },
                            );
                            msg["id"] = json!(mux_id);
                            let _ = agent_stdin.send(msg.to_string());
                        }
                    }
                    return ControlFlow::Continue;
                }

                let params_sid = msg
                    .get("params")
                    .and_then(|p| extract_session_id(self.kind, p))
                    .map(str::to_owned);

                let is_load_or_resume = match self.kind {
                    MuxKind::Codex => method == "thread/resume",
                    _ => matches!(method.as_str(), "session/load" | "session/resume"),
                };
                let is_explicit_close = match self.kind {
                    MuxKind::Codex => matches!(
                        method.as_str(),
                        "thread/unsubscribe" | "thread/delete" | "thread/archive"
                    ),
                    _ => method == "session/close",
                };

                if is_load_or_resume && let Some(ref sid) = params_sid {
                    if let Some(prev) = self.sessions.insert(sid.clone(), client_id)
                        && prev != client_id
                    {
                        self.cancel_agent_reqs_for_client(prev, Some(sid), agent_stdin);
                        self.interrupt_and_unload_session(sid, agent_stdin);
                    }
                } else if is_explicit_close {
                    if let Some(ref sid) = params_sid
                        && self.sessions.get(sid) == Some(&client_id)
                    {
                        self.sessions.remove(sid);
                        self.active_acp_prompts.remove(sid);
                        self.active_codex_turns.remove(sid);
                        self.subagent_parents.retain(|_, parent| parent != sid);
                    }
                } else if let Some(ref sid) = params_sid {
                    self.sessions.entry(sid.clone()).or_insert(client_id);
                }

                let kind = match (self.kind, method.as_str()) {
                    (MuxKind::Codex, "thread/start") => ClientReqKind::NewSession,
                    (MuxKind::Codex, "turn/start" | "review/start") => {
                        if let Some(sid) = params_sid {
                            ClientReqKind::CodexTurnStart(sid)
                        } else {
                            ClientReqKind::Other
                        }
                    }
                    (_, "session/new") => ClientReqKind::NewSession,
                    (_, "session/prompt") => {
                        if let Some(sid) = params_sid {
                            *self.active_acp_prompts.entry(sid.clone()).or_insert(0) += 1;
                            ClientReqKind::AcpPrompt(sid)
                        } else {
                            ClientReqKind::Other
                        }
                    }
                    _ => ClientReqKind::Other,
                };

                let mux_id = self.alloc_id();
                self.pending_client_reqs.insert(
                    mux_id,
                    PendingClientReq {
                        client_id,
                        client_req_id: req_id,
                        kind,
                    },
                );
                msg["id"] = json!(mux_id);
                let _ = agent_stdin.send(msg.to_string());
            }
            (Some(method), None) => {
                // Codex `initialized` handshake notification is sent once by the mux itself
                // when `initialize` succeeds; absorb duplicate per-client notifications.
                if matches!(self.kind, MuxKind::Codex) && method == "initialized" {
                    return ControlFlow::Continue;
                }
                let _ = agent_stdin.send(msg.to_string());
            }
            (None, Some(resp_id)) => {
                let key = (client_id, resp_id.to_string());
                if let Some(pending) = self.pending_agent_reqs.remove(&key) {
                    msg["id"] = pending.orig_id;
                    let _ = agent_stdin.send(msg.to_string());
                }
            }
            (None, None) => {}
        }
        ControlFlow::Continue
    }

    fn handle_agent_line(
        &mut self,
        line: &str,
        agent_stdin: &mpsc::UnboundedSender<String>,
    ) -> ControlFlow {
        let Ok(mut msg) = serde_json::from_str::<Value>(line) else {
            return ControlFlow::Continue;
        };
        let method = msg.get("method").and_then(Value::as_str).map(str::to_owned);
        let id = msg.get("id").cloned();

        match (method, id) {
            (None, Some(resp_id)) => {
                let Some(mux_id) = resp_id.as_u64() else {
                    return ControlFlow::Continue;
                };
                let Some(pending) = self.pending_client_reqs.remove(&mux_id) else {
                    return ControlFlow::Continue;
                };
                match pending.kind {
                    ClientReqKind::InternalCleanup => {}
                    ClientReqKind::Initialize => {
                        let waiters =
                            match std::mem::replace(&mut self.init_state, InitState::Uninitialized)
                            {
                                InitState::Pending { waiters } => waiters,
                                _ => Vec::new(),
                            };
                        if let Some(result) = msg.get("result").cloned() {
                            if matches!(self.kind, MuxKind::Codex) {
                                let _ = agent_stdin.send(
                                    json!({ "jsonrpc": "2.0", "method": "initialized" })
                                        .to_string(),
                                );
                            }
                            self.init_state = InitState::Ready(result.clone());
                            for (cid, req_id) in waiters {
                                let reply = json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": result,
                                });
                                self.send_to_client(cid, &reply);
                            }
                        } else {
                            let err_val = msg.get("error").cloned().unwrap_or_else(
                                || json!({"code": -32603, "message": "Runtime initialize failed"}),
                            );
                            for (cid, req_id) in waiters {
                                let reply = json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "error": err_val,
                                });
                                self.send_to_client(cid, &reply);
                            }
                            return ControlFlow::Exit;
                        }
                    }
                    ClientReqKind::NewSession => {
                        let created_sid = extract_created_session_id(self.kind, &msg);
                        if self.clients.contains_key(&pending.client_id) {
                            if let Some(sid) = created_sid {
                                self.sessions.insert(sid, pending.client_id);
                            }
                            msg["id"] = pending.client_req_id;
                            self.send_to_client(pending.client_id, &msg);
                        } else if let Some(sid) = created_sid {
                            self.interrupt_and_unload_session(&sid, agent_stdin);
                        }
                    }
                    ClientReqKind::AcpPrompt(sid) => {
                        if let Some(count) = self.active_acp_prompts.get_mut(&sid) {
                            *count = count.saturating_sub(1);
                            if *count == 0 {
                                self.active_acp_prompts.remove(&sid);
                            }
                        }
                        if self.clients.contains_key(&pending.client_id) {
                            msg["id"] = pending.client_req_id;
                            self.send_to_client(pending.client_id, &msg);
                        }
                    }
                    ClientReqKind::CodexTurnStart(sid) => {
                        let turn_id = msg
                            .get("result")
                            .and_then(|r| r.get("turn"))
                            .and_then(|t| t.get("id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        if self.clients.contains_key(&pending.client_id) {
                            if let Some(tid) = turn_id {
                                self.active_codex_turns.insert(sid, tid);
                            }
                            msg["id"] = pending.client_req_id;
                            self.send_to_client(pending.client_id, &msg);
                        } else if let Some(tid) = turn_id {
                            self.send_internal_request(
                                "turn/interrupt",
                                json!({ "threadId": sid, "turnId": tid }),
                                agent_stdin,
                            );
                        }
                    }
                    ClientReqKind::Other => {
                        if self.clients.contains_key(&pending.client_id) {
                            msg["id"] = pending.client_req_id;
                            self.send_to_client(pending.client_id, &msg);
                        }
                    }
                }
            }
            (Some(method), None) => {
                let Some(params) = msg.get("params") else {
                    return ControlFlow::Continue;
                };
                self.record_codex_subagents(&method, params);

                if matches!(self.kind, MuxKind::Codex) {
                    if let Some(sid) = extract_session_id(self.kind, params) {
                        match method.as_str() {
                            "turn/started" => {
                                if let Some(tid) = params
                                    .get("turn")
                                    .and_then(|t| t.get("id"))
                                    .and_then(Value::as_str)
                                {
                                    self.active_codex_turns
                                        .insert(sid.to_owned(), tid.to_owned());
                                }
                            }
                            "turn/completed" => {
                                self.active_codex_turns.remove(sid);
                            }
                            "error" | "turn/error" | "codex/event/error" => {
                                let will_retry = params
                                    .get("willRetry")
                                    .or_else(|| params.get("will_retry"))
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                if !will_retry {
                                    self.active_codex_turns.remove(sid);
                                }
                            }
                            _ => {}
                        }
                    }
                    if method == "serverRequest/resolved" {
                        let req_id_key = params.get("requestId").map(ToString::to_string);
                        let target = extract_session_id(self.kind, params)
                            .and_then(|sid| self.resolve_target_client(sid, true))
                            .or_else(|| {
                                let key = req_id_key.as_deref()?;
                                self.pending_agent_reqs
                                    .keys()
                                    .find(|(_, k)| k == key)
                                    .map(|(cid, _)| *cid)
                            });
                        if let Some(cid) = target {
                            if let Some(key) = req_id_key {
                                self.pending_agent_reqs.remove(&(cid, key));
                            }
                            self.send_to_client(cid, &msg);
                        }
                        return ControlFlow::Continue;
                    }
                }

                if let Some(sid) = extract_session_id(self.kind, params)
                    && let Some(cid) = self.resolve_target_client(sid, false)
                {
                    self.send_to_client(cid, &msg);
                }
            }
            (Some(method), Some(orig_id)) => {
                let sid = msg
                    .get("params")
                    .and_then(|p| extract_session_id(self.kind, p))
                    .map(str::to_owned);
                let allow_subagent = matches!(self.kind, MuxKind::Codex)
                    && matches!(
                        method.as_str(),
                        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval"
                    );
                let target_cid = sid
                    .as_deref()
                    .and_then(|s| self.resolve_target_client(s, allow_subagent));
                if let Some(cid) = target_cid {
                    let key = (cid, orig_id.to_string());
                    self.pending_agent_reqs.insert(
                        key,
                        PendingAgentReq {
                            orig_id,
                            method,
                            session_id: sid,
                        },
                    );
                    self.send_to_client(cid, &msg);
                } else {
                    let _ = agent_stdin.send(cancel_agent_request_payload(&orig_id, &method));
                }
            }
            (None, None) => {}
        }
        ControlFlow::Continue
    }

    fn handle_client_disconnected(
        &mut self,
        client_id: u64,
        agent_stdin: Option<&mpsc::UnboundedSender<String>>,
    ) {
        self.clients.remove(&client_id);
        self.client_writers.remove(&client_id);
        if let InitState::Pending { waiters } = &mut self.init_state {
            waiters.retain(|(cid, _)| *cid != client_id);
        }
        let Some(agent_stdin) = agent_stdin else {
            return;
        };
        self.cancel_agent_reqs_for_client(client_id, None, agent_stdin);

        let owned: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, owner)| **owner == client_id)
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in owned {
            self.sessions.remove(&sid);
            self.interrupt_and_unload_session(&sid, agent_stdin);
        }
    }

    fn fail_all_pending(&mut self, message: &str) {
        let error_obj = json!({
            "code": -32603,
            "message": message,
        });
        if let InitState::Pending { waiters } =
            std::mem::replace(&mut self.init_state, InitState::Uninitialized)
        {
            for (cid, req_id) in waiters {
                self.send_to_client(
                    cid,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": error_obj,
                    }),
                );
            }
        }
        let pending = std::mem::take(&mut self.pending_client_reqs);
        for (_, req) in pending {
            if matches!(
                req.kind,
                ClientReqKind::InternalCleanup | ClientReqKind::Initialize
            ) {
                continue;
            }
            self.send_to_client(
                req.client_id,
                &json!({
                    "jsonrpc": "2.0",
                    "id": req.client_req_id,
                    "error": error_obj,
                }),
            );
        }
    }

    async fn flush_and_close_clients(&mut self) {
        self.clients.clear();
        let writers = std::mem::take(&mut self.client_writers);
        let _ = timeout(Duration::from_millis(250), async {
            for (_, handle) in writers {
                let _ = handle.await;
            }
        })
        .await;
    }
}

async fn run_daemon(data_dir: PathBuf, kind: MuxKind, pipe: &str) -> Result<()> {
    let mut listener = Listener::bind(pipe)?;
    let (events_tx, mut events_rx) = mpsc::unbounded_channel::<MuxEvent>();

    let boot_tx = events_tx.clone();
    let boot_dir = data_dir.clone();
    let boot_events = events_tx.clone();
    tokio::spawn(async move {
        let event = match spawn_backend_process(boot_dir, kind, boot_events).await {
            Ok(spawned) => MuxEvent::BackendReady(Box::new(spawned)),
            Err(error) => MuxEvent::BackendFailed(format!("{error:#}")),
        };
        let _ = boot_tx.send(event);
    });

    tokio::spawn({
        let events_tx = events_tx.clone();
        async move {
            while let Ok(stream) = listener.accept().await {
                if events_tx.send(MuxEvent::ClientConnected(stream)).is_err() {
                    break;
                }
            }
        }
    });

    let mut router = Router::new(kind);
    let mut backend: Option<SpawnedBackend> = None;
    let mut queued_lines: Vec<(u64, String)> = Vec::new();
    let mut next_client_id: u64 = 1;
    let mut saw_workbench = is_workbench_running(&data_dir);
    let mut idle_since: Option<Instant> = Some(Instant::now());
    let mut idle_check = tokio::time::interval(IDLE_CHECK_INTERVAL);
    idle_check.tick().await;

    loop {
        tokio::select! {
            biased;
            Some(event) = events_rx.recv() => match event {
                MuxEvent::BackendReady(spawned) => {
                    let spawned = *spawned;
                    let stdin = spawned.stdin.clone();
                    backend = Some(spawned);
                    for (cid, line) in std::mem::take(&mut queued_lines) {
                        if !router.clients.contains_key(&cid) {
                            continue;
                        }
                        match router.handle_client_line(cid, &line, &stdin) {
                            ControlFlow::Continue => {}
                            ControlFlow::Exit => {
                                terminate_backend(backend.take()).await;
                                router.flush_and_close_clients().await;
                                return Ok(());
                            }
                            ControlFlow::ShutdownAck { client_id, req_id } => {
                                terminate_backend(backend.take()).await;
                                if let Some(id) = req_id {
                                    router.send_to_client(
                                        client_id,
                                        &json!({"jsonrpc": "2.0", "id": id, "result": {"shutdown": true}}),
                                    );
                                }
                                router.flush_and_close_clients().await;
                                return Ok(());
                            }
                        }
                    }
                }
                MuxEvent::BackendFailed(err_msg) => {
                    for (cid, line) in std::mem::take(&mut queued_lines) {
                        if let Ok(msg) = serde_json::from_str::<Value>(&line)
                            && let Some(id) = msg.get("id")
                        {
                            router.send_to_client(
                                cid,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": -32603, "message": err_msg },
                                }),
                            );
                        }
                    }
                    router.fail_all_pending(&err_msg);
                    router.flush_and_close_clients().await;
                    return Ok(());
                }
                MuxEvent::ClientConnected(stream) => {
                    let cid = next_client_id;
                    next_client_id += 1;
                    idle_since = None;
                    let (tx, writer_handle) = spawn_client_io(cid, stream, events_tx.clone());
                    router.clients.insert(cid, tx);
                    router.client_writers.insert(cid, writer_handle);
                }
                MuxEvent::ClientLine(cid, line) => {
                    if let Some(ref b) = backend {
                        match router.handle_client_line(cid, &line, &b.stdin) {
                            ControlFlow::Continue => {}
                            ControlFlow::Exit => {
                                terminate_backend(backend.take()).await;
                                router.flush_and_close_clients().await;
                                return Ok(());
                            }
                            ControlFlow::ShutdownAck { client_id, req_id } => {
                                terminate_backend(backend.take()).await;
                                if let Some(id) = req_id {
                                    router.send_to_client(
                                        client_id,
                                        &json!({"jsonrpc": "2.0", "id": id, "result": {"shutdown": true}}),
                                    );
                                }
                                router.flush_and_close_clients().await;
                                return Ok(());
                            }
                        }
                    } else {
                        if let Ok(msg) = serde_json::from_str::<Value>(&line)
                            && msg.get("method").and_then(Value::as_str) == Some(SHUTDOWN_METHOD)
                        {
                            if let Some(id) = msg.get("id") {
                                router.send_to_client(
                                    cid,
                                    &json!({"jsonrpc": "2.0", "id": id, "result": {"shutdown": true}}),
                                );
                            }
                            router.flush_and_close_clients().await;
                            return Ok(());
                        }
                        queued_lines.push((cid, line));
                    }
                }
                MuxEvent::ClientDisconnected(cid) => {
                    queued_lines.retain(|(queued_cid, _)| *queued_cid != cid);
                    let stdin = backend.as_ref().map(|b| &b.stdin);
                    router.handle_client_disconnected(cid, stdin);
                    if router.clients.is_empty() {
                        idle_since = Some(Instant::now());
                    }
                }
                MuxEvent::AgentLine(line) => {
                    if let Some(ref b) = backend
                        && matches!(router.handle_agent_line(&line, &b.stdin), ControlFlow::Exit)
                    {
                        terminate_backend(backend.take()).await;
                        router.flush_and_close_clients().await;
                        return Ok(());
                    }
                }
                MuxEvent::AgentClosed => {
                    let crash_msg = describe_backend_exit(kind, backend.take()).await;
                    router.fail_all_pending(&crash_msg);
                    router.flush_and_close_clients().await;
                    return Ok(());
                }
            },
            _ = idle_check.tick() => {
                let wb = is_workbench_running(&data_dir);
                saw_workbench |= wb;
                if router.clients.is_empty() && backend.is_some() {
                    let idle_elapsed = idle_since.map_or(Duration::ZERO, |t| t.elapsed());
                    let should_exit = if !wb {
                        saw_workbench || idle_elapsed >= STANDALONE_IDLE_TIMEOUT
                    } else {
                        let secondary_agy_idle = match kind {
                            MuxKind::Antigravity { skip_permissions } => {
                                is_file_locked(
                                    &data_dir,
                                    MuxKind::Antigravity {
                                        skip_permissions: !skip_permissions,
                                    }
                                    .lock_name(),
                                ) && idle_elapsed >= SECONDARY_POOL_IDLE_TIMEOUT
                            }
                            _ => false,
                        };
                        let unclosed_recycle = router.retired_unclosed_sessions
                            >= UNCLOSED_RECYCLE_SESSION_THRESHOLD
                            && idle_elapsed >= UNCLOSED_RECYCLE_IDLE_TIMEOUT;
                        secondary_agy_idle || unclosed_recycle
                    };
                    if should_exit {
                        terminate_backend(backend.take()).await;
                        router.flush_and_close_clients().await;
                        return Ok(());
                    }
                }
            }
        }
    }
}

async fn terminate_backend(backend: Option<SpawnedBackend>) {
    let Some(mut b) = backend else { return };
    drop(b.stdin);
    b.stdin_writer.abort();
    let _ = b.child.start_kill();
    let _ = timeout(Duration::from_secs(2), b.child.wait()).await;
    if let Some(handle) = b.stderr_handle {
        handle.abort();
    }
}

async fn describe_backend_exit(kind: MuxKind, backend: Option<SpawnedBackend>) -> String {
    let label = kind.display_name();
    let Some(mut b) = backend else {
        return crate::tf!(
            "{label} process exited and disconnected",
            "{label} 进程已退出，连接已断开"
        );
    };
    drop(b.stdin);
    b.stdin_writer.abort();
    let status = timeout(Duration::from_millis(200), b.child.wait())
        .await
        .ok()
        .and_then(Result::ok);
    if let Some(handle) = b.stderr_handle {
        let _ = timeout(Duration::from_millis(100), handle).await;
    }
    match super::format_exit_and_stderr(status, &b.stderr_tail) {
        Some(detail) => crate::tf!(
            "{label} process exited ({detail})",
            "{label} 进程已退出（{detail}）"
        ),
        None => crate::tf!(
            "{label} process exited and disconnected",
            "{label} 进程已退出，连接已断开"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    async fn read_json_line<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> Value {
        let mut buf = String::new();
        let n = reader.read_line(&mut buf).await.unwrap();
        assert!(n > 0, "unexpected EOF reading JSON-RPC line");
        serde_json::from_str(&buf).unwrap()
    }

    async fn write_json_line<W: AsyncWrite + Unpin>(writer: &mut W, val: &Value) {
        let mut s = val.to_string();
        s.push('\n');
        writer.write_all(s.as_bytes()).await.unwrap();
        writer.flush().await.unwrap();
    }

    #[tokio::test]
    async fn multiplexes_multiple_acp_sessions_caches_init_and_closes_on_disconnect() {
        let (agent_to_mux, mux_from_agent) = tokio::io::duplex(64 * 1024);
        let (mux_to_agent, agent_from_mux) = tokio::io::duplex(64 * 1024);

        let (events_tx, mut events_rx) = mpsc::unbounded_channel::<MuxEvent>();
        let (agent_stdin_tx, _agent_stdin_writer) = spawn_line_writer(mux_to_agent);
        spawn_agent_reader(mux_from_agent, events_tx.clone());

        let (c1, s1) = tokio::io::duplex(64 * 1024);
        let (c2, s2) = tokio::io::duplex(64 * 1024);

        let mux_task = tokio::spawn(async move {
            let mut router = Router::new(MuxKind::Antigravity {
                skip_permissions: false,
            });
            let (tx1, w1) = spawn_client_io(1, s1, events_tx.clone());
            router.clients.insert(1, tx1);
            router.client_writers.insert(1, w1);
            let (tx2, w2) = spawn_client_io(2, s2, events_tx.clone());
            router.clients.insert(2, tx2);
            router.client_writers.insert(2, w2);

            while let Some(event) = events_rx.recv().await {
                match event {
                    MuxEvent::ClientLine(cid, line) => {
                        if !matches!(
                            router.handle_client_line(cid, &line, &agent_stdin_tx),
                            ControlFlow::Continue
                        ) {
                            break;
                        }
                    }
                    MuxEvent::ClientDisconnected(cid) => {
                        router.handle_client_disconnected(cid, Some(&agent_stdin_tx));
                        if router.clients.is_empty() {
                            break;
                        }
                    }
                    MuxEvent::AgentLine(line) => {
                        if matches!(
                            router.handle_agent_line(&line, &agent_stdin_tx),
                            ControlFlow::Exit
                        ) {
                            break;
                        }
                    }
                    MuxEvent::AgentClosed => break,
                    _ => {}
                }
            }
            router.flush_and_close_clients().await;
        });

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(agent_from_mux);
            let mut writer = agent_to_mux;
            let mut init_count = 0usize;
            let mut closed_sessions = Vec::new();

            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let msg: Value = serde_json::from_str(&line).unwrap();
                let method = msg.get("method").and_then(Value::as_str);
                let id = msg.get("id").cloned();

                match method {
                    Some("initialize") => {
                        init_count += 1;
                        assert_eq!(init_count, 1, "backend must only be initialized once");
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1, "agentCapabilities": { "loadSession": true } }
                            }),
                        )
                        .await;
                    }
                    Some("session/new") => {
                        let cwd = msg["params"]["cwd"].as_str().unwrap();
                        let sid = format!("sid-for-{cwd}");
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "sessionId": sid, "configOptions": [] }
                            }),
                        )
                        .await;
                    }
                    Some("session/load") => {
                        let sid = msg["params"]["sessionId"].as_str().unwrap().to_owned();
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": { "sessionId": sid, "update": { "kind": "replayed" } }
                            }),
                        )
                        .await;
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "configOptions": [] }
                            }),
                        )
                        .await;
                    }
                    Some("session/prompt") => {
                        let sid = msg["params"]["sessionId"].as_str().unwrap().to_owned();
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": "perm-req-1",
                                "method": "session/request_permission",
                                "params": { "sessionId": sid, "options": [{"optionId": "allow"}] }
                            }),
                        )
                        .await;
                        let perm_reply = read_json_line(&mut reader).await;
                        assert_eq!(perm_reply["id"], "perm-req-1");
                        assert_eq!(perm_reply["result"]["selected"], "allow");
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            }),
                        )
                        .await;
                    }
                    Some("session/close") => {
                        let sid = msg["params"]["sessionId"].as_str().unwrap().to_owned();
                        closed_sessions.push(sid.clone());
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                        )
                        .await;
                        if closed_sessions.len() == 2 {
                            break;
                        }
                    }
                    other => panic!("unexpected method at server: {other:?}"),
                }
            }
            closed_sessions
        });

        let (c1_r, mut c1_w) = tokio::io::split(c1);
        let mut c1_r = BufReader::new(c1_r);
        let (c2_r, mut c2_w) = tokio::io::split(c2);
        let mut c2_r = BufReader::new(c2_r);

        write_json_line(
            &mut c1_w,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .await;
        let r1 = read_json_line(&mut c1_r).await;
        assert_eq!(r1["id"], 1);
        assert_eq!(r1["result"]["protocolVersion"], 1);

        write_json_line(
            &mut c2_w,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .await;
        let r2 = read_json_line(&mut c2_r).await;
        assert_eq!(r2["id"], 1);
        assert_eq!(r2["result"]["protocolVersion"], 1);

        write_json_line(
            &mut c1_w,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": "wsA"}}),
        )
        .await;
        write_json_line(
            &mut c2_w,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "session/load", "params": {"sessionId": "sid-restored", "cwd": "wsB"}}),
        )
        .await;

        let c1_new = read_json_line(&mut c1_r).await;
        assert_eq!(c1_new["id"], 2);
        assert_eq!(c1_new["result"]["sessionId"], "sid-for-wsA");

        let c2_notif = read_json_line(&mut c2_r).await;
        assert_eq!(c2_notif["method"], "session/update");
        assert_eq!(c2_notif["params"]["sessionId"], "sid-restored");
        let c2_load = read_json_line(&mut c2_r).await;
        assert_eq!(c2_load["id"], 2);

        write_json_line(
            &mut c1_w,
            &json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {"sessionId": "sid-for-wsA"}}),
        )
        .await;
        let perm_req = read_json_line(&mut c1_r).await;
        assert_eq!(perm_req["method"], "session/request_permission");
        assert_eq!(perm_req["id"], "perm-req-1");
        write_json_line(
            &mut c1_w,
            &json!({"jsonrpc": "2.0", "id": perm_req["id"], "result": {"selected": "allow"}}),
        )
        .await;
        let prompt_done = read_json_line(&mut c1_r).await;
        assert_eq!(prompt_done["id"], 3);
        assert_eq!(prompt_done["result"]["stopReason"], "end_turn");

        c1_w.shutdown().await.unwrap();
        c2_w.shutdown().await.unwrap();
        drop((c1_r, c1_w, c2_r, c2_w));

        let mut closed = server_task.await.unwrap();
        closed.sort();
        assert_eq!(closed, vec!["sid-for-wsA", "sid-restored"]);
        mux_task.await.unwrap();
    }

    #[tokio::test]
    async fn opencode_and_codebuddy_do_not_send_destructive_or_unsupported_session_close() {
        for kind in [MuxKind::OpenCode, MuxKind::CodeBuddy] {
            let mut router = Router::new(kind);
            router.init_state = InitState::Ready(json!({"protocolVersion": 1}));
            let (agent_tx, mut agent_rx) = mpsc::unbounded_channel();
            let (c1_tx, _c1_rx) = mpsc::unbounded_channel();
            router.clients.insert(1, c1_tx);

            router.handle_client_line(
                1,
                r#"{"jsonrpc":"2.0","id":1,"method":"session/load","params":{"sessionId":"s-keep","cwd":"."}}"#,
                &agent_tx,
            );
            let _ = agent_rx.try_recv().unwrap();
            router.handle_client_line(
                1,
                r#"{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"s-keep"}}"#,
                &agent_tx,
            );
            let _ = agent_rx.try_recv().unwrap();

            router.handle_client_disconnected(1, Some(&agent_tx));
            // Must send session/cancel for the in-flight prompt, and MUST NOT send session/close!
            let cancel: Value = serde_json::from_str(&agent_rx.try_recv().unwrap()).unwrap();
            assert_eq!(cancel["method"], "session/cancel");
            assert!(
                agent_rx.try_recv().is_err(),
                "{kind:?} must not emit session/close on disconnect"
            );
            assert_eq!(router.retired_unclosed_sessions, 1);
        }
    }

    #[tokio::test]
    async fn codex_multiplexes_threads_absorbs_initialized_routes_subagent_approvals_and_unsubscribes()
     {
        let mut router = Router::new(MuxKind::Codex);
        let (agent_tx, mut agent_rx) = mpsc::unbounded_channel();
        let (c1_tx, mut c1_rx) = mpsc::unbounded_channel();
        let (c2_tx, mut c2_rx) = mpsc::unbounded_channel();
        router.clients.insert(1, c1_tx);
        router.clients.insert(2, c2_tx);

        // 1. Handshake: Client 1 initializes -> mux emits single `initialized` notification on reply
        router.handle_client_line(
            1,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            &agent_tx,
        );
        let init_req: Value = serde_json::from_str(&agent_rx.try_recv().unwrap()).unwrap();
        router.handle_agent_line(
            &json!({"jsonrpc": "2.0", "id": init_req["id"], "result": {"serverInfo": {}}})
                .to_string(),
            &agent_tx,
        );
        let initialized_notif: Value = serde_json::from_str(&agent_rx.try_recv().unwrap()).unwrap();
        assert_eq!(initialized_notif["method"], "initialized");
        let _ = c1_rx.try_recv().unwrap();

        // Client 1 and Client 2 send `initialized` notifications -> both absorbed!
        router.handle_client_line(1, r#"{"jsonrpc":"2.0","method":"initialized"}"#, &agent_tx);
        router.handle_client_line(2, r#"{"jsonrpc":"2.0","method":"initialized"}"#, &agent_tx);
        assert!(agent_rx.try_recv().is_err());

        // 2. Client 1 starts thread-A, Client 2 resumes thread-B
        router.handle_client_line(
            1,
            r#"{"jsonrpc":"2.0","id":2,"method":"thread/start","params":{"cwd":"a"}}"#,
            &agent_tx,
        );
        let start_req: Value = serde_json::from_str(&agent_rx.try_recv().unwrap()).unwrap();
        router.handle_agent_line(
            &json!({"jsonrpc": "2.0", "id": start_req["id"], "result": {"thread": {"id": "t-A"}}})
                .to_string(),
            &agent_tx,
        );
        let _ = c1_rx.try_recv().unwrap();

        router.handle_client_line(
            2,
            r#"{"jsonrpc":"2.0","id":2,"method":"thread/resume","params":{"threadId":"t-B","cwd":"b"}}"#,
            &agent_tx,
        );
        let _ = agent_rx.try_recv().unwrap();

        // 3. Client 1 starts turn-A1 and spawns native subagent t-subA
        router.handle_client_line(
            1,
            r#"{"jsonrpc":"2.0","id":3,"method":"turn/start","params":{"threadId":"t-A"}}"#,
            &agent_tx,
        );
        let turn_req: Value = serde_json::from_str(&agent_rx.try_recv().unwrap()).unwrap();
        router.handle_agent_line(
            &json!({"jsonrpc": "2.0", "id": turn_req["id"], "result": {"turn": {"id": "turn-A1"}}})
                .to_string(),
            &agent_tx,
        );
        let _ = c1_rx.try_recv().unwrap();

        router.handle_agent_line(
            &json!({
                "jsonrpc": "2.0",
                "method": "item/started",
                "params": {
                    "threadId": "t-A",
                    "item": {
                        "type": "collabAgentToolCall",
                        "tool": "spawnAgent",
                        "agentsStates": { "t-subA": { "status": "pendingInit" } }
                    }
                }
            })
            .to_string(),
            &agent_tx,
        );
        let _ = c1_rx.try_recv().unwrap();

        // Subagent stream delta must NOT leak to Client 1 or Client 2
        router.handle_agent_line(
            &json!({
                "jsonrpc": "2.0",
                "method": "item/agentMessage/delta",
                "params": { "threadId": "t-subA", "delta": "internal" }
            })
            .to_string(),
            &agent_tx,
        );
        assert!(c1_rx.try_recv().is_err());
        assert!(c2_rx.try_recv().is_err());

        // Subagent command approval MUST route to parent Client 1 (with original request id preserved)!
        router.handle_agent_line(
            &json!({
                "jsonrpc": "2.0",
                "id": 777,
                "method": "item/commandExecution/requestApproval",
                "params": { "threadId": "t-subA", "command": "cargo test" }
            })
            .to_string(),
            &agent_tx,
        );
        let routed_approval: Value = serde_json::from_str(&c1_rx.try_recv().unwrap()).unwrap();
        assert_eq!(routed_approval["id"], 777);
        assert!(c2_rx.try_recv().is_err());

        // 4. Client 1 disconnects mid-turn while approval 777 is still pending:
        // Expect decline response for 777 -> turn/interrupt -> thread/unsubscribe
        router.handle_client_disconnected(1, Some(&agent_tx));
        let decline: Value = serde_json::from_str(&agent_rx.try_recv().unwrap()).unwrap();
        assert_eq!(decline["id"], 777);
        assert_eq!(decline["result"]["decision"], "decline");

        let interrupt: Value = serde_json::from_str(&agent_rx.try_recv().unwrap()).unwrap();
        assert_eq!(interrupt["method"], "turn/interrupt");
        assert_eq!(interrupt["params"]["threadId"], "t-A");
        assert_eq!(interrupt["params"]["turnId"], "turn-A1");

        let unsub: Value = serde_json::from_str(&agent_rx.try_recv().unwrap()).unwrap();
        assert_eq!(unsub["method"], "thread/unsubscribe");
        assert_eq!(unsub["params"]["threadId"], "t-A");
    }

    #[tokio::test]
    async fn session_takeover_cancels_previous_owner_without_closing_new_owner_on_late_eof() {
        let (agent_to_mux, mux_from_agent) = tokio::io::duplex(64 * 1024);
        let (mux_to_agent, agent_from_mux) = tokio::io::duplex(64 * 1024);

        let (events_tx, mut events_rx) = mpsc::unbounded_channel::<MuxEvent>();
        let (agent_stdin_tx, _agent_stdin_writer) = spawn_line_writer(mux_to_agent);
        spawn_agent_reader(mux_from_agent, events_tx.clone());

        let (c1, s1) = tokio::io::duplex(64 * 1024);
        let (c2, s2) = tokio::io::duplex(64 * 1024);

        let mux_task = tokio::spawn(async move {
            let mut router = Router::new(MuxKind::Antigravity {
                skip_permissions: false,
            });
            router.init_state = InitState::Ready(json!({"protocolVersion": 1}));
            let (tx1, w1) = spawn_client_io(1, s1, events_tx.clone());
            router.clients.insert(1, tx1);
            router.client_writers.insert(1, w1);
            let (tx2, w2) = spawn_client_io(2, s2, events_tx.clone());
            router.clients.insert(2, tx2);
            router.client_writers.insert(2, w2);

            while let Some(event) = events_rx.recv().await {
                match event {
                    MuxEvent::ClientLine(cid, line) => {
                        let _ = router.handle_client_line(cid, &line, &agent_stdin_tx);
                    }
                    MuxEvent::ClientDisconnected(cid) => {
                        router.handle_client_disconnected(cid, Some(&agent_stdin_tx));
                        if router.clients.is_empty() {
                            break;
                        }
                    }
                    MuxEvent::AgentLine(line) => {
                        let _ = router.handle_agent_line(&line, &agent_stdin_tx);
                    }
                    MuxEvent::AgentClosed => break,
                    _ => {}
                }
            }
            router.flush_and_close_clients().await;
        });

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(agent_from_mux);
            let mut writer = agent_to_mux;
            let mut log = Vec::new();

            let load1 = read_json_line(&mut reader).await;
            assert_eq!(load1["method"], "session/load");
            write_json_line(
                &mut writer,
                &json!({"jsonrpc": "2.0", "id": load1["id"], "result": {"configOptions": []}}),
            )
            .await;

            let prompt1 = read_json_line(&mut reader).await;
            assert_eq!(prompt1["method"], "session/prompt");
            write_json_line(
                &mut writer,
                &json!({
                    "jsonrpc": "2.0",
                    "id": "ask-1",
                    "method": "elicitation/create",
                    "params": { "sessionId": "sid-1", "mode": "form", "message": "Q" }
                }),
            )
            .await;

            for _ in 0..4 {
                let item = read_json_line(&mut reader).await;
                if let Some(m) = item.get("method").and_then(Value::as_str) {
                    log.push(m.to_owned());
                    if m == "session/close" {
                        write_json_line(
                            &mut writer,
                            &json!({"jsonrpc": "2.0", "id": item["id"], "result": {}}),
                        )
                        .await;
                    } else if m == "session/load" {
                        write_json_line(
                            &mut writer,
                            &json!({"jsonrpc": "2.0", "id": item["id"], "result": {"configOptions": []}}),
                        )
                        .await;
                    }
                } else {
                    assert_eq!(item["id"], "ask-1");
                    assert_eq!(item["result"]["action"], "cancel");
                    log.push("elicitation_cancelled".into());
                }
            }

            let final_close = read_json_line(&mut reader).await;
            assert_eq!(final_close["method"], "session/close");
            assert_eq!(final_close["params"]["sessionId"], "sid-1");
            write_json_line(
                &mut writer,
                &json!({"jsonrpc": "2.0", "id": final_close["id"], "result": {}}),
            )
            .await;
            log
        });

        let (c1_r, mut c1_w) = tokio::io::split(c1);
        let mut c1_r = BufReader::new(c1_r);
        let (c2_r, mut c2_w) = tokio::io::split(c2);
        let mut c2_r = BufReader::new(c2_r);

        write_json_line(
            &mut c1_w,
            &json!({"jsonrpc": "2.0", "id": 10, "method": "session/load", "params": {"sessionId": "sid-1", "cwd": "."}}),
        )
        .await;
        let _ = read_json_line(&mut c1_r).await;

        write_json_line(
            &mut c1_w,
            &json!({"jsonrpc": "2.0", "id": 11, "method": "session/prompt", "params": {"sessionId": "sid-1"}}),
        )
        .await;
        let ask = read_json_line(&mut c1_r).await;
        assert_eq!(ask["method"], "elicitation/create");

        write_json_line(
            &mut c2_w,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "session/load", "params": {"sessionId": "sid-1", "cwd": "."}}),
        )
        .await;
        let c2_loaded = read_json_line(&mut c2_r).await;
        assert_eq!(c2_loaded["id"], 1);

        c1_w.shutdown().await.unwrap();
        drop((c1_r, c1_w));
        sleep(Duration::from_millis(40)).await;

        c2_w.shutdown().await.unwrap();
        drop((c2_r, c2_w));

        let log = server_task.await.unwrap();
        assert_eq!(
            log,
            vec![
                "elicitation_cancelled",
                "session/cancel",
                "session/close",
                "session/load"
            ]
        );
        mux_task.await.unwrap();
    }

    #[test]
    fn auth_error_on_initialize_propagates_code_to_all_waiters_and_exits() {
        let mut router = Router::new(MuxKind::Antigravity {
            skip_permissions: false,
        });
        let (agent_tx, mut agent_rx) = mpsc::unbounded_channel();
        let (c1_tx, mut c1_rx) = mpsc::unbounded_channel();
        let (c2_tx, mut c2_rx) = mpsc::unbounded_channel();
        router.clients.insert(1, c1_tx);
        router.clients.insert(2, c2_tx);

        assert!(matches!(
            router.handle_client_line(
                1,
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
                &agent_tx
            ),
            ControlFlow::Continue
        ));
        assert!(matches!(
            router.handle_client_line(
                2,
                r#"{"jsonrpc":"2.0","id":99,"method":"initialize","params":{}}"#,
                &agent_tx
            ),
            ControlFlow::Continue
        ));
        let forwarded: Value = serde_json::from_str(&agent_rx.try_recv().unwrap()).unwrap();
        assert!(agent_rx.try_recv().is_err());

        let flow = router.handle_agent_line(
            &json!({
                "jsonrpc": "2.0",
                "id": forwarded["id"],
                "error": { "code": -32000, "message": "Authentication required" }
            })
            .to_string(),
            &agent_tx,
        );
        assert!(matches!(flow, ControlFlow::Exit));

        let r1: Value = serde_json::from_str(&c1_rx.try_recv().unwrap()).unwrap();
        let r2: Value = serde_json::from_str(&c2_rx.try_recv().unwrap()).unwrap();
        assert_eq!(r1["id"], 1);
        assert_eq!(r1["error"]["code"], -32000);
        assert_eq!(r2["id"], 99);
        assert_eq!(r2["error"]["code"], -32000);
    }

    #[test]
    fn backend_crash_fails_pending_requests_with_detail() {
        let mut router = Router::new(MuxKind::Antigravity {
            skip_permissions: false,
        });
        router.init_state = InitState::Ready(json!({"protocolVersion": 1}));
        let (agent_tx, _agent_rx) = mpsc::unbounded_channel();
        let (c1_tx, mut c1_rx) = mpsc::unbounded_channel();
        router.clients.insert(1, c1_tx);

        router.handle_client_line(
            1,
            r#"{"jsonrpc":"2.0","id":7,"method":"session/load","params":{"sessionId":"s1","cwd":"."}}"#,
            &agent_tx,
        );
        router.fail_all_pending("Antigravity ACP 进程已退出（退出码 1）");

        let reply: Value = serde_json::from_str(&c1_rx.try_recv().unwrap()).unwrap();
        assert_eq!(reply["id"], 7);
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("退出码 1")
        );
    }
}
