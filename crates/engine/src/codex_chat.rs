use crate::{
    acp::{self, Event, Input, Restore, SavedSession},
    command,
    i18n::t,
    question::{self, Answer, Question},
    store::Conversation,
};
use agent_client_protocol::v1::schema::{
    AvailableCommand, AvailableCommandsUpdate, Content, ContentBlock, ContentChunk, ImageContent,
    PermissionOption, PermissionOptionId, PermissionOptionKind, Plan, PlanEntry, PlanEntryPriority,
    PlanEntryStatus, PlanUpdate, PlanUpdateContent, RequestPermissionRequest, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigSelectOption, SessionId, SessionUpdate, StopReason,
    TextContent, ToolCall, ToolCallContent, ToolCallId, ToolCallLocation, ToolCallStatus,
    ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    pin::Pin,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::Command,
    sync::oneshot,
    time::timeout,
};
use uuid::Uuid;
use yi_session::attachment::Attachments;

const PERMISSION_MODE: &str = "permission_mode";

struct PermissionMode {
    id: &'static str,
    profile: &'static str,
    approval: &'static str,
    reviewer: &'static str,
    description_en: &'static str,
    description_zh: &'static str,
}

const PERMISSION_MODES: [PermissionMode; 4] = [
    PermissionMode {
        id: "ask",
        profile: ":read-only",
        approval: "on-request",
        reviewer: "user",
        description_en: "Read-only by default. Requires your approval to edit files or run outside the sandbox.",
        description_zh: "默认只读。需要编辑或在沙箱外执行时，由你审批。",
    },
    PermissionMode {
        id: "workspace",
        profile: ":workspace",
        approval: "on-request",
        reviewer: "user",
        description_en: "Allows editing workspace files; actions outside sandbox permissions require your approval.",
        description_zh: "允许编辑工作区文件，超出沙箱权限的操作由你审批。",
    },
    PermissionMode {
        id: "auto-review",
        profile: ":workspace",
        approval: "on-request",
        reviewer: "auto_review",
        description_en: "Allows editing workspace files; approval requests are reviewed automatically by Codex.",
        description_zh: "允许编辑工作区文件，审批请求交给 Codex 自动审查。",
    },
    PermissionMode {
        id: "full-access",
        profile: ":danger-full-access",
        approval: "never",
        reviewer: "user",
        description_en: "Disables the Codex sandbox, allowing execution with current system account permissions without approval.",
        description_zh: "关闭 Codex 沙箱，允许按当前系统账户权限执行，且无需审批。",
    },
];

struct PermissionModes {
    current: Option<&'static str>,
    available: Vec<&'static PermissionMode>,
}

impl PermissionModes {
    fn new(thread: &Value, profiles: &[Value], requirements: &Value) -> Self {
        let allows = |key: &str, value: &str| {
            requirements[key]
                .as_array()
                .is_none_or(|allowed| allowed.iter().any(|option| option.as_str() == Some(value)))
        };
        let available: Vec<_> = PERMISSION_MODES
            .iter()
            .filter(|mode| {
                profiles.iter().any(|profile| {
                    profile["id"].as_str() == Some(mode.profile)
                        && profile["allowed"].as_bool() == Some(true)
                }) && allows("allowedApprovalPolicies", mode.approval)
                    && allows("allowedApprovalsReviewers", mode.reviewer)
            })
            .collect();
        let current = available
            .iter()
            .find(|mode| {
                thread["activePermissionProfile"]["id"].as_str() == Some(mode.profile)
                    && thread["approvalPolicy"].as_str() == Some(mode.approval)
                    && (mode.approval == "never"
                        || thread["approvalsReviewer"].as_str() == Some(mode.reviewer))
            })
            .map(|mode| mode.id);
        Self { current, available }
    }

    fn config(&self) -> Option<SessionConfigOption> {
        if self.available.is_empty() {
            return None;
        }
        Some(
            SessionConfigOption::select(
                PERMISSION_MODE,
                t("Permission mode", "权限模式"),
                self.current.unwrap_or("custom"),
                self.available
                    .iter()
                    .map(|mode| {
                        SessionConfigSelectOption::new(mode.id, mode.id)
                            .description(t(mode.description_en, mode.description_zh).to_owned())
                    })
                    .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::Mode),
        )
    }
}

struct PendingApproval {
    rpc_id: Value,
    choices: Vec<String>,
}

type QuestionResponse = fn(&Answer) -> Value;

struct PendingQuestion {
    rpc_id: Value,
    response: QuestionResponse,
}

#[derive(Default)]
struct State {
    thread_id: String,
    turn_id: Option<String>,
    streamed_items: HashSet<String>,
    tool_outputs: HashMap<String, String>,
    plan_deltas: HashMap<String, String>,
    approvals: HashMap<Uuid, PendingApproval>,
    questions: HashMap<Uuid, PendingQuestion>,
}

type RpcWaiter = oneshot::Sender<Result<Value, String>>;

struct Rpc {
    stdin: Arc<tokio::sync::Mutex<Pin<Box<dyn AsyncWrite + Send>>>>,
    next_id: AtomicI64,
    pending: Arc<Mutex<HashMap<i64, RpcWaiter>>>,
}

impl Rpc {
    fn new(stdin: impl AsyncWrite + Send + 'static) -> Self {
        Self {
            stdin: Arc::new(tokio::sync::Mutex::new(Box::pin(stdin))),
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

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        let msg = match params {
            Some(p) => json!({ "jsonrpc": "2.0", "method": method, "params": p }),
            None => json!({ "jsonrpc": "2.0", "method": method }),
        };
        self.send_json(&msg).await
    }

    async fn request(&self, method: &str, params: Value, limit: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(error) = self.send_json(&msg).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(error);
        }
        match timeout(limit, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(message))) => Err(anyhow!(
                "{}",
                crate::tf!("{method} failed: {message}", "{method} 失败：{message}")
            )),
            Ok(Err(_)) => Err(anyhow!(
                "{}",
                crate::tf!(
                    "Codex service exited before responding to {method}",
                    "Codex 服务在响应 {method} 前已退出"
                )
            )),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    crate::tf!(
                        "Timed out waiting for Codex {method} response",
                        "等待 Codex {method} 响应超时"
                    ),
                )
                .into())
            }
        }
    }

    async fn respond(&self, id: Value, result: Value) -> Result<()> {
        self.send_json(&json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            .await
    }

    async fn respond_error(&self, id: Value, code: i32, message: &str) -> Result<()> {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }))
        .await
    }
}

pub fn probe_models() -> Result<Vec<SessionConfigOption>> {
    probe(async |rpc| {
        let val = rpc
            .request("model/list", json!({}), Duration::from_secs(8))
            .await?;
        let catalog = parse_models(&val);
        let current_model = catalog.first().map(|m| m.id.as_str()).unwrap_or_default();
        let current_effort = default_effort_for(&catalog, current_model);
        let current_tier =
            default_tier_for(&catalog, current_model).unwrap_or_else(|| "default".to_owned());
        Ok(build_session_config(
            &catalog,
            current_model,
            current_effort.as_deref(),
            &current_tier,
        )
        .unwrap_or_default())
    })
}

fn is_auth_invalid_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "token_revoked",
        "token_expired",
        "refresh_token_reused",
        "refresh_token_expired",
        "refresh_token_invalidated",
        "invalid_grant",
        "invalidated oauth token",
        "refresh token was revoked",
        "refresh token has already been used",
        "refresh token is expired",
        "refresh token has expired",
        "please log out and sign in again",
        "please sign in again",
        "401 unauthorized",
        "status=401",
        "\"status\": 401",
        "\"status\":401",
        "not logged in",
        "not signed in",
        "authentication required",
        "unauthenticated",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_auth_invalid_error(error: &anyhow::Error) -> bool {
    is_auth_invalid_message(&error.to_string())
}

fn parse_codex_model_provider(config_toml: &str) -> Option<String> {
    for raw_line in config_toml.lines() {
        let line = raw_line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            break;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() == "model_provider" {
            let trimmed = value.trim().trim_matches('"').trim_matches('\'').trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn read_codex_model_provider() -> Option<String> {
    let path = codex_home_dir()?.join("config.toml");
    let raw = std::fs::read_to_string(path).ok()?;
    parse_codex_model_provider(&raw)
}

#[cfg(test)]
async fn probe_account_with<F>(mut request: F) -> Result<(Value, Option<Value>)>
where
    F: AsyncFnMut(&str, Value, Duration) -> Result<Value>,
{
    let result = match request(
        "account/read",
        json!({"refreshToken": false}),
        Duration::from_secs(8),
    )
    .await
    {
        Ok(result) => result,
        Err(err) if is_auth_invalid_error(&err) => return Ok((Value::Null, None)),
        Err(err) => return Err(err),
    };
    let account = result
        .get("account")
        .context(t("Missing Codex account status", "缺少 Codex 账号状态"))?
        .clone();
    let requires_openai_auth = result
        .get("requiresOpenaiAuth")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if account.is_null() {
        if requires_openai_auth {
            return Ok((Value::Null, None));
        }
        // Custom model_provider (e.g. local proxy / third-party endpoint) does not
        // require OpenAI OAuth login; still probe rate limits opportunistically in
        // case the proxy forwards ChatGPT usage data.
        let limits = request(
            "account/rateLimits/read",
            json!({}),
            Duration::from_secs(12),
        )
        .await
        .ok();
        let mut synthetic = json!({ "type": "customProvider" });
        if let Some(provider) = read_codex_model_provider() {
            synthetic["provider"] = Value::String(provider);
        }
        return Ok((synthetic, limits));
    }
    if account["type"] != "chatgpt" {
        return Ok((account, None));
    }
    match request(
        "account/rateLimits/read",
        json!({}),
        Duration::from_secs(12),
    )
    .await
    {
        Ok(limits) => Ok((account, Some(limits))),
        Err(err) if is_auth_invalid_error(&err) => {
            let refreshed = match request(
                "account/read",
                json!({"refreshToken": true}),
                Duration::from_secs(8),
            )
            .await
            {
                Ok(result) => result.get("account").cloned().unwrap_or(Value::Null),
                Err(refresh_err) if is_auth_invalid_error(&refresh_err) => {
                    return Ok((Value::Null, None));
                }
                Err(_) => return Ok((account, None)),
            };
            if refreshed.is_null() {
                return Ok((Value::Null, None));
            }
            if refreshed["type"] != "chatgpt" {
                return Ok((refreshed, None));
            }
            match request(
                "account/rateLimits/read",
                json!({}),
                Duration::from_secs(12),
            )
            .await
            {
                Ok(limits) => Ok((refreshed, Some(limits))),
                Err(retry_err) if is_auth_invalid_error(&retry_err) => Ok((Value::Null, None)),
                Err(_) => Ok((refreshed, None)),
            }
        }
        Err(_) => Ok((account, None)),
    }
}

async fn probe_account_concurrent<F>(request: F) -> Result<(Value, Option<Value>)>
where
    F: AsyncFn(&str, Value, Duration) -> Result<Value>,
{
    let (acc_res, lim_res) = tokio::join!(
        request(
            "account/read",
            json!({"refreshToken": false}),
            Duration::from_secs(8),
        ),
        request(
            "account/rateLimits/read",
            json!({}),
            Duration::from_secs(12)
        ),
    );
    let result = match acc_res {
        Ok(result) => result,
        Err(err) if is_auth_invalid_error(&err) => return Ok((Value::Null, None)),
        Err(err) => return Err(err),
    };
    let account = result
        .get("account")
        .context(t("Missing Codex account status", "缺少 Codex 账号状态"))?
        .clone();
    let requires_openai_auth = result
        .get("requiresOpenaiAuth")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if account.is_null() {
        if requires_openai_auth {
            return Ok((Value::Null, None));
        }
        let mut synthetic = json!({ "type": "customProvider" });
        if let Some(provider) = read_codex_model_provider() {
            synthetic["provider"] = Value::String(provider);
        }
        return Ok((synthetic, lim_res.ok()));
    }
    if account["type"] != "chatgpt" {
        return Ok((account, None));
    }
    match lim_res {
        Ok(limits) => Ok((account, Some(limits))),
        Err(err) if is_auth_invalid_error(&err) => {
            let refreshed = match request(
                "account/read",
                json!({"refreshToken": true}),
                Duration::from_secs(8),
            )
            .await
            {
                Ok(result) => result.get("account").cloned().unwrap_or(Value::Null),
                Err(refresh_err) if is_auth_invalid_error(&refresh_err) => {
                    return Ok((Value::Null, None));
                }
                Err(_) => return Ok((account, None)),
            };
            if refreshed.is_null() {
                return Ok((Value::Null, None));
            }
            if refreshed["type"] != "chatgpt" {
                return Ok((refreshed, None));
            }
            match request(
                "account/rateLimits/read",
                json!({}),
                Duration::from_secs(12),
            )
            .await
            {
                Ok(limits) => Ok((refreshed, Some(limits))),
                Err(retry_err) if is_auth_invalid_error(&retry_err) => Ok((Value::Null, None)),
                Err(_) => Ok((refreshed, None)),
            }
        }
        Err(_) => Ok((account, None)),
    }
}

pub fn probe_account() -> Result<(Value, Option<Value>)> {
    probe(async |rpc| {
        probe_account_concurrent(async |method, params, limit| {
            rpc.request(method, params, limit).await
        })
        .await
    })
}

pub fn reset_limits(credit_id: &str) -> Result<String> {
    probe(async |rpc| {
        let result = rpc
            .request(
                "account/rateLimitResetCredit/consume",
                json!({"creditId":credit_id, "idempotencyKey": uuid::Uuid::new_v4().to_string()}),
                Duration::from_secs(15),
            )
            .await
            .map_err(|_| {
                anyhow!(
                    "{}",
                    t(
                        "Unable to confirm reset result. Please refresh and check remaining credits.",
                        "无法确认重置结果，请刷新并核对剩余次数。",
                    )
                )
            })?;
        reset_outcome(&result).map(str::to_owned)
    })
}

fn reset_outcome(result: &Value) -> Result<&'static str> {
    match result["outcome"].as_str() {
        Some("reset") => Ok(t("Codex quota has been reset", "Codex 额度已重置")),
        Some("nothingToReset") => Ok(t("Current quota does not need a reset", "当前额度无需重置")),
        Some("noCredit") => Err(anyhow!(
            "{}",
            t("No reset credits available", "没有可用的重置次数")
        )),
        Some("alreadyRedeemed") => Err(anyhow!(
            "{}",
            t(
                "This reset credit has already been redeemed",
                "该次重置已使用"
            )
        )),
        _ => Err(anyhow!(
            "{}",
            t(
                "Unable to confirm reset result. Please check remaining credits.",
                "无法确认重置结果，请核对剩余次数。",
            )
        )),
    }
}

fn probe<T>(query: impl AsyncFnOnce(&Rpc) -> Result<T>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context(t(
            "Failed to create Codex probe runtime",
            "无法创建 Codex 探测运行时",
        ))?
        .block_on(probe_async(query))
}

fn spawn_stderr_collector(
    stderr: Option<tokio::process::ChildStderr>,
) -> (
    Arc<Mutex<VecDeque<String>>>,
    Option<tokio::task::JoinHandle<()>>,
) {
    let tail = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(24)));
    let handle = stderr.map(|stream| {
        let tail = tail.clone();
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
    (tail, handle)
}

fn format_codex_stderr(tail: &Mutex<VecDeque<String>>) -> Option<String> {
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
    Some(trimmed.chars().take(280).collect())
}

async fn run_probe_over_rpc<R, T>(
    stdout: R,
    rpc: Arc<Rpc>,
    stderr_tail: Option<Arc<Mutex<VecDeque<String>>>>,
    query: impl AsyncFnOnce(&Rpc) -> Result<T>,
) -> Result<T>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let reader_rpc = rpc.clone();
    let reader_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    if msg.get("method").is_none()
                        && let Some(id) = msg.get("id").and_then(Value::as_i64)
                        && let Some(tx) = reader_rpc.pending.lock().unwrap().remove(&id)
                    {
                        if let Some(err) = msg.get("error") {
                            let text = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or_else(|| t("Unknown error", "未知错误"))
                                .to_owned();
                            let _ = tx.send(Err(text));
                        } else {
                            let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                        }
                    }
                }
            }
        }
        let reason = match stderr_tail.as_deref().and_then(format_codex_stderr) {
            Some(detail) => crate::tf!(
                "Codex process closed ({detail})",
                "Codex 进程已关闭（{detail}）"
            ),
            None => t("Codex process closed", "Codex 进程已关闭").into(),
        };
        let waiters: Vec<_> = reader_rpc
            .pending
            .lock()
            .unwrap()
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        for tx in waiters {
            let _ = tx.send(Err(reason.clone()));
        }
    });

    let probed = async {
        rpc.request(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "yi-code",
                    "title": "yi-code",
                    "version": crate::VERSION,
                },
                "capabilities": { "experimentalApi": true },
            }),
            Duration::from_secs(8),
        )
        .await?;
        rpc.notify("initialized", None).await?;
        query(&rpc).await
    }
    .await;

    reader_handle.abort();
    probed
}

