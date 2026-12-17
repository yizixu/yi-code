use crate::{
    acp::{self, Event, Input, Restore, SavedSession},
    attachment::Attachments,
    command,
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
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::oneshot,
    time::timeout,
};
use uuid::Uuid;

const PERMISSION_MODE: &str = "permission_mode";

struct PermissionMode {
    id: &'static str,
    profile: &'static str,
    approval: &'static str,
    reviewer: &'static str,
    description: &'static str,
}

const PERMISSION_MODES: [PermissionMode; 4] = [
    PermissionMode {
        id: "ask",
        profile: ":read-only",
        approval: "on-request",
        reviewer: "user",
        description: "默认只读。需要编辑或在沙箱外执行时，由你审批。",
    },
    PermissionMode {
        id: "workspace",
        profile: ":workspace",
        approval: "on-request",
        reviewer: "user",
        description: "允许编辑工作区文件，超出沙箱权限的操作由你审批。",
    },
    PermissionMode {
        id: "auto-review",
        profile: ":workspace",
        approval: "on-request",
        reviewer: "auto_review",
        description: "允许编辑工作区文件，审批请求交给 Codex 自动审查。",
    },
    PermissionMode {
        id: "full-access",
        profile: ":danger-full-access",
        approval: "never",
        reviewer: "user",
        description: "关闭 Codex 沙箱，允许按当前系统账户权限执行，且无需审批。",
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
                "权限模式",
                self.current.unwrap_or("custom"),
                self.available
                    .iter()
                    .map(|mode| {
                        SessionConfigSelectOption::new(mode.id, mode.id)
                            .description(mode.description.to_owned())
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
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    next_id: AtomicI64,
    pending: Arc<Mutex<HashMap<i64, RpcWaiter>>>,
}

impl Rpc {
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
            Ok(Ok(Err(message))) => Err(anyhow!("{method} 失败：{message}")),
            Ok(Err(_)) => Err(anyhow!("Codex 服务在响应 {method} 前已退出")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("等待 Codex {method} 响应超时"),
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

pub(crate) fn probe_models() -> Result<Vec<SessionConfigOption>> {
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

pub(crate) fn probe_account() -> Result<(Value, Option<Value>)> {
    probe(async |rpc| {
        let result = rpc
            .request(
                "account/read",
                json!({"refreshToken": false}),
                Duration::from_secs(8),
            )
            .await?;
        let account = result.get("account").context("缺少 Codex 账号状态")?;
        let limits = if account["type"] == "chatgpt" {
            rpc.request(
                "account/rateLimits/read",
                json!({}),
                Duration::from_secs(12),
            )
            .await
            .ok()
        } else {
            None
        };
        Ok((account.clone(), limits))
    })
}

pub(crate) fn reset_limits(credit_id: &str) -> Result<String> {
    probe(async |rpc| {
        let result = rpc
            .request(
                "account/rateLimitResetCredit/consume",
                json!({"creditId":credit_id, "idempotencyKey": uuid::Uuid::new_v4().to_string()}),
                Duration::from_secs(15),
            )
            .await
            .map_err(|_| anyhow!("无法确认重置结果，请刷新并核对剩余次数。"))?;
        reset_outcome(&result).map(str::to_owned)
    })
}

fn reset_outcome(result: &Value) -> Result<&'static str> {
    match result["outcome"].as_str() {
        Some("reset") => Ok("Codex 额度已重置"),
        Some("nothingToReset") => Ok("当前额度无需重置"),
        Some("noCredit") => Err(anyhow!("没有可用的重置次数")),
        Some("alreadyRedeemed") => Err(anyhow!("该次重置已使用")),
        _ => Err(anyhow!("无法确认重置结果，请核对剩余次数。")),
    }
}

fn probe<T>(query: impl AsyncFnOnce(&Rpc) -> Result<T>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("无法创建 Codex 探测运行时")?
        .block_on(probe_async(query))
}

async fn probe_async<T>(query: impl AsyncFnOnce(&Rpc) -> Result<T>) -> Result<T> {
    let mut command = command::codex_command()?;
    command.args(["app-server", "--stdio"]);

    let job = command::process_job().context("无法创建 Codex 进程作业")?;
    let mut child = Command::from(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("无法启动 Codex app-server")?;
    command::assign_job(&job, child.raw_handle().context("Codex 进程已退出")?)
        .context("无法将 Codex 进程绑定到探测生命周期")?;

    let stdin = child.stdin.take().context("Codex 缺少标准输入")?;
    let stdout = child.stdout.take().context("Codex 缺少标准输出")?;
    let rpc = Arc::new(Rpc::new(stdin));
    let reader_rpc = rpc.clone();
    let reader_handle = tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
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
                        .unwrap_or("未知错误")
                        .to_owned();
                    let _ = tx.send(Err(text));
                } else {
                    let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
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
            let _ = tx.send(Err("Codex 进程已关闭".into()));
        }
    });

    let probed = async {
        rpc.request(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "yi-code",
                    "title": "yi-code",
                    "version": env!("CARGO_PKG_VERSION"),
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
    let _ = child.start_kill();
    probed
}

fn yi_mcp_config(executable: &str, args: &[String], env: &BTreeMap<String, String>) -> String {
    // TOML basic strings accept JSON escapes and also require escaping DEL.
    let command = json!(executable);
    let args = json!(args);
    let env = env
        .iter()
        .map(|(name, value)| format!("{}={}", json!(name), json!(value)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("mcp_servers.yi-code={{command={command}, args={args}, env={{{env}}}, enabled=true}}")
        .replace('\u{7f}', "\\u007f")
}

pub(crate) async fn connect(
    task: Conversation,
    directory: PathBuf,
    commands: async_channel::Receiver<Input>,
    events: &async_channel::Sender<Event>,
    host: Option<&acp::ChatHost>,
) -> Result<()> {
    let (cwd, canonical) = acp::resolve_cwd(&task, &directory)?;
    let mut command = command::codex_command()?;
    command.args([
        "--enable",
        "default_mode_request_user_input",
        "app-server",
        "--stdio",
    ]);
    if let Some(host) = host {
        host.cli.configure(&mut command);
        let (executable, args, env) = host.cli.mcp_command()?;
        command.args(["-c", &yi_mcp_config(&executable, &args, &env)]);
    }

    let job = command::process_job().context("无法创建 Codex 进程作业")?;
    let mut child = Command::from(command)
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("无法启动 Codex app-server")?;
    command::assign_job(&job, child.raw_handle().context("Codex 进程已退出")?)
        .context("无法将 Codex 进程绑定到会话生命周期")?;

    let stdin = child.stdin.take().context("Codex 缺少标准输入")?;
    let stdout = child.stdout.take().context("Codex 缺少标准输出")?;
    let rpc = Arc::new(Rpc::new(stdin));
    let state = Arc::new(Mutex::new(State::default()));

    let reader_rpc = rpc.clone();
    let reader_state = state.clone();
    let reader_events = events.clone();
    let reader_handle = tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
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
                                .unwrap_or("未知错误")
                                .to_owned();
                            let _ = tx.send(Err(text));
                        } else {
                            let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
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
        // Fail any outstanding RPCs when stdout closes.
        let waiters: Vec<_> = reader_rpc
            .pending
            .lock()
            .unwrap()
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        for tx in waiters {
            let _ = tx.send(Err("Codex 进程已关闭".into()));
        }
        let _ = reader_events.try_send(Event::Disconnected("Codex 服务连接已关闭".into()));
    });

    rpc.request(
        "initialize",
        json!({
            "clientInfo": {
                "name": "yi-code",
                "title": "yi-code",
                "version": env!("CARGO_PKG_VERSION"),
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
    }
    let load_thread = async {
        let response = rpc.request(method, params, Duration::from_secs(30)).await?;
        let thread = response.get("thread").context("Codex 未返回 thread 对象")?;
        let thread_id = thread
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .context("Codex 未返回有效线程标识")?
            .to_owned();
        state.lock().unwrap().thread_id = thread_id.clone();
        if let Some(saved) = &task.acp {
            ensure!(thread_id == saved.id.0.as_ref(), "Codex 返回了不同的会话");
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
        .context("无法保存 Codex 会话")
    };
    let mut pending_draft = task.acp.is_none() && task.draft;
    if task.acp.is_none() && !task.draft {
        persist_thread().await?;
    }
    let catalog = catalog.map(|val| parse_models(&val)).unwrap_or_default();

    let thread = &thread_res["thread"];
    let mut current_model = thread_res
        .get("model")
        .and_then(Value::as_str)
        .or_else(|| thread.get("model").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned();
    if current_model.is_empty()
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
    let mut current_tier = thread_res
        .get("serviceTier")
        .and_then(Value::as_str)
        .or_else(|| thread.get("serviceTier").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| default_tier_for(&catalog, &current_model))
        .unwrap_or_else(|| "default".to_owned());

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
    if let Ok(skills_val) = skills {
        let commands = parse_skill_commands(&skills_val);
        if !commands.is_empty() {
            let _ = events.try_send(Event::Update(Box::new(
                SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands)),
            )));
        }
    }

    let mut selected_model: Option<String> = None;
    let mut selected_effort: Option<String> = None;
    let mut selected_tier: Option<Option<String>> = None;
    let mut pending_host = host;
    while let Ok(input) = commands.recv().await {
        match input {
            Input::Prompt(text, attachments) => {
                {
                    let mut st = state.lock().unwrap();
                    st.streamed_items.clear();
                    st.tool_outputs.clear();
                    st.plan_deltas.clear();
                }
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
                    Err("请先回答智能体的问题".into())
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
                    Err("本轮已结束".into())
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
                        let _ =
                            events.try_send(Event::ConfigSet(Err("Codex 权限模式不可用".into())));
                        continue;
                    };
                    let Some(mode) = modes.available.iter().find(|mode| mode.id == next) else {
                        let _ = events.try_send(Event::ConfigSet(Err(
                            "当前 Codex 配置不允许此权限模式".into(),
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
                            return Err(error.context("权限模式状态未知，请重新连接以核对当前设置"));
                        }
                        Err(error) => {
                            let _ = events.try_send(Event::ConfigSet(Err(format!(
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
    let _ = child.start_kill();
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
        "none" => "关闭".into(),
        "minimal" => "极低".into(),
        "low" => "低".into(),
        "medium" => "中".into(),
        "high" => "高".into(),
        "xhigh" => "极高".into(),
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
            SessionConfigOption::select("model", "模型", current_id, model_options)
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
                "思考程度",
                current_eff,
                effort_options,
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        );
    }

    let mut tiers = vec![("default".to_owned(), "标准".to_owned())];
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
            SessionConfigOption::select("service_tier", "速度模式", active_tier, tier_options)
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
            let _ = rpc.respond_error(rpc_id, -32602, "不支持此提问格式").await;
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
                .unwrap_or("执行命令")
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
                    ("accept", "允许执行", PermissionOptionKind::AllowOnce),
                    (
                        "acceptForSession",
                        "本会话持续允许",
                        PermissionOptionKind::AllowAlways,
                    ),
                    ("decline", "拒绝执行", PermissionOptionKind::RejectOnce),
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
                "修改工作区文件".to_owned(),
                ToolKind::Edit,
                item_id,
                Value::Object(input),
                vec![
                    ("accept", "允许修改", PermissionOptionKind::AllowOnce),
                    (
                        "acceptForSession",
                        "本会话持续允许",
                        PermissionOptionKind::AllowAlways,
                    ),
                    ("decline", "拒绝修改", PermissionOptionKind::RejectOnce),
                ],
            )
        }
        _ => {
            let _ = rpc
                .respond_error(rpc_id, -32601, "客户端未实现该请求")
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
                        .unwrap_or("Codex 本轮执行失败")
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
    for item in items {
        replay_item(item, events);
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
            commands.push(AvailableCommand::new(
                name.to_owned(),
                description.to_owned(),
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
                text = format!("[已附带 {unresolved_images} 张图片]");
            } else if unresolved_images > 0 {
                text = format!("[已附带 {unresolved_images} 张图片]\n{text}");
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
                Some("spawnAgent" | "started") => "启动",
                Some("sendInput" | "sendMessage" | "interacted") => "发送消息",
                Some("followupTask") => "追加任务",
                Some("resumeAgent") => "恢复",
                Some("wait") => "等待结果",
                Some("closeAgent") => "关闭",
                Some("listAgents") => "查看列表",
                Some("interruptAgent" | "interrupted") => "中断",
                Some("completed") => "完成",
                _ => "执行任务",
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
                .unwrap_or("执行命令")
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
                "文件变更".to_owned()
            } else {
                format!("修改 {}", paths.join(" · "))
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
                .unwrap_or("网页搜索")
                .to_owned();
            Some(
                ToolCall::new(id, query)
                    .kind(ToolKind::Search)
                    .status(status),
            )
        }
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
                (false, Some(code)) if code != 0 => format!("{output}\n[退出码 {code}]"),
                (false, _) => output.to_owned(),
                (true, Some(code)) => format!("[退出码 {code}]"),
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
    fn yi_mcp_override_targets_one_server_and_escapes_windows_paths() {
        let executable = r"C:\yi tools\yi.exe";
        let env = BTreeMap::from([
            ("YI_CODE_CLI".into(), executable.into()),
            (
                "YI_CODE_DATA_DIR".into(),
                "C:\\数据目录\\\"引号\"\n\u{7f}".into(),
            ),
            ("YI_CODE_SESSION_ID".into(), "chat-42".into()),
            ("YI_CODE_WORKSPACE_ID".into(), "workspace-42".into()),
        ]);
        assert_eq!(
            yi_mcp_config(executable, &["mcp".into()], &env),
            concat!(
                r#"mcp_servers.yi-code={command="C:\\yi tools\\yi.exe", args=["mcp"], env={"#,
                r#""YI_CODE_CLI"="C:\\yi tools\\yi.exe", "#,
                r#""YI_CODE_DATA_DIR"="C:\\数据目录\\\"引号\"\n\u007f", "#,
                r#""YI_CODE_SESSION_ID"="chat-42", "YI_CODE_WORKSPACE_ID"="workspace-42"}, enabled=true}"#,
            ),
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
        assert_eq!(outcome("reset").unwrap(), "Codex 额度已重置");
        assert_eq!(outcome("nothingToReset").unwrap(), "当前额度无需重置");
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
        assert!(rx.try_recv().is_err(), "subagent notifications must not emit events");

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
            bot_id: None,
            helper_for: None,
            allow_delegation: false,
            side_chat: false,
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
}