async fn probe_async<T>(query: impl AsyncFnOnce(&Rpc) -> Result<T>) -> Result<T> {
    let data_dir = crate::cli::default_data_dir();
    if let Ok(stream) = acp::mux::connect_kind(&data_dir, None, acp::mux::MuxKind::Codex).await {
        let (stdout, stdin) = tokio::io::split(stream);
        let rpc = Arc::new(Rpc::new(stdin));
        return run_probe_over_rpc(stdout, rpc, None, query).await;
    }

    let mut command = command::codex_command()?;
    command.args(["app-server", "--stdio"]);

    let job = command::process_job().context(t(
        "Failed to create Codex process job",
        "无法创建 Codex 进程作业",
    ))?;
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = Command::from(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context(t(
            "Failed to start Codex app-server",
            "无法启动 Codex app-server",
        ))?;
    command::assign_child_job(&job, &child).context(t(
        "Failed to bind Codex process to probe lifecycle",
        "无法将 Codex 进程绑定到探测生命周期",
    ))?;

    let stdin = child
        .stdin
        .take()
        .context(t("Codex is missing standard input", "Codex 缺少标准输入"))?;
    let stdout = child
        .stdout
        .take()
        .context(t("Codex is missing standard output", "Codex 缺少标准输出"))?;
    let (stderr_tail, stderr_handle) = spawn_stderr_collector(child.stderr.take());
    let rpc = Arc::new(Rpc::new(stdin));
    let probed = run_probe_over_rpc(stdout, rpc, Some(stderr_tail), query).await;

    if let Some(handle) = stderr_handle {
        handle.abort();
    }
    let _ = child.start_kill();
    probed
}

fn mcp_config(servers: &[(String, crate::extensions::Transport)]) -> Value {
    let mut config = json!({});
    for (name, server) in servers {
        config[format!("mcp_servers.{name}")] = match server {
            crate::extensions::Transport::Stdio { .. } => json!(server),
            crate::extensions::Transport::Http { url, headers } => {
                json!({"url":url,"http_headers":headers})
            }
        };
    }
    config
}

pub(crate) async fn connect(
    task: Conversation,
    directory: PathBuf,
    commands: async_channel::Receiver<Input>,
    events: &async_channel::Sender<Event>,
    host: Option<&acp::ChatHost>,
) -> Result<()> {
    let (cwd, canonical) = acp::resolve_cwd(&task, &directory)?;
    let data_dir = host.map_or_else(crate::cli::default_data_dir, |h| {
        h.cli.data_dir().to_owned()
    });
    let cli_exe = host.map(|h| h.cli.executable());
    let stream = acp::mux::connect_kind(&data_dir, cli_exe, acp::mux::MuxKind::Codex).await?;
    let (stdout, stdin) = tokio::io::split(stream);
    let rpc = Arc::new(Rpc::new(stdin));
    let state = Arc::new(Mutex::new(State::default()));
    let (eof_tx, mut eof_rx) = oneshot::channel::<()>();

    let reader_rpc = rpc.clone();
    let reader_state = state.clone();
    let reader_events = events.clone();
    let reader_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    let has_id = msg.get("id").is_some();
                    let method = msg.get("method").and_then(Value::as_str);
                    match (has_id, method) {
                        (true, None) => {
                            if let Some(id) = msg.get("id").and_then(Value::as_i64)
                                && let Some(tx) = reader_rpc.pending.lock().unwrap().remove(&id)
                            {
                                if let Some(err) = msg.get("error") {
                                    let text = err
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or_else(|| t("Unknown error", "未知错误"))
                                        .to_owned();
                                    let _ = tx.send(Err(text));
                                } else {
                                    let _ = tx.send(Ok(msg
                                        .get("result")
                                        .cloned()
                                        .unwrap_or(Value::Null)));
                                }
                            }
                        }
                        (true, Some(method)) => {
                            let id = msg.get("id").cloned().unwrap_or(Value::Null);
                            let params = msg.get("params").cloned().unwrap_or(Value::Null);
                            handle_server_request(
                                method,
                                id,
                                params,
                                &reader_rpc,
                                &reader_state,
                                &reader_events,
                            )
                            .await;
                        }
                        (false, Some(method)) => {
                            let params = msg.get("params").cloned().unwrap_or(Value::Null);
                            handle_notification(method, params, &reader_state, &reader_events);
                        }
                        (false, None) => {}
                    }
                }
            }
        }
        // Fail any outstanding RPCs when the shared service stream closes.
        let close_msg: String = t("Codex service connection closed", "Codex 服务连接已关闭").into();
        let waiters: Vec<_> = reader_rpc
            .pending
            .lock()
            .unwrap()
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        for tx in waiters {
            let _ = tx.send(Err(close_msg.clone()));
        }
        let _ = reader_events.try_send(Event::Disconnected(close_msg));
        let _ = eof_tx.send(());
    });

    rpc.request(
        "initialize",
        json!({
            "clientInfo": {
                "name": "yi-code",
                "title": "yi-code",
                "version": crate::VERSION,
            },
            "capabilities": { "experimentalApi": true },
        }),
        Duration::from_secs(20),
    )
    .await?;
    rpc.notify("initialized", None).await?;

    let cwd_str = cwd.to_string_lossy().into_owned();
    let (method, mut params) = if let Some(saved) = &task.acp {
        (
            "thread/resume",
            json!({"threadId": saved.id.0.as_ref(), "cwd": cwd_str}),
        )
    } else {
        ("thread/start", json!({"cwd": cwd_str}))
    };
    if let Some(host) = host {
        params["developerInstructions"] = json!(host.cli.instructions(None));
        // Keep server arguments and environment out of the app-server command line.
        params["config"] = mcp_config(&host.cli.servers);
    }
    let load_thread = async {
        let response = rpc.request(method, params, Duration::from_secs(30)).await?;
        let thread = response.get("thread").context(t(
            "Codex did not return a thread object",
            "Codex 未返回 thread 对象",
        ))?;
        let thread_id = thread
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .context(t(
                "Codex did not return a valid thread ID",
                "Codex 未返回有效线程标识",
            ))?
            .to_owned();
        state.lock().unwrap().thread_id = thread_id.clone();
        if let Some(saved) = &task.acp {
            ensure!(
                thread_id == saved.id.0.as_ref(),
                "{}",
                t(
                    "Codex returned a different session",
                    "Codex 返回了不同的会话"
                )
            );
            if let Some(turns) = thread.get("turns").and_then(Value::as_array)
                && !turns.is_empty()
            {
                for turn in turns {
                    replay_turn(turn, events);
                }
                let _ = events.try_send(Event::HistoryLoaded);
            }
        }
        Ok::<_, anyhow::Error>((response, thread_id))
    };
    let (thread_res, catalog, profiles, requirements, skills) = tokio::join!(
        load_thread,
        rpc.request("model/list", json!({}), Duration::from_secs(15)),
        rpc.request(
            "permissionProfile/list",
            json!({"cwd": cwd_str, "limit": 100}),
            Duration::from_secs(5)
        ),
        rpc.request(
            "configRequirements/read",
            Value::Null,
            Duration::from_secs(5)
        ),
        rpc.request(
            "skills/list",
            json!({"cwds": [cwd_str]}),
            Duration::from_secs(5)
        ),
    );
    let (thread_res, thread_id) = thread_res?;
    let persist_thread = async || {
        rpc.request(
            "thread/name/set",
            json!({"threadId": thread_id, "name": task.name}),
            Duration::from_secs(10),
        )
        .await
        .context(t("Failed to save Codex session", "无法保存 Codex 会话"))
    };
    let mut pending_draft = task.acp.is_none() && task.draft;
    if task.acp.is_none() && !task.draft {
        persist_thread().await?;
    }
    let catalog = catalog.map(|val| parse_models(&val)).unwrap_or_default();

    let mut selected_model: Option<String> = None;
    let mut selected_effort: Option<String> = None;
    let mut selected_tier: Option<Option<String>> = None;

    let thread = &thread_res["thread"];
    let mut current_model = thread_res
        .get("model")
        .and_then(Value::as_str)
        .or_else(|| thread.get("model").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned();
    if let Some(saved_model) = task
        .session_config
        .model
        .as_ref()
        .map(|m| m.value.0.as_ref())
        .filter(|target| !target.is_empty())
        && let Some(matched) = catalog.iter().find(|m| m.id == saved_model).or_else(|| {
            catalog
                .iter()
                .find(|m| m.id.eq_ignore_ascii_case(saved_model))
        })
    {
        current_model.clone_from(&matched.id);
        selected_model = Some(matched.id.clone());
    } else if current_model.is_empty()
        && let Some(first) = catalog.first()
    {
        current_model = first.id.clone();
    }
    let mut current_effort = thread_res
        .get("reasoningEffort")
        .and_then(Value::as_str)
        .or_else(|| thread.get("reasoningEffort").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| default_effort_for(&catalog, &current_model));
    if let Some(saved_effort) = task
        .session_config
        .thought_level
        .as_ref()
        .map(|t| t.value.0.as_ref())
        .filter(|target| !target.is_empty())
    {
        let supported = efforts_for(&catalog, &current_model);
        if let Some(matched) = supported
            .iter()
            .find(|e| e.as_str() == saved_effort)
            .or_else(|| {
                supported
                    .iter()
                    .find(|e| e.eq_ignore_ascii_case(saved_effort))
            })
        {
            current_effort = Some(matched.clone());
            selected_effort = Some(matched.clone());
        } else if !supported.is_empty()
            && current_effort
                .as_ref()
                .is_some_and(|e| !supported.contains(e))
        {
            current_effort = default_effort_for(&catalog, &current_model);
            selected_effort = current_effort.clone();
        }
    } else if let Some(ref eff) = current_effort {
        let supported = efforts_for(&catalog, &current_model);
        if !supported.is_empty() && !supported.contains(eff) {
            current_effort = default_effort_for(&catalog, &current_model);
            selected_effort = current_effort.clone();
        }
    }
    let mut current_tier = thread_res
        .get("serviceTier")
        .and_then(Value::as_str)
        .or_else(|| thread.get("serviceTier").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| default_tier_for(&catalog, &current_model))
        .unwrap_or_else(|| "default".to_owned());
    if let Some(saved_tier) = task
        .session_config
        .speed
        .as_ref()
        .map(|s| s.value.0.as_ref())
        .filter(|target| !target.is_empty())
    {
        let tiers = tiers_for(&catalog, &current_model);
        if saved_tier.eq_ignore_ascii_case("default") {
            current_tier = "default".to_owned();
            selected_tier = Some(None);
        } else if let Some((matched, _)) =
            tiers.iter().find(|(id, _)| id == saved_tier).or_else(|| {
                tiers
                    .iter()
                    .find(|(id, _)| id.eq_ignore_ascii_case(saved_tier))
            })
        {
            current_tier.clone_from(matched);
            selected_tier = Some(Some(matched.clone()));
        } else if current_tier != "default" && !tiers.iter().any(|(id, _)| id == &current_tier) {
            current_tier =
                default_tier_for(&catalog, &current_model).unwrap_or_else(|| "default".to_owned());
            selected_tier = Some(if current_tier == "default" {
                None
            } else {
                Some(current_tier.clone())
            });
        }
    } else if current_tier != "default" {
        let tiers = tiers_for(&catalog, &current_model);
        if !tiers.iter().any(|(id, _)| id == &current_tier) {
            current_tier =
                default_tier_for(&catalog, &current_model).unwrap_or_else(|| "default".to_owned());
            selected_tier = Some(if current_tier == "default" {
                None
            } else {
                Some(current_tier.clone())
            });
        }
    }

    let mut modes = profiles
        .ok()
        .zip(requirements.ok())
        .and_then(|(profiles, requirements)| {
            Some(PermissionModes::new(
                &thread_res,
                profiles["data"].as_array()?,
                &requirements["requirements"],
            ))
        });

    state.lock().unwrap().thread_id = thread_id.clone();
    let mut config = build_session_config(
        &catalog,
        &current_model,
        current_effort.as_deref(),
        &current_tier,
    )
    .unwrap_or_default();
    config.extend(modes.as_ref().and_then(PermissionModes::config));
    let session = SavedSession {
        id: SessionId::new(thread_id.clone()),
        cwd: canonical,
    };
    if events
        .try_send(Event::Ready(session, Restore::Load, Some(config)))
        .is_err()
    {
        reader_handle.abort();
        return Ok(());
    }
    let custom_prompts = load_codex_custom_prompts();
    let available = build_codex_available_commands(skills.as_ref().ok(), &custom_prompts);
    if !available.is_empty() {
        let _ = events.try_send(Event::Update(Box::new(
            SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(available)),
        )));
    }

    let mut pending_host = host;
    loop {
        let input = tokio::select! {
            biased;
            _ = &mut eof_rx => return Ok(()),
            next = commands.recv() => match next {
                Ok(input) => input,
                Err(_) => break,
            }
        };
        match input {
            Input::Extensions(_) => {
                // An untouched draft has no thread on disk yet for thread/resume.
                if pending_draft {
                    persist_thread().await?;
                }
                break;
            }
            Input::Prompt(mut text, attachments) => {
                if let Some(slash) = parse_codex_slash_command(&text, &custom_prompts) {
                    match slash {
                        CodexSlashCommand::CustomPrompt { body, args } => {
                            text = expand_custom_prompt(&body, &args);
                        }
                        CodexSlashCommand::Compact => {
                            if has_attachments(&attachments) {
                                let _ = events.try_send(Event::PromptError(
                                    t(
                                        "/compact does not support image or file attachments.",
                                        "/compact 命令不支持附带图片或文件。",
                                    )
                                    .into(),
                                ));
                                continue;
                            }
                            if pending_draft {
                                let _ = events.try_send(Event::PromptError(
                                    t(
                                        "This is a new draft session with no context to compact yet.",
                                        "当前是全新草稿会话，还没有可压缩的上下文。",
                                    )
                                    .into(),
                                ));
                                continue;
                            }
                            clear_turn_buffers(&state);
                            match rpc
                                .request(
                                    "thread/compact/start",
                                    json!({"threadId": thread_id}),
                                    Duration::from_secs(30),
                                )
                                .await
                            {
                                Ok(_) => pending_host = host,
                                Err(error) => {
                                    let _ = events.try_send(Event::PromptError(crate::tf!(
                                        "Failed to start context compaction: {error:#}",
                                        "触发上下文压缩失败：{error:#}"
                                    )));
                                }
                            }
                            continue;
                        }
                        CodexSlashCommand::Review(target) => {
                            if has_attachments(&attachments) {
                                let _ = events.try_send(Event::PromptError(
                                    t(
                                        "/review native code review does not support image or file attachments yet.",
                                        "/review 原生代码审查命令暂不支持附带图片或文件。",
                                    )
                                    .into(),
                                ));
                                continue;
                            }
                            clear_turn_buffers(&state);
                            match rpc
                                .request(
                                    "review/start",
                                    json!({
                                        "threadId": thread_id,
                                        "delivery": "inline",
                                        "target": target.to_json(),
                                    }),
                                    Duration::from_secs(30),
                                )
                                .await
                            {
                                Ok(resp) => {
                                    pending_draft = false;
                                    if let Some(turn_id) = resp
                                        .get("turn")
                                        .and_then(|t| t.get("id"))
                                        .and_then(Value::as_str)
                                    {
                                        state.lock().unwrap().turn_id = Some(turn_id.to_owned());
                                    }
                                }
                                Err(error) => {
                                    let _ = events.try_send(Event::PromptError(crate::tf!(
                                        "Failed to start Codex code review: {error:#}",
                                        "启动 Codex 代码审查失败：{error:#}"
                                    )));
                                }
                            }
                            continue;
                        }
                        CodexSlashCommand::Shell(command) => {
                            if has_attachments(&attachments) {
                                let _ = events.try_send(Event::PromptError(
                                    t(
                                        "/shell does not support image or file attachments.",
                                        "/shell 命令不支持附带图片或文件。",
                                    )
                                    .into(),
                                ));
                                continue;
                            }
                            if command.trim().is_empty() {
                                let _ = events.try_send(Event::PromptError(
                                    t(
                                        "Usage: `/shell <command to run in the current workspace>`",
                                        "用法：`/shell <要在当前工作区执行的命令>`",
                                    )
                                    .into(),
                                ));
                                continue;
                            }
                            clear_turn_buffers(&state);
                            match rpc
                                .request(
                                    "thread/shellCommand",
                                    json!({
                                        "threadId": thread_id,
                                        "command": command,
                                    }),
                                    Duration::from_secs(30),
                                )
                                .await
                            {
                                Ok(_) => {
                                    pending_draft = false;
                                }
                                Err(error) => {
                                    let _ = events.try_send(Event::PromptError(crate::tf!(
                                        "Failed to run Codex shell command: {error:#}",
                                        "执行 Codex Shell 命令失败：{error:#}"
                                    )));
                                }
                            }
                            continue;
                        }
                        CodexSlashCommand::Goal(action) => {
                            let reply = execute_codex_goal_command(&rpc, &thread_id, action).await;
                            match reply {
                                Ok(msg) => emit_instant_reply(events, msg),
                                Err(error) => {
                                    let _ = events.try_send(Event::PromptError(crate::tf!(
                                        "Failed to execute /goal: {error:#}",
                                        "执行 /goal 失败：{error:#}"
                                    )));
                                }
                            }
                            continue;
                        }
                        CodexSlashCommand::Status => {
                            let (mcp, goal) = tokio::join!(
                                rpc.request(
                                    "mcpServerStatus/list",
                                    json!({"threadId": thread_id, "limit": 100}),
                                    Duration::from_secs(5),
                                ),
                                rpc.request(
                                    "thread/goal/get",
                                    json!({"threadId": thread_id}),
                                    Duration::from_secs(5),
                                ),
                            );
                            let mode_label = modes
                                .as_ref()
                                .and_then(|m| {
                                    let current = m.current?;
                                    m.available
                                        .iter()
                                        .find(|item| item.id == current)
                                        .map(|item| item.id)
                                })
                                .unwrap_or_else(|| t("Default", "默认"));
                            let msg = format_codex_status_reply(
                                &thread_id,
                                &cwd_str,
                                &current_model,
                                current_effort.as_deref(),
                                &current_tier,
                                mode_label,
                                goal.ok().as_ref(),
                                mcp.ok().as_ref(),
                            );
                            emit_instant_reply(events, msg);
                            continue;
                        }
                        CodexSlashCommand::Mcp => {
                            match rpc
                                .request(
                                    "mcpServerStatus/list",
                                    json!({"threadId": thread_id, "limit": 100}),
                                    Duration::from_secs(10),
                                )
                                .await
                            {
                                Ok(val) => emit_instant_reply(events, format_codex_mcp_reply(&val)),
                                Err(error) => {
                                    let _ = events.try_send(Event::PromptError(crate::tf!(
                                        "Failed to query MCP server status: {error:#}",
                                        "查询 MCP 服务器状态失败：{error:#}"
                                    )));
                                }
                            }
                            continue;
                        }
                    }
                }
                clear_turn_buffers(&state);
                let mut params = json!({
                    "threadId": thread_id,
                    "input": build_codex_user_input(&text, &attachments),
                });
                let mut injected_prompt = None;
                if let Some(host) = pending_host {
                    let Some(memory) = host.read_memory(events) else {
                        continue;
                    };
                    params["additionalContext"] = json!({
                        "yi-code-memory": {"kind": "application", "value": memory}
                    });
                    injected_prompt = Some(host.cli.instructions(Some(&memory)));
                }
                if let Some(model) = &selected_model {
                    params["model"] = json!(model);
                }
                if let Some(effort) = &selected_effort {
                    params["effort"] = json!(effort);
                }
                if let Some(tier) = &selected_tier {
                    params["serviceTier"] = match tier {
                        Some(id) => json!(id),
                        None => Value::Null,
                    };
                }
                match rpc
                    .request("turn/start", params, Duration::from_secs(30))
                    .await
                {
                    Ok(resp) => {
                        if let Some(prompt) = injected_prompt {
                            let _ = events.try_send(Event::InjectedPrompt(prompt));
                            pending_host = None;
                        }
                        pending_draft = false;
                        if let Some(turn_id) = resp
                            .get("turn")
                            .and_then(|t| t.get("id"))
                            .and_then(Value::as_str)
                        {
                            state.lock().unwrap().turn_id = Some(turn_id.to_owned());
                        }
                    }
                    Err(error) => {
                        let _ = events.try_send(Event::PromptError(format!("{error:#}")));
                    }
                }
            }
            Input::Steer {
                entry,
                text,
                attachments,
            } => {
                let (active_turn, waiting) = {
                    let state = state.lock().unwrap();
                    (state.turn_id.clone(), !state.questions.is_empty())
                };
                let result = if waiting {
                    Err(t(
                        "Please answer the agent's question first",
                        "请先回答智能体的问题",
                    )
                    .into())
                } else if let Some(turn_id) = active_turn {
                    rpc.request(
                        "turn/steer",
                        json!({
                            "threadId": thread_id,
                            "expectedTurnId": turn_id,
                            "input": build_codex_user_input(&text, &attachments),
                        }),
                        Duration::from_secs(10),
                    )
                    .await
                    .map(|_| ())
                    .map_err(|error| format!("{error:#}"))
                } else {
                    Err(t("Turn has already ended", "本轮已结束").into())
                };
                let _ = events.try_send(Event::SteerResult(entry, result));
            }
            Input::SetConfig(config_id, value, category) => {
                let next = value.0.to_string();
                if category == SessionConfigOptionCategory::Mode {
                    let Some(modes) = modes
                        .as_mut()
                        .filter(|_| config_id.0.as_ref() == PERMISSION_MODE)
                    else {
                        let _ = events.try_send(Event::ConfigSet(Err(t(
                            "Codex permission mode is unavailable",
                            "Codex 权限模式不可用",
                        )
                        .into())));
                        continue;
                    };
                    let Some(mode) = modes.available.iter().find(|mode| mode.id == next) else {
                        let _ = events.try_send(Event::ConfigSet(Err(
                            t(
                                "This permission mode is not allowed by the current Codex configuration",
                                "当前 Codex 配置不允许此权限模式",
                            )
                            .into(),
                        )));
                        continue;
                    };
                    if pending_draft {
                        if let Err(error) = persist_thread().await {
                            let _ = events.try_send(Event::ConfigSet(Err(format!("{error:#}"))));
                            continue;
                        }
                        pending_draft = false;
                    }
                    match rpc
                        .request(
                            "thread/settings/update",
                            json!({"threadId": thread_id, "permissions": mode.profile,
                            "approvalPolicy": mode.approval, "approvalsReviewer": mode.reviewer}),
                            Duration::from_secs(10),
                        )
                        .await
                    {
                        Ok(_) => modes.current = Some(mode.id),
                        Err(error)
                            if error
                                .downcast_ref::<std::io::Error>()
                                .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut) =>
                        {
                            return Err(error.context(t(
                                "Permission mode state is unknown; reconnect to verify current settings",
                                "权限模式状态未知，请重新连接以核对当前设置",
                            )));
                        }
                        Err(error) => {
                            let _ = events.try_send(Event::ConfigSet(Err(crate::tf!(
                                "Failed to switch Codex permission mode: {error:#}",
                                "切换 Codex 权限模式失败：{error:#}"
                            ))));
                            continue;
                        }
                    }
                } else {
                    match config_id.0.as_ref() {
                        "reasoning_effort" => {
                            selected_effort = Some(next.clone());
                            current_effort = Some(next);
                        }
                        "service_tier" => {
                            current_tier = next.clone();
                            selected_tier = Some(if next == "default" { None } else { Some(next) });
                        }
                        _ => {
                            selected_model = Some(next.clone());
                            current_model = next;
                            let supported = efforts_for(&catalog, &current_model);
                            if current_effort
                                .as_ref()
                                .is_none_or(|e| !supported.is_empty() && !supported.contains(e))
                            {
                                current_effort = default_effort_for(&catalog, &current_model);
                                selected_effort = current_effort.clone();
                            }
                            let tiers = tiers_for(&catalog, &current_model);
                            if current_tier != "default"
                                && !tiers.iter().any(|(id, _)| id == &current_tier)
                            {
                                current_tier = default_tier_for(&catalog, &current_model)
                                    .unwrap_or_else(|| "default".to_owned());
                                selected_tier = Some(if current_tier == "default" {
                                    None
                                } else {
                                    Some(current_tier.clone())
                                });
                            }
                        }
                    }
                }
                let mut updated = build_session_config(
                    &catalog,
                    &current_model,
                    current_effort.as_deref(),
                    &current_tier,
                )
                .unwrap_or_default();
                updated.extend(modes.as_ref().and_then(PermissionModes::config));
                let _ = events.try_send(Event::ConfigSet(Ok(updated)));
            }
            Input::Cancel => {
                let active_turn = state.lock().unwrap().turn_id.clone();
                if let Some(turn_id) = active_turn {
                    let _ = rpc
                        .request(
                            "turn/interrupt",
                            json!({
                                "threadId": thread_id,
                                "turnId": turn_id,
                            }),
                            Duration::from_secs(10),
                        )
                        .await;
                }
            }
            Input::Decide(token, option_id) => {
                let approval = state.lock().unwrap().approvals.remove(&token);
                if let Some(approval) = approval {
                    let choice = option_id.0.to_string();
                    let decision = if approval.choices.contains(&choice) {
                        choice
                    } else {
                        "decline".to_owned()
                    };
                    let _ = rpc
                        .respond(approval.rpc_id, json!({ "decision": decision }))
                        .await;
                    let _ = events.try_send(Event::PermissionClosed(token));
                }
            }
            Input::Answer(token, answer) => {
                let pending = state.lock().unwrap().questions.remove(&token);
                if let Some(pending) = pending {
                    rpc.respond(pending.rpc_id, (pending.response)(&answer))
                        .await?;
                    let _ = events.try_send(Event::QuestionClosed(token));
                }
            }
        }
    }

    reader_handle.abort();
    Ok(())
}

struct ModelEntry {
    id: String,
    display_name: String,
    efforts: Vec<String>,
    default_effort: Option<String>,
    service_tiers: Vec<(String, String)>,
    default_service_tier: Option<String>,
}

fn parse_models(result: &Value) -> Vec<ModelEntry> {
    let mut models = Vec::new();
    let Some(data) = result.get("data").and_then(Value::as_array) else {
        return models;
    };
    for item in data {
        if item.get("hidden").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(model) = item
            .get("model")
            .and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display = item
            .get("displayName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(model);
        let efforts = item
            .get("supportedReasoningEfforts")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|opt| {
                        opt.get("reasoningEffort")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let default_effort = item
            .get("defaultReasoningEffort")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let service_tiers = item
            .get("serviceTiers")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|tier| {
                        let id = tier
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())?;
                        let name = tier
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(id);
                        Some((id.to_owned(), name.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let default_service_tier = item
            .get("defaultServiceTier")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        models.push(ModelEntry {
            id: model.to_owned(),
            display_name: display.to_owned(),
            efforts,
            default_effort,
            service_tiers,
            default_service_tier,
        });
    }
    models
}

fn find_model<'a>(catalog: &'a [ModelEntry], current: &str) -> Option<&'a ModelEntry> {
    if let Some(exact) = catalog.iter().find(|m| m.id == current) {
        return Some(exact);
    }
    let tail = current.rsplit('/').next().unwrap_or(current);
    catalog
        .iter()
        .find(|m| m.id.rsplit('/').next() == Some(tail))
}

fn efforts_for(catalog: &[ModelEntry], current: &str) -> Vec<String> {
    if let Some(entry) = find_model(catalog, current)
        && !entry.efforts.is_empty()
    {
        return entry.efforts.clone();
    }
    ["low", "medium", "high", "xhigh"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn default_effort_for(catalog: &[ModelEntry], current: &str) -> Option<String> {
    if let Some(entry) = find_model(catalog, current) {
        if let Some(default) = &entry.default_effort {
            return Some(default.clone());
        }
        if let Some(first) = entry.efforts.first() {
            return Some(first.clone());
        }
    }
    Some("medium".to_owned())
}

fn tiers_for(catalog: &[ModelEntry], current: &str) -> Vec<(String, String)> {
    find_model(catalog, current)
        .map(|entry| entry.service_tiers.clone())
        .unwrap_or_default()
}

fn default_tier_for(catalog: &[ModelEntry], current: &str) -> Option<String> {
    find_model(catalog, current).and_then(|e| e.default_service_tier.clone())
}

fn effort_label(effort: &str) -> String {
    match effort {
        "none" => t("Off", "关闭").into(),
        "minimal" => t("Minimal", "极低").into(),
        "low" => t("Low", "低").into(),
        "medium" => t("Medium", "中").into(),
        "high" => t("High", "高").into(),
        "xhigh" => t("Extra High", "极高").into(),
        other => other.to_owned(),
    }
}

fn build_session_config(
    catalog: &[ModelEntry],
    current_model: &str,
    current_effort: Option<&str>,
    current_tier: &str,
) -> Option<Vec<SessionConfigOption>> {
    let mut result = Vec::new();
    let mut model_options: Vec<SessionConfigSelectOption> = catalog
        .iter()
        .map(|m| {
            let fast = m
                .service_tiers
                .iter()
                .any(|(id, _)| matches!(id.as_str(), "priority" | "fast"));
            let mut meta = serde_json::Map::new();
            meta.insert("yi-code/fast".into(), Value::Bool(fast));
            SessionConfigSelectOption::new(m.id.clone(), m.display_name.clone()).meta(meta)
        })
        .collect();
    if !current_model.is_empty() && !catalog.iter().any(|m| m.id == current_model) {
        model_options.insert(
            0,
            SessionConfigSelectOption::new(current_model.to_owned(), current_model.to_owned()),
        );
    }
    if !model_options.is_empty() {
        let current_id = if current_model.is_empty() {
            model_options[0].value.0.to_string()
        } else {
            current_model.to_owned()
        };
        result.push(
            SessionConfigOption::select("model", t("Model", "模型"), current_id, model_options)
                .category(SessionConfigOptionCategory::Model),
        );
    }

    let mut efforts = efforts_for(catalog, current_model);
    if let Some(effort) = current_effort.filter(|e| !e.is_empty())
        && !efforts.iter().any(|e| e == effort)
    {
        efforts.insert(0, effort.to_owned());
    }
    if !efforts.is_empty() {
        let current_eff = current_effort
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| efforts[0].clone());
        let effort_options: Vec<SessionConfigSelectOption> = efforts
            .into_iter()
            .map(|e| SessionConfigSelectOption::new(e.clone(), effort_label(&e)))
            .collect();
        result.push(
            SessionConfigOption::select(
                "reasoning_effort",
                t("Reasoning effort", "思考程度"),
                current_eff,
                effort_options,
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        );
    }

    let mut tiers = vec![("default".to_owned(), t("Standard", "标准").to_owned())];
    for (id, name) in tiers_for(catalog, current_model) {
        if !tiers.iter().any(|(existing, _)| existing == &id) {
            tiers.push((id, name));
        }
    }
    if !current_tier.is_empty() && !tiers.iter().any(|(id, _)| id == current_tier) {
        tiers.push((current_tier.to_owned(), current_tier.to_owned()));
    }
    let active_tier = if current_tier.is_empty() {
        "default".to_owned()
    } else {
        current_tier.to_owned()
    };
    let tier_options: Vec<SessionConfigSelectOption> = tiers
        .into_iter()
        .map(|(id, name)| SessionConfigSelectOption::new(id, name))
        .collect();
    if tier_options.len() > 1 {
        result.push(
            SessionConfigOption::select(
                "service_tier",
                t("Speed mode", "速度模式"),
                active_tier,
                tier_options,
            )
            .category(SessionConfigOptionCategory::Speed),
        );
    }

    (!result.is_empty()).then_some(result)
}

async fn handle_server_request(
    method: &str,
    rpc_id: Value,
    params: Value,
    rpc: &Arc<Rpc>,
    state: &Arc<Mutex<State>>,
    events: &async_channel::Sender<Event>,
) {
    let question: Option<(Option<Question>, QuestionResponse)> = match method {
        "item/tool/requestUserInput" => Some((
            Question::from_codex_user_input(&params),
            question::codex_user_input_response,
        )),
        "mcpServer/elicitation/request" => Some((
            Question::from_codex_mcp(&params),
            question::codex_mcp_response,
        )),
        _ => None,
    };
    if let Some((question, response)) = question {
        let Some(question) = question else {
            let _ = rpc
                .respond_error(
                    rpc_id,
                    -32602,
                    t("Unsupported question format", "不支持此提问格式"),
                )
                .await;
            return;
        };
        let token = Uuid::new_v4();
        {
            let mut state = state.lock().unwrap();
            if params["threadId"].as_str() == Some(state.thread_id.as_str())
                && !state.thread_id.is_empty()
                && !matches!((state.turn_id.as_deref(), params["turnId"].as_str()),
                    (Some(active), Some(requested)) if active != requested)
                && events.try_send(Event::Question(token, question)).is_ok()
            {
                state
                    .questions
                    .insert(token, PendingQuestion { rpc_id, response });
                return;
            }
        }
        let _ = rpc.respond(rpc_id, response(&Answer::Cancel)).await;
        return;
    }

    let (title, kind, item_id, raw_input, choices) = match method {
        "item/commandExecution/requestApproval" => {
            let item_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .unwrap_or("command")
                .to_owned();
            let command = params
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_else(|| t("Run command", "执行命令"))
                .to_owned();
            let mut input = serde_json::Map::new();
            input.insert("command".into(), json!(command));
            if let Some(cwd) = params.get("cwd").and_then(Value::as_str) {
                input.insert("cwd".into(), json!(cwd));
            }
            if let Some(reason) = params.get("reason").and_then(Value::as_str) {
                input.insert("reason".into(), json!(reason));
            }
            (
                command,
                ToolKind::Execute,
                item_id,
                Value::Object(input),
                vec![
                    (
                        "accept",
                        t("Allow execution", "允许执行"),
                        PermissionOptionKind::AllowOnce,
                    ),
                    (
                        "acceptForSession",
                        t("Always allow in this session", "本会话持续允许"),
                        PermissionOptionKind::AllowAlways,
                    ),
                    (
                        "decline",
                        t("Deny execution", "拒绝执行"),
                        PermissionOptionKind::RejectOnce,
                    ),
                ],
            )
        }
        "item/fileChange/requestApproval" => {
            let item_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .unwrap_or("file-change")
                .to_owned();
            let mut input = serde_json::Map::new();
            if let Some(reason) = params.get("reason").and_then(Value::as_str) {
                input.insert("reason".into(), json!(reason));
            }
            if let Some(root) = params.get("grantRoot").and_then(Value::as_str) {
                input.insert("grantRoot".into(), json!(root));
            }
            (
                t("Modify workspace files", "修改工作区文件").to_owned(),
                ToolKind::Edit,
                item_id,
                Value::Object(input),
                vec![
                    (
                        "accept",
                        t("Allow edit", "允许修改"),
                        PermissionOptionKind::AllowOnce,
                    ),
                    (
                        "acceptForSession",
                        t("Always allow in this session", "本会话持续允许"),
                        PermissionOptionKind::AllowAlways,
                    ),
                    (
                        "decline",
                        t("Deny edit", "拒绝修改"),
                        PermissionOptionKind::RejectOnce,
                    ),
                ],
            )
        }
        _ => {
            let _ = rpc
                .respond_error(
                    rpc_id,
                    -32601,
                    t(
                        "Client has not implemented this request",
                        "客户端未实现该请求",
                    ),
                )
                .await;
            return;
        }
    };

    let token = Uuid::new_v4();
    let thread_id = {
        let mut st = state.lock().unwrap();
        st.approvals.insert(
            token,
            PendingApproval {
                rpc_id,
                choices: choices.iter().map(|(id, _, _)| (*id).to_owned()).collect(),
            },
        );
        st.thread_id.clone()
    };

    let tool_call = ToolCallUpdate::new(
        ToolCallId::new(item_id),
        ToolCallUpdateFields::new()
            .title(title)
            .kind(kind)
            .raw_input(raw_input),
    );
    let options = choices
        .into_iter()
        .map(|(id, name, kind)| PermissionOption::new(PermissionOptionId::new(id), name, kind))
        .collect();
    let request = RequestPermissionRequest::new(SessionId::new(thread_id), tool_call, options);
    let _ = events.try_send(Event::Permission(token, Box::new(request)));
}

fn parse_token_breakdown(value: &Value) -> Option<acp::TokenBreakdown> {
    let obj = value.as_object()?;
    let get = |key: &str| obj.get(key).and_then(Value::as_u64).unwrap_or(0);
    let input = get("inputTokens");
    let cached_input = get("cachedInputTokens");
    let cache_write = get("cacheWriteInputTokens");
    let output = get("outputTokens");
    let reasoning = get("reasoningOutputTokens");
    let total = get("totalTokens").max(input.saturating_add(output));
    Some(acp::TokenBreakdown {
        total,
        input,
        cached_input,
        cache_write,
        output,
        reasoning,
    })
}

fn parse_codex_token_usage(params: &Value) -> Option<acp::ContextUsage> {
    let usage = params.get("tokenUsage")?;
    let last = usage.get("last").and_then(parse_token_breakdown);
    let total = usage.get("total").and_then(parse_token_breakdown);
    let context_size = usage
        .get("modelContextWindow")
        .and_then(Value::as_u64)
        .filter(|&size| size > 0);
    let context_used = last.as_ref().map(|item| item.total.max(item.input));
    if context_used.is_none() && context_size.is_none() && total.is_none() {
        return None;
    }
    Some(acp::ContextUsage {
        context_used,
        context_size,
        total,
        last,
        cost_amount: None,
        cost_currency: None,
        pending_compact_refresh: false,
    })
}

fn parse_codex_plan_update(params: &Value) -> Option<Plan> {
    let items = params.get("plan").and_then(Value::as_array)?;
    let entries: Vec<PlanEntry> = items
        .iter()
        .filter_map(|item| {
            let content = item
                .get("step")
                .or_else(|| item.get("content"))
                .and_then(Value::as_str)?
                .trim();
            if content.is_empty() {
                return None;
            }
            let status = match item.get("status").and_then(Value::as_str) {
                Some("completed") => PlanEntryStatus::Completed,
                Some("inProgress" | "in_progress") => PlanEntryStatus::InProgress,
                _ => PlanEntryStatus::Pending,
            };
            let priority = match item.get("priority").and_then(Value::as_str) {
                Some("high") => PlanEntryPriority::High,
                Some("low") => PlanEntryPriority::Low,
                _ => PlanEntryPriority::Medium,
            };
            Some(PlanEntry::new(content.to_owned(), priority, status))
        })
        .collect();
    let mut plan = Plan::new(entries);
    if let Some(explanation) = params
        .get("explanation")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut meta = serde_json::Map::new();
        meta.insert("explanation".into(), Value::String(explanation.to_owned()));
        plan = plan.meta(meta);
    }
    Some(plan)
}

fn plan_item_text(item: &Value) -> Option<String> {
    item.get("text")
        .or_else(|| item.get("content"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn notification_matches_thread(params: &Value, state: &Arc<Mutex<State>>) -> bool {
    let current = &state.lock().unwrap().thread_id;
    current.is_empty()
        || params
            .get("threadId")
            .and_then(Value::as_str)
            .is_none_or(|id| id == current)
}

fn handle_notification(
    method: &str,
    params: Value,
    state: &Arc<Mutex<State>>,
    events: &async_channel::Sender<Event>,
) {
    if method == "serverRequest/resolved" {
        let mut state = state.lock().unwrap();
        let request_id = &params["requestId"];
        if params["threadId"].as_str() == Some(state.thread_id.as_str()) {
            state.questions.retain(|token, pending| {
                let resolved = pending.rpc_id == *request_id;
                if resolved {
                    let _ = events.try_send(Event::QuestionClosed(*token));
                }
                !resolved
            });
        }
        state.approvals.retain(|token, pending| {
            let resolved = pending.rpc_id == *request_id;
            if resolved {
                let _ = events.try_send(Event::PermissionClosed(*token));
            }
            !resolved
        });
        return;
    }

    if !notification_matches_thread(&params, state) {
        return;
    }

    match method {
        "thread/tokenUsage/updated" => {
            if let Some(usage) = parse_codex_token_usage(&params) {
                let _ = events.try_send(Event::Usage(usage));
            }
        }
        "turn/plan/updated" => {
            if let Some(plan) = parse_codex_plan_update(&params) {
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::Plan(plan))));
            }
        }
        "item/plan/delta" => {
            if let (Some(item_id), Some(delta)) = (
                params.get("itemId").and_then(Value::as_str),
                params.get("delta").and_then(Value::as_str),
            ) && !delta.is_empty()
            {
                let aggregated = {
                    let mut st = state.lock().unwrap();
                    let buf = st.plan_deltas.entry(item_id.to_owned()).or_default();
                    buf.push_str(delta);
                    if buf.len() > 64_000 {
                        let cut = buf.len() - 64_000;
                        let start = buf.ceil_char_boundary(cut);
                        buf.drain(..start);
                    }
                    buf.clone()
                };
                let update =
                    PlanUpdate::new(PlanUpdateContent::markdown(item_id.to_owned(), aggregated));
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::PlanUpdate(update))));
            }
        }
        "error" | "turn/error" | "codex/event/error" => {
            let raw_message = params
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(Value::as_str)
                .or_else(|| params.get("message").and_then(Value::as_str))
                .unwrap_or_else(|| t("Codex service returned an error", "Codex 服务返回错误"));
            let message = command::redact_sensitive_text(raw_message.trim());
            let will_retry = params
                .get("willRetry")
                .or_else(|| params.get("will_retry"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if will_retry {
                let notice = crate::tf!(
                    "\n[Codex encountered a temporary error, retrying: {message}]\n",
                    "\n[Codex 出现临时错误，正在重试：{message}]\n"
                );
                let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(notice)));
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentThoughtChunk(
                    chunk,
                ))));
            } else {
                let stale: Vec<Uuid> = {
                    let mut st = state.lock().unwrap();
                    st.turn_id = None;
                    st.questions.clear();
                    st.approvals.drain().map(|(token, _)| token).collect()
                };
                for token in stale {
                    let _ = events.try_send(Event::PermissionClosed(token));
                }
                let _ = events.try_send(Event::PromptError(message));
            }
        }
        "turn/started" => {
            if let Some(id) = params
                .get("turn")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
            {
                state.lock().unwrap().turn_id = Some(id.to_owned());
            }
        }
        "turn/completed" => {
            let turn = params.get("turn");
            let completed_id = turn.and_then(|t| t.get("id")).and_then(Value::as_str);
            let stale: Vec<Uuid> = {
                let mut st = state.lock().unwrap();
                if matches!(
                    (st.turn_id.as_deref(), completed_id),
                    (Some(active), Some(completed)) if active != completed
                ) {
                    return;
                }
                st.turn_id = None;
                st.questions.clear();
                st.approvals.drain().map(|(token, _)| token).collect()
            };
            for token in stale {
                let _ = events.try_send(Event::PermissionClosed(token));
            }
            let status = turn
                .and_then(|t| t.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("completed");
            match status {
                "interrupted" => {
                    let _ = events.try_send(Event::End(StopReason::Cancelled));
                }
                "failed" => {
                    let message = turn
                        .and_then(|t| t.get("error"))
                        .and_then(|e| e.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or_else(|| t("Codex turn execution failed", "Codex 本轮执行失败"))
                        .to_owned();
                    let _ = events.try_send(Event::PromptError(message));
                }
                _ => {
                    let _ = events.try_send(Event::End(StopReason::EndTurn));
                }
            }
        }
        "item/agentMessage/delta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str)
                && !delta.is_empty()
            {
                let item_id = params
                    .get("itemId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(id) = &item_id {
                    state.lock().unwrap().streamed_items.insert(id.clone());
                }
                let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(delta)));
                chunk.message_id = item_id.map(Into::into);
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
                    chunk,
                ))));
            }
        }
        "item/reasoning/summaryPartAdded" => {
            if params
                .get("summaryIndex")
                .and_then(Value::as_u64)
                .is_some_and(|idx| idx > 0)
            {
                let item_id = params
                    .get("itemId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new("\n\n")));
                chunk.message_id = item_id.map(Into::into);
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentThoughtChunk(
                    chunk,
                ))));
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str)
                && !delta.is_empty()
            {
                let item_id = params
                    .get("itemId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(id) = &item_id {
                    state.lock().unwrap().streamed_items.insert(id.clone());
                }
                let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(delta)));
                chunk.message_id = item_id.map(Into::into);
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentThoughtChunk(
                    chunk,
                ))));
            }
        }
        "item/commandExecution/outputDelta" => {
            if let (Some(item_id), Some(delta)) = (
                params.get("itemId").and_then(Value::as_str),
                params.get("delta").and_then(Value::as_str),
            ) {
                let aggregated = {
                    let mut st = state.lock().unwrap();
                    let buf = st.tool_outputs.entry(item_id.to_owned()).or_default();
                    buf.push_str(delta);
                    if buf.len() > 24_000 {
                        let cut = buf.len() - 24_000;
                        let start = buf.ceil_char_boundary(cut);
                        buf.drain(..start);
                    }
                    buf.clone()
                };
                let update = ToolCallUpdate::new(
                    ToolCallId::new(item_id),
                    ToolCallUpdateFields::new()
                        .content(vec![ToolCallContent::Content(Content::new(aggregated))]),
                );
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                    update,
                ))));
            }
        }
        "item/started" => {
            if let Some(item) = params.get("item")
                && let Some(call) = tool_call_from_item(item, ToolCallStatus::InProgress)
            {
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCall(call))));
            }
        }
        "item/completed" => {
            if let Some(item) = params.get("item") {
                handle_completed_item(item, state, events);
            }
        }
        _ => {}
    }
}

fn handle_completed_item(
    item: &Value,
    state: &Arc<Mutex<State>>,
    events: &async_channel::Sender<Event>,
) {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or_default();
    let item_id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    match kind {
        "agentMessage" => {
            let already = state.lock().unwrap().streamed_items.contains(&item_id);
            if !already
                && let Some(text) = item.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
                if !item_id.is_empty() {
                    chunk.message_id = Some(item_id.into());
                }
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
                    chunk,
                ))));
            }
        }
        "reasoning" => {
            let already = state.lock().unwrap().streamed_items.contains(&item_id);
            if !already {
                let text = reasoning_text(item);
                if !text.is_empty() {
                    let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
                    if !item_id.is_empty() {
                        chunk.message_id = Some(item_id.into());
                    }
                    let _ = events.try_send(Event::Update(Box::new(
                        SessionUpdate::AgentThoughtChunk(chunk),
                    )));
                }
            }
        }
        "plan" => {
            if !item_id.is_empty() {
                state.lock().unwrap().plan_deltas.remove(&item_id);
            }
            if let Some(text) = plan_item_text(item) {
                let plan_id = if item_id.is_empty() {
                    "codex-plan".to_owned()
                } else {
                    item_id
                };
                let update = PlanUpdate::new(PlanUpdateContent::markdown(plan_id, text));
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::PlanUpdate(update))));
            }
        }
        "contextCompaction" => {
            if let Some(update) = tool_update_from_completed_item(item) {
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                    update,
                ))));
            }
            let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(
                acp::compact_completed_message(),
            )));
            let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
                chunk,
            ))));
        }
        "exitedReviewMode" => {
            if let Some(update) = tool_update_from_completed_item(item) {
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                    update,
                ))));
            }
            let streamed_any = !state.lock().unwrap().streamed_items.is_empty();
            if !streamed_any
                && let Some(review) = item
                    .get("review")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
            {
                let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(review)));
                if !item_id.is_empty() {
                    chunk.message_id = Some(item_id.into());
                }
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
                    chunk,
                ))));
            }
        }
        _ => {
            if let Some(update) = tool_update_from_completed_item(item) {
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                    update,
                ))));
            }
        }
    }
}

fn replay_turn(turn: &Value, events: &async_channel::Sender<Event>) {
    let Some(items) = turn.get("items").and_then(Value::as_array) else {
        return;
    };
    let has_agent_message = items.iter().any(|item| {
        item.get("type").and_then(Value::as_str) == Some("agentMessage")
            && item
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
    });
    for item in items {
        replay_item(item, events);
        if !has_agent_message
            && item.get("type").and_then(Value::as_str) == Some("exitedReviewMode")
            && let Some(review) = item
                .get("review")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
        {
            let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(review)));
            chunk.message_id = item
                .get("id")
                .and_then(Value::as_str)
                .map(|id| id.to_owned().into());
            let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
                chunk,
            ))));
        }
    }
    let last_reply = items.iter().rev().find(|item| {
        item.get("type").and_then(Value::as_str) == Some("agentMessage")
            && item
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
    });
    if let Some(id) = last_reply
        .and_then(|item| item.get("id"))
        .and_then(Value::as_str)
    {
        let _ = events.try_send(Event::HistoryReply {
            id: id.to_owned(),
            completed_at: turn
                .get("completedAt")
                .and_then(Value::as_i64)
                .and_then(chrono::DateTime::from_timestamp_secs),
            elapsed: turn
                .get("durationMs")
                .and_then(Value::as_u64)
                .map(Duration::from_millis),
        });
    }
}

fn build_codex_user_input(text: &str, attachments: &Attachments) -> Vec<Value> {
    let mut input = Vec::with_capacity(attachments.images.len() + 1);
    let text = attachments.prompt_text(text);
    if !text.is_empty() || attachments.images.is_empty() {
        input.push(json!({
            "type": "text",
            "text": text,
            "text_elements": [],
        }));
    }
    for image in &attachments.images {
        input.push(json!({
            "type": "image",
            "url": format!("data:{};base64,{}", image.mime_type, image.data),
        }));
    }
    input
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CodexCustomPrompt {
    name: String,
    description: String,
    body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CodexReviewTarget {
    UncommittedChanges,
    BaseBranch(String),
    Commit(String),
    Custom(String),
}

impl CodexReviewTarget {
    fn to_json(&self) -> Value {
        match self {
            Self::UncommittedChanges => json!({"type": "uncommittedChanges"}),
            Self::BaseBranch(branch) => json!({"type": "baseBranch", "branch": branch}),
            Self::Commit(sha) => json!({"type": "commit", "sha": sha}),
            Self::Custom(instructions) => json!({"type": "custom", "instructions": instructions}),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CodexGoalAction {
    Get,
    Clear,
    Pause,
    Resume,
    Set(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CodexSlashCommand {
    Compact,
    Review(CodexReviewTarget),
    Goal(CodexGoalAction),
    Shell(String),
    Status,
    Mcp,
    CustomPrompt { body: String, args: String },
}

fn tagged_command(
    name: impl Into<String>,
    description: impl Into<String>,
    kind: &str,
) -> AvailableCommand {
    let mut meta = serde_json::Map::new();
    meta.insert("kind".to_owned(), json!(kind));
    AvailableCommand::new(name, description).meta(meta)
}

fn codex_builtin_commands() -> Vec<AvailableCommand> {
    vec![
        tagged_command(
            "compact",
            t(
                "Compact current Codex session context to free up window space",
                "压缩当前 Codex 会话上下文以释放窗口空间",
            ),
            "command",
        ),
        tagged_command(
            "review",
            t(
                "Use Codex native code review (reviews uncommitted changes by default; supports branch <name> / commit <sha> / custom instructions)",
                "使用 Codex 原生代码审查（默认审查未提交改动，支持 branch <分支> / commit <sha> / 自定义说明）",
            ),
            "command",
        ),
        tagged_command(
            "goal",
            t(
                "View, set, or clear the current Codex session goal (/goal [goal | pause | resume | clear])",
                "查看、设置或清除当前 Codex 会话目标（/goal [目标 | pause | resume | clear]）",
            ),
            "command",
        ),
        tagged_command(
            "shell",
            t(
                "Run a shell command in the current workspace and add its output to Codex context (/shell <command>)",
                "在当前工作区执行 Shell 命令并将输出加入 Codex 上下文（/shell <命令>）",
            ),
            "command",
        ),
        tagged_command(
            "status",
            t(
                "View current Codex session status (model, reasoning effort, goal, and MCP)",
                "查看当前 Codex 会话状态（模型、推理等级、目标与 MCP）",
            ),
            "command",
        ),
        tagged_command(
            "mcp",
            t(
                "View loaded MCP servers and tool status in the current Codex session",
                "查看当前 Codex 会话已加载的 MCP 服务器与工具状态",
            ),
            "command",
        ),
    ]
}

fn codex_home_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CODEX_HOME")
        && !dir.trim().is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    std::env::home_dir().map(|home| home.join(".codex"))
}

fn parse_custom_prompt_markdown(name: String, raw: &str) -> Option<CodexCustomPrompt> {
    let normalized = raw.replace("\r\n", "\n");
    let mut description = String::new();
    let mut body = normalized.as_str();
    if let Some(after_open) = normalized.strip_prefix("---\n")
        && let Some(end) = after_open.find("\n---\n")
    {
        let frontmatter = &after_open[..end];
        for line in frontmatter.lines() {
            if let Some(rest) = line.trim().strip_prefix("description:") {
                description = rest.trim().trim_matches('"').trim_matches('\'').to_owned();
            }
        }
        body = &after_open[end + "\n---\n".len()..];
    }
    let body = body.trim().to_owned();
    if body.is_empty() {
        return None;
    }
    if description.is_empty() {
        description = body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_else(|| t("Custom Codex prompt", "自定义 Codex 提示词"))
            .trim_start_matches('#')
            .trim()
            .chars()
            .take(80)
            .collect();
    }
    Some(CodexCustomPrompt {
        name,
        description,
        body,
    })
}

fn load_codex_custom_prompts_from(dir: &std::path::Path) -> Vec<CodexCustomPrompt> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut prompts = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file()
            || !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        let Some(stem) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(prompt) = parse_custom_prompt_markdown(stem.to_owned(), &raw) {
            prompts.push(prompt);
        }
    }
    prompts.sort_by_key(|prompt| prompt.name.to_lowercase());
    prompts
}

fn load_codex_custom_prompts() -> Vec<CodexCustomPrompt> {
    codex_home_dir()
        .map(|home| load_codex_custom_prompts_from(&home.join("prompts")))
        .unwrap_or_default()
}

fn expand_custom_prompt(body: &str, args: &str) -> String {
    let args = args.trim();
    if body.contains("$ARGUMENTS") {
        body.replace("$ARGUMENTS", args)
    } else if args.is_empty() {
        body.to_owned()
    } else {
        format!("{body}\n\n{args}")
    }
}

fn build_codex_available_commands(
    skills: Option<&Value>,
    custom_prompts: &[CodexCustomPrompt],
) -> Vec<AvailableCommand> {
    let mut seen = HashSet::new();
    let mut commands = Vec::new();
    for cmd in codex_builtin_commands() {
        if seen.insert(cmd.name.to_lowercase()) {
            commands.push(cmd);
        }
    }
    for prompt in custom_prompts {
        if seen.insert(prompt.name.to_lowercase()) {
            commands.push(tagged_command(
                prompt.name.clone(),
                prompt.description.clone(),
                "prompt",
            ));
        }
    }
    if let Some(skills_val) = skills {
        for skill in parse_skill_commands(skills_val) {
            if seen.insert(skill.name.to_lowercase()) {
                commands.push(skill);
            }
        }
    }
    commands
}

fn parse_codex_slash_command(
    text: &str,
    custom_prompts: &[CodexCustomPrompt],
) -> Option<CodexSlashCommand> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    let (name_raw, args_raw) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    let name = name_raw.to_ascii_lowercase();
    match name.as_str() {
        "compact" if args_raw.is_empty() => Some(CodexSlashCommand::Compact),
        "review" => {
            let target = if args_raw.is_empty() {
                CodexReviewTarget::UncommittedChanges
            } else if let Some(branch) = args_raw
                .strip_prefix("branch ")
                .or_else(|| args_raw.strip_prefix("base "))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                CodexReviewTarget::BaseBranch(branch.to_owned())
            } else if let Some(sha) = args_raw
                .strip_prefix("commit ")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                CodexReviewTarget::Commit(sha.to_owned())
            } else {
                CodexReviewTarget::Custom(args_raw.to_owned())
            };
            Some(CodexSlashCommand::Review(target))
        }
        "goal" => {
            let action = if args_raw.is_empty() {
                CodexGoalAction::Get
            } else {
                match args_raw.to_ascii_lowercase().as_str() {
                    "clear" | "off" | "reset" => CodexGoalAction::Clear,
                    "pause" => CodexGoalAction::Pause,
                    "resume" | "active" => CodexGoalAction::Resume,
                    _ => CodexGoalAction::Set(args_raw.to_owned()),
                }
            };
            Some(CodexSlashCommand::Goal(action))
        }
        "shell" => Some(CodexSlashCommand::Shell(args_raw.to_owned())),
        "status" if args_raw.is_empty() => Some(CodexSlashCommand::Status),
        "mcp" if args_raw.is_empty() => Some(CodexSlashCommand::Mcp),
        _ => custom_prompts
            .iter()
            .find(|prompt| prompt.name.eq_ignore_ascii_case(name_raw))
            .map(|prompt| CodexSlashCommand::CustomPrompt {
                body: prompt.body.clone(),
                args: args_raw.to_owned(),
            }),
    }
}

fn has_attachments(attachments: &Attachments) -> bool {
    !attachments.files.is_empty()
        || !attachments.images.is_empty()
        || !attachments.contexts.is_empty()
}

fn clear_turn_buffers(state: &Arc<Mutex<State>>) {
    let mut st = state.lock().unwrap();
    st.turn_id = None;
    st.streamed_items.clear();
    st.tool_outputs.clear();
    st.plan_deltas.clear();
}

fn emit_instant_reply(events: &async_channel::Sender<Event>, text: String) {
    let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
    let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
        chunk,
    ))));
    let _ = events.try_send(Event::End(StopReason::EndTurn));
}

fn goal_status_label(status: &str) -> &str {
    match status {
        "active" => t("Active", "进行中"),
        "paused" => t("Paused", "已暂停"),
        "blocked" => t("Blocked", "阻塞中"),
        "usageLimited" => t("Usage limited", "受额度限制"),
        "budgetLimited" => t("Budget limited", "受预算限制"),
        "complete" => t("Completed", "已完成"),
        other => other,
    }
}

fn format_goal_summary(goal: &Value) -> Option<String> {
    let obj = goal
        .get("goal")
        .filter(|v| v.is_object())
        .or_else(|| goal.get("objective").is_some().then_some(goal))?;
    let objective = obj
        .get("objective")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .map(goal_status_label)
        .unwrap_or_else(|| t("Active", "进行中"));
    let tokens = obj.get("tokensUsed").and_then(Value::as_u64);
    let budget = obj.get("tokenBudget").and_then(Value::as_u64);
    let mut out = crate::tf!(
        "**Current Session Goal** ({status})\n\n{objective}",
        "**当前会话目标**（{status}）\n\n{objective}"
    );
    if let Some(used) = tokens {
        if let Some(limit) = budget {
            out.push_str(&crate::tf!(
                "\n\n- Token usage: {used} / {limit}",
                "\n\n- Token 消耗：{used} / {limit}"
            ));
        } else if used > 0 {
            out.push_str(&crate::tf!(
                "\n\n- Token usage: {used}",
                "\n\n- Token 消耗：{used}"
            ));
        }
    }
    Some(out)
}

async fn execute_codex_goal_command(
    rpc: &Rpc,
    thread_id: &str,
    action: CodexGoalAction,
) -> Result<String> {
    match action {
        CodexGoalAction::Get => {
            let val = rpc
                .request(
                    "thread/goal/get",
                    json!({"threadId": thread_id}),
                    Duration::from_secs(10),
                )
                .await?;
            Ok(format_goal_summary(&val).unwrap_or_else(|| {
                t(
                    "No goal is set for the current session.\n\nUse `/goal <goal description>` to set one, or `/goal clear` to clear it.",
                    "当前会话尚未设置目标。\n\n使用 `/goal <目标描述>` 设置目标，或 `/goal clear` 清除目标。",
                )
                .to_owned()
            }))
        }
        CodexGoalAction::Clear => {
            rpc.request(
                "thread/goal/clear",
                json!({"threadId": thread_id, "origin": "user"}),
                Duration::from_secs(10),
            )
            .await?;
            Ok(t("Cleared the current session goal.", "已清除当前会话目标。").to_owned())
        }
        CodexGoalAction::Pause => {
            rpc.request(
                "thread/goal/set",
                json!({"threadId": thread_id, "status": "paused", "origin": "user"}),
                Duration::from_secs(10),
            )
            .await?;
            Ok(t("Paused the current session goal.", "已暂停当前会话目标。").to_owned())
        }
        CodexGoalAction::Resume => {
            rpc.request(
                "thread/goal/set",
                json!({"threadId": thread_id, "status": "active", "origin": "user"}),
                Duration::from_secs(10),
            )
            .await?;
            Ok(t("Resumed the current session goal.", "已恢复当前会话目标。").to_owned())
        }
        CodexGoalAction::Set(objective) => {
            let val = rpc
                .request(
                    "thread/goal/set",
                    json!({
                        "threadId": thread_id,
                        "objective": objective,
                        "status": "active",
                        "origin": "user",
                    }),
                    Duration::from_secs(10),
                )
                .await?;
            Ok(format_goal_summary(&val).unwrap_or_else(|| {
                crate::tf!(
                    "Set current session goal: {objective}",
                    "已设置当前会话目标：{objective}"
                )
            }))
        }
    }
}

fn format_codex_mcp_reply(value: &Value) -> String {
    let servers = value
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if servers.is_empty() {
        return t(
            "No MCP servers are loaded in the current Codex session.",
            "当前 Codex 会话未加载任何 MCP 服务器。",
        )
        .to_owned();
    }
    let mut lines = vec![crate::tf!(
        "**Codex MCP Servers ({})**\n",
        "**Codex MCP 服务器（{} 个）**\n",
        servers.len()
    )];
    for server in servers {
        let name = server
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let auth = server
            .get("authStatus")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let tool_count = server
            .get("tools")
            .and_then(Value::as_object)
            .map(|m| m.len())
            .or_else(|| server.get("tools").and_then(Value::as_array).map(Vec::len))
            .unwrap_or(0);
        let resource_count = server
            .get("resources")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        lines.push(crate::tf!(
            "- `{name}` · {tool_count} tools · {resource_count} resources · Auth: `{auth}`",
            "- `{name}` · 工具 {tool_count} 个 · 资源 {resource_count} 个 · 认证状态：`{auth}`"
        ));
    }
    lines.join("\n")
}

#[allow(clippy::too_many_arguments)]
fn format_codex_status_reply(
    thread_id: &str,
    cwd: &str,
    model: &str,
    effort: Option<&str>,
    tier: &str,
    mode_label: &str,
    goal: Option<&Value>,
    mcp: Option<&Value>,
) -> String {
    let effort_label = effort.unwrap_or_else(|| t("Default", "默认"));
    let tier_label = if tier == "fast" {
        t("Fast", "快速")
    } else {
        t("Standard", "标准")
    };
    let mcp_count = mcp
        .and_then(|v| v.get("data"))
        .and_then(Value::as_array)
        .map(Vec::len);
    let mut lines = vec![
        t("**Codex Session Status**\n", "**Codex 会话状态**\n").to_owned(),
        crate::tf!("- Model: `{model}`", "- 模型：`{model}`"),
        crate::tf!(
            "- Reasoning effort: `{effort_label}` · Service tier: {tier_label}",
            "- 推理强度：`{effort_label}` · 服务档位：{tier_label}"
        ),
        crate::tf!(
            "- Permission mode: {mode_label}",
            "- 权限模式：{mode_label}"
        ),
        crate::tf!("- Thread ID: `{thread_id}`", "- 线程 ID：`{thread_id}`"),
        crate::tf!("- Working directory: `{cwd}`", "- 工作目录：`{cwd}`"),
    ];
    if let Some(count) = mcp_count {
        lines.push(crate::tf!(
            "- MCP servers: {count} (run `/mcp` for details)",
            "- MCP 服务器：{count} 个（输入 `/mcp` 查看详情）"
        ));
    }
    if let Some(summary) = goal.and_then(format_goal_summary) {
        lines.push(String::new());
        lines.push(summary);
    }
    lines.join("\n")
}

fn parse_skill_commands(value: &Value) -> Vec<AvailableCommand> {
    let mut seen = HashSet::new();
    let mut commands = Vec::new();
    let Some(entries) = value.get("data").and_then(Value::as_array) else {
        return commands;
    };
    for entry in entries {
        let Some(skills) = entry.get("skills").and_then(Value::as_array) else {
            continue;
        };
        for skill in skills {
            if skill.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let Some(name) = skill
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            else {
                continue;
            };
            if !seen.insert(name.to_owned()) {
                continue;
            }
            let description = skill
                .get("shortDescription")
                .and_then(Value::as_str)
                .or_else(|| skill.get("description").and_then(Value::as_str))
                .unwrap_or("")
                .trim();
            commands.push(tagged_command(
                name.to_owned(),
                description.to_owned(),
                "skill",
            ));
        }
    }
    commands
}

fn replay_item(item: &Value, events: &async_channel::Sender<Event>) {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or_default();
    let item_id = item.get("id").and_then(Value::as_str).map(str::to_owned);
    match kind {
        "userMessage" => {
            let mut text_parts = Vec::new();
            let mut images = Vec::new();
            let mut unresolved_images = 0usize;
            if let Some(parts) = item.get("content").and_then(Value::as_array) {
                for part in parts {
                    match part.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = part.get("text").and_then(Value::as_str) {
                                text_parts.push(t);
                            }
                        }
                        Some("image") => {
                            if let Some(image) = part
                                .get("url")
                                .and_then(Value::as_str)
                                .and_then(parse_data_url_image)
                            {
                                images.push(image);
                            } else {
                                unresolved_images += 1;
                            }
                        }
                        Some("localImage") => {
                            if let Some(image) = part
                                .get("path")
                                .and_then(Value::as_str)
                                .and_then(load_local_image_content)
                            {
                                images.push(image);
                            } else {
                                unresolved_images += 1;
                            }
                        }
                        _ => {}
                    }
                }
            }
            let mut text = text_parts.join("\n");
            if unresolved_images > 0 && text.trim().is_empty() && images.is_empty() {
                text = crate::tf!(
                    "[{unresolved_images} image(s) attached]",
                    "[已附带 {unresolved_images} 张图片]"
                );
            } else if unresolved_images > 0 {
                text = crate::tf!(
                    "[{unresolved_images} image(s) attached]\n{text}",
                    "[已附带 {unresolved_images} 张图片]\n{text}"
                );
            }
            if !text.is_empty() {
                let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
                chunk.message_id = item_id.clone().map(Into::into);
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::UserMessageChunk(
                    chunk,
                ))));
            }
            for image in images {
                let mut chunk = ContentChunk::new(ContentBlock::Image(image));
                chunk.message_id = item_id.clone().map(Into::into);
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::UserMessageChunk(
                    chunk,
                ))));
            }
        }
        "agentMessage" => {
            if let Some(text) = item.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
                chunk.message_id = item_id.map(Into::into);
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
                    chunk,
                ))));
            }
        }
        "reasoning" => {
            let text = reasoning_text(item);
            if !text.is_empty() {
                let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
                chunk.message_id = item_id.map(Into::into);
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentThoughtChunk(
                    chunk,
                ))));
            }
        }
        "plan" => {
            if let Some(text) = plan_item_text(item) {
                let plan_id = item_id.unwrap_or_else(|| "codex-plan".to_owned());
                let update = PlanUpdate::new(PlanUpdateContent::markdown(plan_id, text));
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::PlanUpdate(update))));
            }
        }
        "contextCompaction" => {
            let status = item_status(item);
            if let Some(call) = tool_call_from_item(item, status) {
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCall(call))));
            }
            if let Some(update) = tool_update_from_completed_item(item) {
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                    update,
                ))));
            }
            if status == ToolCallStatus::Completed {
                let mut chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(
                    acp::compact_completed_message(),
                )));
                chunk.message_id = item_id.map(|id| format!("{id}-done").into());
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
                    chunk,
                ))));
            }
        }
        _ => {
            if let Some(call) = tool_call_from_item(item, item_status(item)) {
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCall(call))));
            }
            if !matches!(
                kind,
                "mcpToolCall" | "collabAgentToolCall" | "subAgentActivity"
            ) && let Some(update) = tool_update_from_completed_item(item)
            {
                let _ = events.try_send(Event::Update(Box::new(SessionUpdate::ToolCallUpdate(
                    update,
                ))));
            }
        }
    }
}

fn parse_data_url_image(url: &str) -> Option<ImageContent> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?.trim();
    if !mime.starts_with("image/") || data.trim().is_empty() {
        return None;
    }
    Some(ImageContent::new(data.trim().to_owned(), mime.to_owned()))
}

fn load_local_image_content(path: &str) -> Option<ImageContent> {
    const MAX_BYTES: u64 = 20 * 1024 * 1024;
    let path = std::path::Path::new(path);
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let format = image::ImageFormat::from_path(path).ok()?;
    let bytes = std::fs::read(path).ok()?;
    Some(ImageContent::new(
        encode_base64(&bytes),
        format.to_mime_type().to_owned(),
    ))
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn reasoning_text(item: &Value) -> String {
    for field in ["summary", "content"] {
        if let Some(arr) = item.get(field).and_then(Value::as_array) {
            let joined = arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !joined.is_empty() {
                return joined;
            }
        }
    }
    String::new()
}

fn item_status(item: &Value) -> ToolCallStatus {
    match item.get("status").and_then(Value::as_str) {
        Some("completed") => ToolCallStatus::Completed,
        Some("failed" | "declined" | "interrupted") => ToolCallStatus::Failed,
        Some("inProgress") => ToolCallStatus::InProgress,
        _ => ToolCallStatus::Completed,
    }
}

fn tool_call_from_item(item: &Value, status: ToolCallStatus) -> Option<ToolCall> {
    let kind = item.get("type").and_then(Value::as_str)?;
    let id = item.get("id").and_then(Value::as_str)?.to_owned();
    match kind {
        "collabAgentToolCall" | "subAgentActivity" => {
            let action = match item["tool"].as_str().or_else(|| item["kind"].as_str()) {
                Some("spawnAgent" | "started") => t("Start", "启动"),
                Some("sendInput" | "sendMessage" | "interacted") => t("Send message", "发送消息"),
                Some("followupTask") => t("Follow-up task", "追加任务"),
                Some("resumeAgent") => t("Resume", "恢复"),
                Some("wait") => t("Wait for result", "等待结果"),
                Some("closeAgent") => t("Close", "关闭"),
                Some("listAgents") => t("List agents", "查看列表"),
                Some("interruptAgent" | "interrupted") => t("Interrupt", "中断"),
                Some("completed") => t("Completed", "完成"),
                _ => t("Run task", "执行任务"),
            };
            let mut title = action.to_owned();
            for key in ["agentPath", "model"] {
                if let Some(value) = item[key].as_str().filter(|v| !v.is_empty()) {
                    title.push_str(" · ");
                    title.push_str(value);
                }
            }
            let mut call = ToolCall::new(id, title)
                .name("codex/subagent".to_owned())
                .status(status);
            let mut input = serde_json::Map::new();
            for key in ["prompt", "model", "agentPath", "agentThreadId", "kind"] {
                if let Some(value) = item[key].as_str().filter(|s| !s.is_empty()) {
                    input.insert(key.to_owned(), json!(value));
                }
            }
            if !input.is_empty() {
                call = call.raw_input(Value::Object(input));
            }
            if let Some(states) = item["agentsStates"].as_object().filter(|v| !v.is_empty()) {
                call = call.raw_output(json!(states));
            }
            Some(call)
        }
        "commandExecution" => {
            let command = item
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_else(|| t("Run command", "执行命令"))
                .to_owned();
            let mut input = serde_json::Map::new();
            input.insert("command".into(), json!(command));
            if let Some(cwd) = item.get("cwd").and_then(Value::as_str) {
                input.insert("cwd".into(), json!(cwd));
            }
            Some(
                ToolCall::new(id, command)
                    .kind(ToolKind::Execute)
                    .status(status)
                    .raw_input(Value::Object(input)),
            )
        }
        "fileChange" => {
            let paths = file_change_paths(item);
            let title = if paths.is_empty() {
                t("File changes", "文件变更").to_owned()
            } else {
                crate::tf!("Edit {}", "修改 {}", paths.join(" · "))
            };
            let locations: Vec<ToolCallLocation> = paths
                .into_iter()
                .map(|p| ToolCallLocation::new(PathBuf::from(p)))
                .collect();
            Some(
                ToolCall::new(id, title)
                    .kind(ToolKind::Edit)
                    .status(status)
                    .locations(locations),
            )
        }
        "mcpToolCall" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("call");
            let mut call = ToolCall::new(id, format!("{server} / {tool}"))
                .kind(ToolKind::Other)
                .status(status);
            if server == "yi-code" {
                call = call.name(tool.to_owned());
            }
            if let Some(args) = item.get("arguments") {
                call = call.raw_input(args.clone());
            }
            if let Some(output) = item
                .get("error")
                .filter(|value| !value.is_null())
                .or_else(|| item.get("result").filter(|value| !value.is_null()))
            {
                call = call.raw_output(output.clone());
            }
            Some(call)
        }
        "webSearch" => {
            let query = item
                .get("query")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| t("Web search", "网页搜索"))
                .to_owned();
            Some(
                ToolCall::new(id, query)
                    .kind(ToolKind::Search)
                    .status(status),
            )
        }
        "contextCompaction" => Some(
            ToolCall::new(id, acp::compact_tool_title())
                .kind(ToolKind::Other)
                .status(status),
        ),
        "enteredReviewMode" => {
            let target = item
                .get("review")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let title = match target {
                Some(label) => {
                    crate::tf!("Start code review · {label}", "开始代码审查 · {label}")
                }
                None => t("Start code review", "开始代码审查").to_owned(),
            };
            Some(ToolCall::new(id, title).kind(ToolKind::Read).status(status))
        }
        "exitedReviewMode" => Some(
            ToolCall::new(id, t("Code review completed", "完成代码审查"))
                .kind(ToolKind::Read)
                .status(status),
        ),
        _ => None,
    }
}

fn tool_update_from_completed_item(item: &Value) -> Option<ToolCallUpdate> {
    let kind = item.get("type").and_then(Value::as_str)?;
    let id = item.get("id").and_then(Value::as_str)?.to_owned();
    let status = item_status(item);
    match kind {
        "commandExecution" => {
            let mut fields = ToolCallUpdateFields::new().status(status);
            let output = item
                .get("aggregatedOutput")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let exit = item.get("exitCode").and_then(Value::as_i64);
            let summary = match (output.is_empty(), exit) {
                (false, Some(code)) if code != 0 => {
                    crate::tf!("{output}\n[exit code {code}]", "{output}\n[退出码 {code}]")
                }
                (false, _) => output.to_owned(),
                (true, Some(code)) => crate::tf!("[exit code {code}]", "[退出码 {code}]"),
                (true, None) => String::new(),
            };
            if !summary.is_empty() {
                fields = fields.content(vec![ToolCallContent::Content(Content::new(summary))]);
            }
            Some(ToolCallUpdate::new(ToolCallId::new(id), fields))
        }
        "fileChange" => {
            let mut fields = ToolCallUpdateFields::new().status(status);
            let paths = file_change_paths(item);
            if !paths.is_empty() {
                fields = fields.locations(
                    paths
                        .into_iter()
                        .map(|p| ToolCallLocation::new(PathBuf::from(p)))
                        .collect::<Vec<_>>(),
                );
            }
            let diffs = file_change_diffs(item);
            if !diffs.is_empty() {
                fields = fields.content(
                    diffs
                        .into_iter()
                        .map(|d| ToolCallContent::Content(Content::new(d)))
                        .collect::<Vec<_>>(),
                );
            }
            Some(ToolCallUpdate::new(ToolCallId::new(id), fields))
        }
        "mcpToolCall" | "collabAgentToolCall" | "subAgentActivity" => {
            tool_call_from_item(item, status).map(Into::into)
        }
        "contextCompaction" | "enteredReviewMode" | "exitedReviewMode" => {
            Some(ToolCallUpdate::new(
                ToolCallId::new(id),
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            ))
        }
        "webSearch" => Some(ToolCallUpdate::new(
            ToolCallId::new(id),
            ToolCallUpdateFields::new().status(status),
        )),
        _ => None,
    }
}

fn file_change_paths(item: &Value) -> Vec<String> {
    item.get("changes")
        .and_then(Value::as_array)
        .map(|changes| {
            changes
                .iter()
                .filter_map(|c| c.get("path").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn file_change_diffs(item: &Value) -> Vec<String> {
    item.get("changes")
        .and_then(Value::as_array)
        .map(|changes| {
            changes
                .iter()
                .filter_map(|c| {
                    let diff = c.get("diff").and_then(Value::as_str)?;
                    if diff.is_empty() {
                        return None;
                    }
                    let path = c.get("path").and_then(Value::as_str).unwrap_or_default();
                    if path.is_empty() || diff.starts_with("diff ") || diff.starts_with("--- ") {
                        Some(diff.to_owned())
                    } else {
                        Some(format!("--- {path}\n{diff}"))
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_overrides_target_individual_servers_and_preserve_arguments() {
        let builtin = json!({"command": r"C:\yi tools\yi.exe", "args": ["mcp"], "env": {"YI_CODE_SESSION_ID":"chat-42"}});
        let reports = json!({"command":"node", "args":["a b"], "env":{"DIR":"C:\\数据目录\\\"引号\"\n\u{7f}"}});
        let config = mcp_config(&[
            (
                "yi-code".into(),
                serde_json::from_value(builtin.clone()).unwrap(),
            ),
            (
                "reports".into(),
                serde_json::from_value(reports.clone()).unwrap(),
            ),
            (
                "docs".into(),
                crate::extensions::Transport::Http {
                    url: "https://example.org/mcp".into(),
                    headers: [("X-Test".into(), "yes".into())].into(),
                },
            ),
        ]);
        assert_eq!(
            config,
            json!({
                "mcp_servers.yi-code": builtin,
                "mcp_servers.reports": reports,
                "mcp_servers.docs": {"url":"https://example.org/mcp", "http_headers":{"X-Test":"yes"}}
            })
        );
    }

    #[test]
    fn native_subagent_actions_survive_completion_and_replay() {
        for item in [
            json!({"type":"collabAgentToolCall", "id":"agent-call", "tool":"spawnAgent", "model":"model-a", "prompt":"检查实现", "status":"completed","agentsStates":{"child":{"status":"pendingInit","message":null}}}),
            json!({"type":"collabAgentToolCall", "id":"agent-close", "tool":"closeAgent", "status":"completed","agentsStates":{"child":{"status":"completed","message":"实现已核对"}}}),
            json!({"type":"subAgentActivity", "id":"activity", "kind":"completed", "agentPath":"/review", "agentThreadId":"child"}),
        ] {
            let call = tool_call_from_item(&item, ToolCallStatus::InProgress).unwrap();
            assert_eq!(call.name.as_deref(), Some("codex/subagent"));
            let update = tool_update_from_completed_item(&item).unwrap();
            assert_eq!(update.tool_call_id, call.tool_call_id);
            assert_eq!(update.fields.status, Some(ToolCallStatus::Completed));
            if item["tool"] == "spawnAgent" {
                assert_eq!(
                    update.fields.raw_input.as_ref().unwrap()["model"],
                    "model-a"
                );
            }
            if item["tool"] == "closeAgent" {
                assert_eq!(
                    update.fields.raw_output.as_ref().unwrap()["child"]["message"],
                    "实现已核对"
                );
            }
            let (events, received) = async_channel::unbounded();
            replay_turn(&json!({"items":[item]}), &events);
            let Event::Update(replayed) = received.try_recv().unwrap() else {
                panic!("缺少回放事件")
            };
            let SessionUpdate::ToolCall(replayed) = *replayed else {
                panic!("应回放一次工具调用")
            };
            assert_eq!(call.name, replayed.name);
            assert_eq!(call.title, replayed.title);
            assert!(received.try_recv().is_err());
        }
    }

    #[test]
    fn yi_mcp_live_and_replayed_items_keep_tool_identity_and_details() {
        let (events, received) = async_channel::unbounded();
        let state = Arc::new(Mutex::new(State::default()));
        let mut item = json!({
            "type": "mcpToolCall", "id": "yi-1", "server": "yi-code", "tool": "yi_session_read",
            "arguments": { "session": "test" }, "status": "inProgress", "result": null, "error": null,
        });
        handle_notification("item/started", json!({ "item": item }), &state, &events);
        let Event::Update(started) = received.try_recv().unwrap() else {
            panic!("缺少工具启动事件");
        };
        let SessionUpdate::ToolCall(started) = *started else {
            panic!("启动事件应包含工具调用");
        };
        assert_eq!(started.name.as_deref(), Some("yi_session_read"));
        assert_eq!(started.status, ToolCallStatus::InProgress);
        assert_eq!(started.raw_input.as_ref(), Some(&item["arguments"]));
        assert!(started.raw_output.is_none());

        item["status"] = json!("failed");
        item["error"] = json!({ "message": "测试错误" });
        handle_notification("item/completed", json!({ "item": item }), &state, &events);
        let Event::Update(completed) = received.try_recv().unwrap() else {
            panic!("缺少工具完成事件");
        };
        let SessionUpdate::ToolCallUpdate(completed) = *completed else {
            panic!("完成事件应更新工具调用");
        };
        assert_eq!(completed.tool_call_id, started.tool_call_id);
        assert_eq!(completed.fields.name, started.name);
        assert_eq!(completed.fields.status, Some(ToolCallStatus::Failed));
        assert_eq!(completed.fields.raw_output.as_ref(), Some(&item["error"]));

        replay_turn(&json!({ "items": [item] }), &events);
        let Event::Update(replayed) = received.try_recv().unwrap() else {
            panic!("缺少工具历史事件");
        };
        let SessionUpdate::ToolCall(replayed) = *replayed else {
            panic!("历史事件应包含完整的工具调用");
        };
        assert_eq!(replayed.tool_call_id, started.tool_call_id);
        assert_eq!(replayed.name, completed.fields.name);
        assert_eq!(replayed.status, ToolCallStatus::Failed);
        assert_eq!(replayed.raw_input, started.raw_input);
        assert_eq!(replayed.raw_output, completed.fields.raw_output);
        assert!(received.is_empty());

        item["server"] = json!("user-mcp");
        item["status"] = json!("completed");
        item["error"] = Value::Null;
        item["result"] = json!({ "content": [], "structuredContent": { "ok": true } });
        let other = tool_call_from_item(&item, item_status(&item)).unwrap();
        assert_eq!(other.title, "user-mcp / yi_session_read");
        assert!(other.name.is_none());
        assert_eq!(other.status, ToolCallStatus::Completed);
        assert_eq!(other.raw_output.as_ref(), Some(&item["result"]));
    }

    #[test]
    fn reset_results_distinguish_noop_and_unavailable_credits() {
        let outcome = |value: &str| reset_outcome(&json!({"outcome":value}));
        assert_eq!(outcome("reset").unwrap(), "Codex quota has been reset");
        assert_eq!(
            outcome("nothingToReset").unwrap(),
            "Current quota does not need a reset"
        );
        for value in ["noCredit", "alreadyRedeemed", "unknown"] {
            assert!(outcome(value).is_err());
        }
    }

    #[test]
    fn restored_turn_places_timing_on_the_final_reply() {
        let (events, received) = async_channel::unbounded();
        replay_turn(
            &json!({
                "completedAt": 1_700_000_000,
                "durationMs": 1540,
                "items": [
                    { "type": "agentMessage", "id": "progress", "text": "查看配置" },
                    { "type": "agentMessage", "id": "answer", "text": "已完成" }
                ]
            }),
            &events,
        );
        assert!(matches!(received.try_recv(), Ok(Event::Update(_))));
        assert!(matches!(received.try_recv(), Ok(Event::Update(_))));
        let Ok(Event::HistoryReply {
            id,
            completed_at: Some(completed_at),
            elapsed: Some(elapsed),
        }) = received.try_recv()
        else {
            panic!("历史回复缺少完成信息");
        };
        assert_eq!(id, "answer");
        assert_eq!(completed_at.timestamp(), 1_700_000_000);
        assert_eq!(elapsed, Duration::from_millis(1540));
        assert!(received.is_empty());
    }

    #[test]
    fn permission_modes_use_server_profiles_and_managed_requirements() {
        let profiles = json!([
            { "id": ":read-only", "allowed": true },
            { "id": ":workspace", "allowed": true },
            { "id": ":danger-full-access", "allowed": false }
        ]);
        let thread = json!({
            "activePermissionProfile": { "id": ":workspace" },
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user"
        });
        let requirements = json!({ "allowedApprovalsReviewers": ["user"] });
        let modes = PermissionModes::new(&thread, profiles.as_array().unwrap(), &requirements);
        assert_eq!(modes.current, Some("workspace"));
        assert_eq!(
            modes
                .available
                .iter()
                .map(|mode| mode.id)
                .collect::<Vec<_>>(),
            ["ask", "workspace"]
        );
        let custom = PermissionModes::new(&json!({}), profiles.as_array().unwrap(), &requirements);
        assert_eq!(custom.current, None);
    }

    #[test]
    fn parses_codex_model_list_and_builds_selector_config() {
        use agent_client_protocol::v1::schema::{SessionConfigKind, SessionConfigSelectOptions};

        let payload = json!({
            "data": [
                {
                    "id": "m1",
                    "model": "gpt-5",
                    "displayName": "GPT-5",
                    "hidden": false,
                    "defaultReasoningEffort": "medium",
                    "supportedReasoningEfforts": [
                        { "reasoningEffort": "low", "description": "" },
                        { "reasoningEffort": "medium", "description": "" },
                        { "reasoningEffort": "high", "description": "" }
                    ],
                    "serviceTiers": [
                        { "id": "priority", "name": "Fast", "description": "2x speed" },
                        { "id": "ultrafast", "name": "Ultrafast", "description": "" }
                    ]
                },
                { "id": "m2", "model": "hidden-model", "displayName": "Hidden", "hidden": true },
                { "id": "m3", "model": "o3", "displayName": "o3", "hidden": false }
            ]
        });
        let catalog = parse_models(&payload);
        assert_eq!(catalog.len(), 2);
        let config = build_session_config(&catalog, "gpt-5", Some("high"), "priority").unwrap();
        assert_eq!(config.len(), 3);
        assert_eq!(config[0].category, Some(SessionConfigOptionCategory::Model));
        assert_eq!(
            config[1].category,
            Some(SessionConfigOptionCategory::ThoughtLevel)
        );
        assert_eq!(config[2].category, Some(SessionConfigOptionCategory::Speed));
        let SessionConfigKind::Select(models) = &config[0].kind else {
            panic!()
        };
        let SessionConfigSelectOptions::Ungrouped(choices) = &models.options else {
            panic!()
        };
        assert_eq!(choices[0].meta.as_ref().unwrap()["yi-code/fast"], true);
        assert_eq!(choices[1].meta.as_ref().unwrap()["yi-code/fast"], false);
        let config = build_session_config(&catalog, "o3", None, "default").unwrap();
        assert!(
            !config
                .iter()
                .any(|option| option.category == Some(SessionConfigOptionCategory::Speed))
        );
        assert!(tiers_for(&catalog, "o3").is_empty());
        assert!(tiers_for(&catalog, "unknown").is_empty());
    }

    #[test]
    fn maps_codex_delta_and_completed_items_to_acp_updates() {
        let (tx, rx) = async_channel::unbounded();
        let state = Arc::new(Mutex::new(State::default()));
        handle_notification(
            "item/agentMessage/delta",
            json!({ "itemId": "msg-1", "delta": "你好" }),
            &state,
            &tx,
        );
        handle_notification(
            "item/completed",
            json!({ "item": { "type": "agentMessage", "id": "msg-1", "text": "你好" } }),
            &state,
            &tx,
        );
        // Should emit only once (delta already streamed, completed doesn't duplicate).
        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::Update(u) if matches!(*u, SessionUpdate::AgentMessageChunk(_))
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn ignores_subagent_thread_and_mismatched_turn_notifications() {
        let (tx, rx) = async_channel::unbounded();
        let state = Arc::new(Mutex::new(State {
            thread_id: "thread-main".to_owned(),
            turn_id: Some("turn-main".to_owned()),
            ..State::default()
        }));

        // Subagent thread lifecycle & stream events must not leak into or end the main turn.
        handle_notification(
            "turn/started",
            json!({ "threadId": "thread-sub", "turn": { "id": "turn-sub" } }),
            &state,
            &tx,
        );
        handle_notification(
            "item/agentMessage/delta",
            json!({ "threadId": "thread-sub", "turnId": "turn-sub", "itemId": "msg-sub", "delta": "子代理结论" }),
            &state,
            &tx,
        );
        handle_notification(
            "item/completed",
            json!({
                "threadId": "thread-sub",
                "turnId": "turn-sub",
                "item": { "type": "agentMessage", "id": "msg-sub", "text": "子代理结论" }
            }),
            &state,
            &tx,
        );
        handle_notification(
            "thread/tokenUsage/updated",
            json!({
                "threadId": "thread-sub",
                "turnId": "turn-sub",
                "tokenUsage": { "modelContextWindow": 200000, "last": { "totalTokens": 500 } }
            }),
            &state,
            &tx,
        );
        handle_notification(
            "turn/completed",
            json!({ "threadId": "thread-sub", "turn": { "id": "turn-sub", "status": "completed" } }),
            &state,
            &tx,
        );
        // Even if threadId is omitted, a mismatched turn.id must not end the active main turn.
        handle_notification(
            "turn/completed",
            json!({ "turn": { "id": "turn-stale", "status": "completed" } }),
            &state,
            &tx,
        );

        assert_eq!(state.lock().unwrap().turn_id.as_deref(), Some("turn-main"));
        assert!(
            rx.try_recv().is_err(),
            "subagent notifications must not emit events"
        );

        // Main thread final message & completion still work normally.
        handle_notification(
            "item/agentMessage/delta",
            json!({ "threadId": "thread-main", "turnId": "turn-main", "itemId": "msg-main", "delta": "主线程总结" }),
            &state,
            &tx,
        );
        handle_notification(
            "turn/completed",
            json!({ "threadId": "thread-main", "turn": { "id": "turn-main", "status": "completed" } }),
            &state,
            &tx,
        );

        assert_eq!(state.lock().unwrap().turn_id, None);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::Update(u) if matches!(*u, SessionUpdate::AgentMessageChunk(_))
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::End(StopReason::EndTurn)
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn parses_codex_thread_token_usage_notification() {
        let params = json!({
            "threadId": "thr_1",
            "turnId": "turn_1",
            "tokenUsage": {
                "modelContextWindow": 272000,
                "last": {
                    "totalTokens": 18420,
                    "inputTokens": 17200,
                    "cachedInputTokens": 12000,
                    "cacheWriteInputTokens": 400,
                    "outputTokens": 1220,
                    "reasoningOutputTokens": 500
                },
                "total": {
                    "totalTokens": 42000,
                    "inputTokens": 38000,
                    "cachedInputTokens": 24000,
                    "cacheWriteInputTokens": 800,
                    "outputTokens": 4000,
                    "reasoningOutputTokens": 1500
                }
            }
        });
        let parsed = parse_codex_token_usage(&params).expect("token usage");
        assert_eq!(parsed.context_used, Some(18420));
        assert_eq!(parsed.context_size, Some(272000));
        let total = parsed.total.expect("total breakdown");
        assert_eq!(total.input, 38000);
        assert_eq!(total.cached_input, 24000);
        assert_eq!(total.cache_write, 800);
        assert_eq!(total.output, 4000);
        assert_eq!(total.reasoning, 1500);
    }

    #[test]
    fn parses_codex_turn_plan_updated() {
        let params = json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "explanation": "按模块逐步重构并验证测试",
            "plan": [
                { "step": "检查现有协议映射", "status": "completed" },
                { "step": "实现统一任务卡片 UI", "status": "inProgress", "priority": "high" },
                { "step": "补充单元测试并编译", "status": "pending" },
                { "step": "   ", "status": "pending" }
            ]
        });
        let plan = parse_codex_plan_update(&params).expect("parsed plan");
        assert_eq!(plan.entries.len(), 3);
        assert_eq!(plan.entries[0].content, "检查现有协议映射");
        assert_eq!(plan.entries[0].status, PlanEntryStatus::Completed);
        assert_eq!(plan.entries[1].status, PlanEntryStatus::InProgress);
        assert_eq!(plan.entries[1].priority, PlanEntryPriority::High);
        assert_eq!(plan.entries[2].status, PlanEntryStatus::Pending);
        assert_eq!(
            plan.meta
                .as_ref()
                .and_then(|m| m.get("explanation"))
                .and_then(Value::as_str),
            Some("按模块逐步重构并验证测试")
        );
    }

    #[test]
    fn parses_codex_empty_plan_as_clear() {
        let params = json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "plan": []
        });
        let plan = parse_codex_plan_update(&params).expect("empty plan");
        assert!(plan.entries.is_empty());
        assert!(plan.meta.is_none());
    }

    #[test]
    #[ignore = "需要本机已登录的 Codex CLI"]
    fn live_codex_app_server_roundtrip() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let task = Conversation {
            archived: false,
            closed: false,
            draft: false,
            pending_bot_topic: false,
            name: "codex-smoke".into(),
            slug: "codex-smoke".into(),
            agent: crate::agent::Agent::CodexChat,
            acp: None,
            permission_mode: None,
            session_config: Default::default(),
            bot_id: None,
            helper_for: None,
            allow_delegation: false,
            side_chat: false,
            schedule_id: None,
            extensions: None,
        };
        let (conn, rx) = acp::Connection::open(task, temp.path().to_path_buf(), None)?;
        let mut ready = false;
        let mut model_count = 0usize;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if let Ok(event) = rx.recv_blocking() {
                match event {
                    Event::Ready(saved, restore, config) => {
                        println!(
                            "READY session={} restore={:?}",
                            saved.id.0,
                            restore == Restore::Load
                        );
                        if let Some(opts) = config {
                            for o in opts {
                                if let agent_client_protocol::v1::schema::SessionConfigKind::Select(s) = o.kind
                                    && let agent_client_protocol::v1::schema::SessionConfigSelectOptions::Ungrouped(v) = s.options
                                {
                                    model_count = v.len();
                                    println!("MODELS current={} count={}", s.current_value.0, v.len());
                                }
                            }
                        }
                        ready = true;
                        break;
                    }
                    Event::Disconnected(err) => anyhow::bail!("disconnected before ready: {err}"),
                    _ => {}
                }
            }
        }
        anyhow::ensure!(ready, "timed out waiting for Ready");
        anyhow::ensure!(model_count > 0, "expected at least one model");
        assert!(conn.send(Input::Prompt(
            "只回复 OK 两个字母，不要运行任何工具。".into(),
            Attachments::default(),
        )));
        let mut reply = String::new();
        let mut ended = false;
        let turn_deadline = std::time::Instant::now() + Duration::from_secs(45);
        while std::time::Instant::now() < turn_deadline {
            match rx.recv_blocking() {
                Ok(Event::Update(u)) => {
                    if let SessionUpdate::AgentMessageChunk(c) = *u
                        && let ContentBlock::Text(t) = c.content
                    {
                        reply.push_str(&t.text);
                    }
                }
                Ok(Event::End(reason)) => {
                    println!("END reason={reason:?} reply={reply:?}");
                    ended = true;
                    break;
                }
                Ok(Event::PromptError(e)) => anyhow::bail!("prompt error: {e}"),
                Ok(Event::Disconnected(e)) => anyhow::bail!("disconnected during turn: {e}"),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        anyhow::ensure!(ended && !reply.trim().is_empty(), "did not receive reply");
        Ok(())
    }

    #[test]
    fn parses_codex_native_slash_commands_and_custom_prompts() {
        let custom = vec![
            parse_custom_prompt_markdown(
                "audit".into(),
                "---\ndescription: Security audit\n---\nPlease audit $ARGUMENTS carefully.",
            )
            .unwrap(),
        ];

        assert_eq!(
            parse_codex_slash_command("/compact", &custom),
            Some(CodexSlashCommand::Compact)
        );
        assert_eq!(
            parse_codex_slash_command("/review", &custom),
            Some(CodexSlashCommand::Review(
                CodexReviewTarget::UncommittedChanges
            ))
        );
        assert_eq!(
            parse_codex_slash_command("/review branch main", &custom),
            Some(CodexSlashCommand::Review(CodexReviewTarget::BaseBranch(
                "main".into()
            )))
        );
        assert_eq!(
            parse_codex_slash_command("/review commit deadbeef", &custom),
            Some(CodexSlashCommand::Review(CodexReviewTarget::Commit(
                "deadbeef".into()
            )))
        );
        assert_eq!(
            parse_codex_slash_command("/review focus on error handling", &custom),
            Some(CodexSlashCommand::Review(CodexReviewTarget::Custom(
                "focus on error handling".into()
            )))
        );
        assert_eq!(
            parse_codex_slash_command("/goal", &custom),
            Some(CodexSlashCommand::Goal(CodexGoalAction::Get))
        );
        assert_eq!(
            parse_codex_slash_command("/goal clear", &custom),
            Some(CodexSlashCommand::Goal(CodexGoalAction::Clear))
        );
        assert_eq!(
            parse_codex_slash_command("/goal pause", &custom),
            Some(CodexSlashCommand::Goal(CodexGoalAction::Pause))
        );
        assert_eq!(
            parse_codex_slash_command("/goal resume", &custom),
            Some(CodexSlashCommand::Goal(CodexGoalAction::Resume))
        );
        assert_eq!(
            parse_codex_slash_command("/goal Ship v0.4", &custom),
            Some(CodexSlashCommand::Goal(CodexGoalAction::Set(
                "Ship v0.4".into()
            )))
        );
        assert_eq!(
            parse_codex_slash_command("/shell git status", &custom),
            Some(CodexSlashCommand::Shell("git status".into()))
        );
        assert_eq!(
            parse_codex_slash_command("/status", &custom),
            Some(CodexSlashCommand::Status)
        );
        assert_eq!(
            parse_codex_slash_command("/mcp", &custom),
            Some(CodexSlashCommand::Mcp)
        );
        assert_eq!(
            parse_codex_slash_command("/audit src/auth.rs", &custom),
            Some(CodexSlashCommand::CustomPrompt {
                body: "Please audit $ARGUMENTS carefully.".into(),
                args: "src/auth.rs".into(),
            })
        );
        assert_eq!(
            expand_custom_prompt("Please audit $ARGUMENTS carefully.", "src/auth.rs"),
            "Please audit src/auth.rs carefully."
        );
        assert_eq!(parse_codex_slash_command("hello /compact", &custom), None);

        let skills = json!({
            "data": [{
                "skills": [
                    {"name": "review", "description": "Duplicate skill should not shadow native /review", "enabled": true},
                    {"name": "zentao-fix-bugs", "description": "Fix ZenTao bugs", "enabled": true}
                ]
            }]
        });
        let available = build_codex_available_commands(Some(&skills), &custom);
        assert_eq!(available[0].name, "compact");
        assert_eq!(
            available[0]
                .meta
                .as_ref()
                .and_then(|m| m.get("kind"))
                .and_then(Value::as_str),
            Some("command")
        );
        let review_entries: Vec<_> = available.iter().filter(|c| c.name == "review").collect();
        assert_eq!(review_entries.len(), 1);
        assert_eq!(
            review_entries[0]
                .meta
                .as_ref()
                .and_then(|m| m.get("kind"))
                .and_then(Value::as_str),
            Some("command")
        );
        assert!(available.iter().any(|c| {
            c.name == "audit"
                && c.meta
                    .as_ref()
                    .and_then(|m| m.get("kind"))
                    .and_then(Value::as_str)
                    == Some("prompt")
        }));
        assert!(available.iter().any(|c| {
            c.name == "zentao-fix-bugs"
                && c.meta
                    .as_ref()
                    .and_then(|m| m.get("kind"))
                    .and_then(Value::as_str)
                    == Some("skill")
        }));
    }

    #[test]
    fn handles_codex_compaction_and_review_mode_items() {
        let state = Arc::new(Mutex::new(State {
            thread_id: "thread-1".into(),
            turn_id: Some("turn-1".into()),
            approvals: HashMap::new(),
            questions: HashMap::new(),
            streamed_items: HashSet::new(),
            tool_outputs: HashMap::new(),
            plan_deltas: HashMap::new(),
        }));
        let (tx, rx) = async_channel::unbounded();

        handle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "item": {"id": "cmp-1", "type": "contextCompaction"}
            }),
            &state,
            &tx,
        );
        handle_notification(
            "item/completed",
            json!({
                "threadId": "thread-1",
                "item": {"id": "cmp-1", "type": "contextCompaction"}
            }),
            &state,
            &tx,
        );
        handle_notification(
            "item/completed",
            json!({
                "threadId": "thread-1",
                "item": {"id": "rev-1", "type": "exitedReviewMode", "review": "No blocking issues found."}
            }),
            &state,
            &tx,
        );

        let mut saw_compact_tool = false;
        let mut saw_compact_reply = false;
        let mut saw_review_reply = false;
        while let Ok(event) = rx.try_recv() {
            if let Event::Update(update) = event {
                match *update {
                    SessionUpdate::ToolCall(call) if call.title == acp::compact_tool_title() => {
                        saw_compact_tool = true;
                    }
                    SessionUpdate::AgentMessageChunk(chunk) => {
                        if let ContentBlock::Text(text) = chunk.content {
                            if text.text == acp::compact_completed_message() {
                                saw_compact_reply = true;
                            }
                            if text.text.contains("No blocking issues found.") {
                                saw_review_reply = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_compact_tool);
        assert!(saw_compact_reply);
        assert!(saw_review_reply);

        // Replay should also emit both the compaction tool call and completion message.
        let (replay_tx, replay_rx) = async_channel::unbounded();
        replay_item(
            &json!({"id": "cmp-replay", "type": "contextCompaction", "status": "completed"}),
            &replay_tx,
        );
        let mut replayed_tool = false;
        let mut replayed_reply = false;
        while let Ok(event) = replay_rx.try_recv() {
            if let Event::Update(update) = event {
                match *update {
                    SessionUpdate::ToolCall(call) if call.title == acp::compact_tool_title() => {
                        replayed_tool = true;
                    }
                    SessionUpdate::AgentMessageChunk(chunk) => {
                        if let ContentBlock::Text(text) = chunk.content
                            && text.text == acp::compact_completed_message()
                        {
                            replayed_reply = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        assert!(replayed_tool && replayed_reply);
    }

    #[test]
    fn probe_account_treats_revoked_tokens_as_signed_out_but_preserves_transient_errors() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // 1. account/read fails because refresh token was revoked -> signed out (Value::Null)
        let (account, limits) = rt
            .block_on(probe_account_with(async |method, params, _| {
                assert_eq!(method, "account/read");
                assert_eq!(params, json!({"refreshToken": false}));
                Err(anyhow!(
                    "account/read 失败：Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again."
                ))
            }))
            .unwrap();
        assert!(account.is_null());
        assert!(limits.is_none());

        // 2. account/read times out -> transient error (Err), NOT signed out
        let err = rt.block_on(probe_account_with(async |_, _, _| {
            Err(anyhow!("等待 Codex account/read 响应超时"))
        }));
        assert!(err.is_err());

        // 3. Cached account succeeds, rateLimits fails with 401 token_revoked, refresh confirms null -> signed out
        let step = std::cell::Cell::new(0usize);
        let (account, limits) = rt
            .block_on(probe_account_with(async |method, params, _| {
                let i = step.get();
                step.set(i + 1);
                match (i, method) {
                    (0, "account/read") => {
                        assert_eq!(params, json!({"refreshToken": false}));
                        Ok(json!({"account": {"type": "chatgpt", "email": "u@example.com"}}))
                    }
                    (1, "account/rateLimits/read") => Err(anyhow!(
                        "account/rateLimits/read 失败：GET https://chatgpt.com/backend-api/wham/usage failed: 401 Unauthorized; body={{\"error\":{{\"code\":\"token_revoked\"}}}}"
                    )),
                    (2, "account/read") => {
                        assert_eq!(params, json!({"refreshToken": true}));
                        Ok(json!({"account": null, "requiresOpenaiAuth": true}))
                    }
                    _ => panic!("unexpected call {i}: {method}"),
                }
            }))
            .unwrap();
        assert!(account.is_null());
        assert!(limits.is_none());

        // 4. Cached account succeeds, rateLimits fails with 401, refresh recovers & retry succeeds -> signed in with limits
        let step = std::cell::Cell::new(0usize);
        let (account, limits) = rt
            .block_on(probe_account_with(async |method, params, _| {
                let i = step.get();
                step.set(i + 1);
                match (i, method) {
                    (0, "account/read") => {
                        assert_eq!(params, json!({"refreshToken": false}));
                        Ok(json!({"account": {"type": "chatgpt", "email": "u@example.com"}}))
                    }
                    (1, "account/rateLimits/read") => {
                        Err(anyhow!("account/rateLimits/read 失败：401 Unauthorized"))
                    }
                    (2, "account/read") => {
                        assert_eq!(params, json!({"refreshToken": true}));
                        Ok(json!({"account": {"type": "chatgpt", "email": "u@example.com", "planType": "plus"}}))
                    }
                    (3, "account/rateLimits/read") => {
                        Ok(json!({"rateLimits": {"primary": {"usedPercent": 10}}}))
                    }
                    _ => panic!("unexpected call {i}: {method}"),
                }
            }))
            .unwrap();
        assert_eq!(account["email"], "u@example.com");
        assert!(limits.is_some());

        // 5. Cached account succeeds, rateLimits fails with 502 -> transient failure (account kept, limits None)
        let step = std::cell::Cell::new(0usize);
        let (account, limits) = rt
            .block_on(probe_account_with(async |method, _, _| {
                let i = step.get();
                step.set(i + 1);
                match (i, method) {
                    (0, "account/read") => {
                        Ok(json!({"account": {"type": "chatgpt", "email": "u@example.com"}}))
                    }
                    (1, "account/rateLimits/read") => {
                        Err(anyhow!("account/rateLimits/read 失败：502 Bad Gateway"))
                    }
                    _ => panic!("unexpected call {i}: {method}"),
                }
            }))
            .unwrap();
        assert_eq!(account["email"], "u@example.com");
        assert!(limits.is_none());

        // 6. Cached account succeeds, rateLimits fails with 401, refresh times out -> transient failure (do NOT sign out)
        let step = std::cell::Cell::new(0usize);
        let (account, limits) = rt
            .block_on(probe_account_with(async |method, _, _| {
                let i = step.get();
                step.set(i + 1);
                match (i, method) {
                    (0, "account/read") => {
                        Ok(json!({"account": {"type": "chatgpt", "email": "u@example.com"}}))
                    }
                    (1, "account/rateLimits/read") => {
                        Err(anyhow!("account/rateLimits/read 失败：401 Unauthorized"))
                    }
                    (2, "account/read") => Err(anyhow!("等待 Codex account/read 响应超时")),
                    _ => panic!("unexpected call {i}: {method}"),
                }
            }))
            .unwrap();
        assert_eq!(account["email"], "u@example.com");
        assert!(limits.is_none());

        // 7. account is null with requiresOpenaiAuth=false (custom model_provider) -> signed in + opportunistic limits
        let step = std::cell::Cell::new(0usize);
        let (account, limits) = rt
            .block_on(probe_account_with(async |method, _, _| {
                let i = step.get();
                step.set(i + 1);
                match (i, method) {
                    (0, "account/read") => Ok(json!({
                        "account": null,
                        "userId": null,
                        "requiresOpenaiAuth": false
                    })),
                    (1, "account/rateLimits/read") => Ok(json!({
                        "rateLimits": {
                            "planType": "plus",
                            "primary": {"usedPercent": 40, "windowDurationMins": 300}
                        }
                    })),
                    _ => panic!("unexpected call {i}: {method}"),
                }
            }))
            .unwrap();
        assert_eq!(account["type"], "customProvider");
        assert!(limits.is_some());

        // 8. account is null with requiresOpenaiAuth=false and rateLimits fails -> still signed in
        let step = std::cell::Cell::new(0usize);
        let (account, limits) = rt
            .block_on(probe_account_with(async |method, _, _| {
                let i = step.get();
                step.set(i + 1);
                match (i, method) {
                    (0, "account/read") => Ok(json!({
                        "account": null,
                        "requiresOpenaiAuth": false
                    })),
                    (1, "account/rateLimits/read") => {
                        Err(anyhow!("account/rateLimits/read 失败：401 Unauthorized"))
                    }
                    _ => panic!("unexpected call {i}: {method}"),
                }
            }))
            .unwrap();
        assert_eq!(account["type"], "customProvider");
        assert!(limits.is_none());

        // 9. account is null with requiresOpenaiAuth=true -> signed out
        let (account, limits) = rt
            .block_on(probe_account_with(async |method, _, _| {
                assert_eq!(method, "account/read");
                Ok(json!({"account": null, "requiresOpenaiAuth": true}))
            }))
            .unwrap();
        assert!(account.is_null());
        assert!(limits.is_none());

        assert_eq!(
            parse_codex_model_provider(
                "# comment\nmodel_provider = \"magpie\"\n[model_providers.magpie]\nmodel_provider = \"ignored\"\n"
            )
            .as_deref(),
            Some("magpie")
        );
    }

    #[tokio::test]
    async fn probe_account_concurrent_dispatches_in_parallel_and_recovers_on_401() {
        use std::sync::atomic::AtomicUsize;

        // 1. Both account/read and account/rateLimits/read run concurrently via join!
        let in_flight = AtomicUsize::new(0);
        let max_in_flight = AtomicUsize::new(0);
        let (account, limits) = probe_account_concurrent(async |method, _, _| {
            let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            max_in_flight.fetch_max(cur, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(25)).await;
            in_flight.fetch_sub(1, Ordering::SeqCst);
            match method {
                "account/read" => {
                    Ok(json!({"account": {"type": "chatgpt", "email": "u@example.com"}}))
                }
                "account/rateLimits/read" => {
                    Ok(json!({"rateLimits": {"primary": {"usedPercent": 20}}}))
                }
                other => panic!("unexpected method: {other}"),
            }
        })
        .await
        .unwrap();
        assert_eq!(max_in_flight.load(Ordering::SeqCst), 2);
        assert_eq!(account["email"], "u@example.com");
        assert!(limits.is_some());

        // 2. Initial rateLimits 401 triggers refreshToken=true + rateLimits retry
        let calls = AtomicUsize::new(0);
        let (account, limits) = probe_account_concurrent(async |method, params, _| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            match method {
                "account/read" if params["refreshToken"] == false => {
                    Ok(json!({"account": {"type": "chatgpt", "email": "u@example.com"}}))
                }
                "account/rateLimits/read" if n < 2 => {
                    Err(anyhow!("account/rateLimits/read 失败：401 Unauthorized"))
                }
                "account/read" if params["refreshToken"] == true => Ok(
                    json!({"account": {"type": "chatgpt", "email": "u@example.com", "planType": "plus"}}),
                ),
                "account/rateLimits/read" => {
                    Ok(json!({"rateLimits": {"primary": {"usedPercent": 5}}}))
                }
                other => panic!("unexpected call {n}: {other} {params}"),
            }
        })
        .await
        .unwrap();
        assert_eq!(account["planType"], "plus");
        assert!(limits.is_some());
    }

    #[test]
    fn handles_error_notifications_and_clears_turn_id() {
        let state = Arc::new(Mutex::new(State {
            thread_id: "thr-1".into(),
            turn_id: Some("turn-1".into()),
            ..State::default()
        }));
        let (tx, rx) = async_channel::unbounded();

        // Retryable error emits thought update and keeps turn active.
        handle_notification(
            "error",
            json!({
                "threadId": "thr-1",
                "willRetry": true,
                "error": {"message": "429 rate limited Bearer secret-token-12345"}
            }),
            &state,
            &tx,
        );
        assert_eq!(state.lock().unwrap().turn_id.as_deref(), Some("turn-1"));
        let ev = rx.try_recv().unwrap();
        match ev {
            Event::Update(update) => match *update {
                SessionUpdate::AgentThoughtChunk(chunk) => {
                    let ContentBlock::Text(text) = chunk.content else {
                        panic!("expected text thought");
                    };
                    assert!(text.text.contains("retrying"));
                    assert!(!text.text.contains("secret-token-12345"));
                }
                _ => panic!("expected AgentThoughtChunk"),
            },
            _ => panic!("expected Update event"),
        }

        // Fatal error clears turn_id and emits PromptError.
        handle_notification(
            "error",
            json!({
                "threadId": "thr-1",
                "willRetry": false,
                "error": {"message": "upstream connection failed"}
            }),
            &state,
            &tx,
        );
        assert_eq!(state.lock().unwrap().turn_id, None);
        match rx.try_recv().unwrap() {
            Event::PromptError(msg) => assert!(msg.contains("upstream connection failed")),
            _ => panic!("expected PromptError"),
        }

        state.lock().unwrap().turn_id = Some("stale-turn".into());
        clear_turn_buffers(&state);
        assert_eq!(state.lock().unwrap().turn_id, None);
    }
}
