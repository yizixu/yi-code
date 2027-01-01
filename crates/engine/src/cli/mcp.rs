use super::{
    Bot, Command, ConfigOptions, Flow, Group, GroupMember, Memory, Provider, ProviderName,
    Schedule, ScheduleSaveArgs, Session, dispatch, fleet,
};
use crate::i18n::t;
use crate::skills;
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::*,
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Models {
    agent: Option<ProviderName>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Sessions {
    workspace: Option<String>,
    parent: Option<String>,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    side_chat: bool,
    since: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Create {
    skills: Option<Vec<String>>,
    mcp_servers: Option<Vec<String>>,
    tools: Option<Vec<String>>,
    workspace: Option<String>,
    agent: ProviderName,
    name: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    speed: Option<String>,
    text: Option<String>,
    #[serde(default)]
    standalone: bool,
    #[serde(default)]
    notify: bool,
    #[serde(default)]
    allow_delegation: bool,
    batch: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendMessage {
    id: String,
    text: String,
    #[serde(default)]
    notify: bool,
    batch: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BatchClose {
    batch: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadSession {
    id: String,
    limit: Option<usize>,
    since: Option<String>,
    search: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Wait {
    id: String,
    message_id: Uuid,
    timeout: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunBot {
    id: Uuid,
    workspace: Option<String>,
    #[serde(default)]
    notify: bool,
    batch: Option<String>,
    #[serde(default)]
    allow_delegation: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Groups {
    workspace: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateGroup {
    workspace: Option<String>,
    name: String,
    agent: Option<ProviderName>,
    bot: Option<Uuid>,
    member: Option<String>,
    #[serde(default)]
    host: bool,
    model: Option<String>,
    effort: Option<String>,
    speed: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddGroupMember {
    group_id: Uuid,
    agent: Option<ProviderName>,
    bot: Option<Uuid>,
    member: Option<String>,
    #[serde(default)]
    host: bool,
    model: Option<String>,
    effort: Option<String>,
    speed: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShowGroup {
    group_id: Uuid,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadGroup {
    group_id: Uuid,
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendGroup {
    group_id: Uuid,
    to: Option<String>,
    #[serde(default)]
    all: bool,
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchMemory {
    target: String,
    query: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteMemory {
    target: String,
    text: String,
    index: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadSkill {
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListSchedules {
    #[serde(default)]
    enabled: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShowSchedule {
    id: Uuid,
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveSchedule {
    id: Option<Uuid>,
    name: Option<String>,
    once: Option<String>,
    every: Option<u32>,
    daily: Option<String>,
    weekly: Option<String>,
    cron: Option<String>,
    workspace: Option<String>,
    agent: Option<ProviderName>,
    model: Option<String>,
    bot: Option<Uuid>,
    session: Option<String>,
    group: Option<Uuid>,
    reuse_session: Option<bool>,
    text: Option<String>,
    enabled: Option<bool>,
    catch_up: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ToggleSchedule {
    id: Uuid,
    enabled: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadFlow {
    workspace: Option<String>,
    page: Option<String>,
    #[serde(default)]
    changes_only: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteFlow {
    mermaid: String,
    name: Option<String>,
    source: Option<String>,
    workspace: Option<String>,
    #[serde(default)]
    replace: bool,
    open: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScheduleId {
    id: Uuid,
}

#[derive(Clone)]
struct Workbench {
    dir: PathBuf,
    workspace: String,
    fleet_clients: Arc<fleet::Clients>,
    skills: Arc<Vec<skills::Skill>>,
    tools: ToolRouter<Self>,
}

fn response(result: Result<Value>) -> CallToolResult {
    match result {
        Ok(Value::Array(items)) => CallToolResult::structured(json!({"items":items})),
        Ok(value) => CallToolResult::structured(value),
        Err(error) => CallToolResult::structured_error(super::error_response(&error)),
    }
}

impl Workbench {
    fn new(dir: PathBuf) -> Result<Self> {
        let selected = super::selection(super::SKILLS)?;
        let skills =
            crate::extensions::Extensions::load(&dir)?.enabled_skills(&dir, selected.as_deref())?;
        let groups = super::selection(super::TOOLS)?;
        let mut tools = Self::tool_router();
        for tool in tools.list_all() {
            let group = match tool.name.split('_').nth(1) {
                Some("catalog" | "status" | "provider" | "flow") => "workspace",
                Some(key) => key,
                None => unreachable!(),
            };
            let enabled = if group == "skill" {
                !skills.is_empty()
            } else {
                groups
                    .as_ref()
                    .is_none_or(|keys| keys.iter().any(|key| key == group))
            };
            if !enabled {
                tools.remove_route(&tool.name);
            }
        }
        Ok(Self {
            dir,
            workspace: std::env::var(super::WORKSPACE_ID).unwrap_or_default(),
            fleet_clients: Arc::default(),
            skills: Arc::new(skills),
            tools,
        })
    }

    async fn request(&self, command: Command) -> Result<Value> {
        ensure!(
            !self.workspace.is_empty()
                && std::env::var(super::SESSION_ID).is_ok_and(|v| !v.is_empty()),
            t(
                "Workbench operations require a yi-code managed session identity",
                "工作台操作需要 yi-code 托管会话身份"
            )
        );
        dispatch(&self.dir, command, true).await
    }

    async fn session(&self, action: Session) -> CallToolResult {
        response(self.request(Command::Session { action }).await)
    }

    async fn fleet(&self, action: fleet::Action) -> CallToolResult {
        response(fleet::execute(&self.dir, action, true, &self.fleet_clients).await)
    }

    async fn group(&self, action: Group) -> CallToolResult {
        response(self.request(Command::Group { action }).await)
    }

    async fn configure_group_member(
        &self,
        mut created: Value,
        model: Option<String>,
        effort: Option<String>,
        speed: Option<String>,
    ) -> Result<Value> {
        if model.is_none() && effort.is_none() && speed.is_none() {
            return Ok(created);
        }
        let group_id = created["group_id"]
            .as_str()
            .and_then(|value| Uuid::parse_str(value).ok())
            .context(t(
                "Group response is missing a valid group_id",
                "群聊返回缺少有效 group_id",
            ))?;
        let member_slug = created["member_id"]
            .as_str()
            .context(t(
                "Group response is missing a valid member_id",
                "群聊返回缺少有效 member_id",
            ))?
            .to_owned();
        let configured = self
            .request(Command::Group {
                action: Group::Member {
                    action: GroupMember::Config {
                        group_id,
                        member_slug: member_slug.clone(),
                        options: ConfigOptions::from_preferences(model, effort, speed),
                    },
                },
            })
            .await
            .with_context(|| {
                crate::tf!(
                    "Group member added (group_id={group_id}, member_id={member_slug}), but configuring options failed",
                    "群成员已加入（group_id={group_id}，member_id={member_slug}），但配置选项失败"
                )
            })?;
        if let Some(body) = created.as_object_mut() {
            if let Some(status) = configured.get("status").cloned() {
                body.insert("status".to_owned(), status);
            }
            if let Some(config) = configured.get("config").cloned() {
                body.insert("config".to_owned(), config);
            }
        }
        Ok(created)
    }

    async fn schedule(&self, action: Schedule) -> CallToolResult {
        response(self.request(Command::Schedule { action }).await)
    }

    fn read(&self, name: &str) -> Result<skills::Document> {
        ensure!(
            self.skills.iter().any(|skill| skill.name == name),
            t("Enabled skill not found", "找不到已启用的技能")
        );
        skills::document(&self.dir, name)
    }
}

#[tool_router]
impl Workbench {
    #[tool(description = "List projects, workspace IDs, and provider catalog")]
    async fn yi_catalog(&self) -> CallToolResult {
        response(self.request(Command::Catalog { refresh: false }).await)
    }

    #[tool(
        description = "List paired hosts authorized for delegation. Keep the stable host ID for all follow-ups"
    )]
    async fn yi_fleet_hosts(&self) -> CallToolResult {
        self.fleet(fleet::Action::Hosts).await
    }

    #[tool(description = "Discover workspace IDs and providers on the selected host")]
    async fn yi_fleet_catalog(&self, Parameters(p): Parameters<fleet::Target>) -> CallToolResult {
        self.fleet(fleet::Action::Catalog(p)).await
    }

    #[tool(
        description = "List active sessions on the selected host, optionally in one remote workspace"
    )]
    async fn yi_fleet_sessions(
        &self,
        Parameters(p): Parameters<fleet::Sessions>,
    ) -> CallToolResult {
        self.fleet(fleet::Action::Sessions(p)).await
    }

    #[tool(
        description = "Dispatch text to a new background agent. Use a workspace from yi_fleet_catalog. Keep host_id, session_id and message_id for yi_fleet_wait"
    )]
    async fn yi_fleet_create(&self, Parameters(p): Parameters<fleet::Create>) -> CallToolResult {
        self.fleet(fleet::Action::New(Box::new(p))).await
    }

    #[tool(
        description = "Send a follow-up to a remote session by exact session ID. Use the host_id from its receipt"
    )]
    async fn yi_fleet_send(&self, Parameters(p): Parameters<fleet::SendMessage>) -> CallToolResult {
        self.fleet(fleet::Action::Send(p)).await
    }

    #[tool(description = "List Bots on the selected host")]
    async fn yi_fleet_bots(&self, Parameters(p): Parameters<fleet::Target>) -> CallToolResult {
        self.fleet(fleet::Action::Bots(p)).await
    }

    #[tool(
        description = "Run a Bot in a workspace on the same host. Use the returned host_id, session_id and message_id with yi_fleet_wait"
    )]
    async fn yi_fleet_bot(&self, Parameters(p): Parameters<fleet::RunBot>) -> CallToolResult {
        self.fleet(fleet::Action::Bot(p)).await
    }

    #[tool(
        description = "Read recent messages in a remote session, default 20. Use the receipt's host_id and session_id"
    )]
    async fn yi_fleet_read(&self, Parameters(p): Parameters<fleet::Read>) -> CallToolResult {
        self.fleet(fleet::Action::Read(p)).await
    }

    #[tool(
        description = "Check the receipt on the issuing host. Set host to host_id, id to session_id. Timeout in seconds, default 20, 0 checks once"
    )]
    async fn yi_fleet_wait(&self, Parameters(p): Parameters<fleet::Wait>) -> CallToolResult {
        self.fleet(fleet::Action::Wait(p)).await
    }

    #[tool(
        description = "Manage scheduled tasks on a host. Use action.operation list, show, run, enable, disable or save. Save starts a fresh agent or Bot in a remote workspace on each run. Pick one cadence using the host's time zone"
    )]
    async fn yi_fleet_schedule(
        &self,
        Parameters(p): Parameters<fleet::Schedules>,
    ) -> CallToolResult {
        self.fleet(fleet::Action::Schedule(p)).await
    }

    #[tool(description = "Show caller identity and currently selected window status")]
    async fn yi_status(&self) -> CallToolResult {
        let result = self.request(Command::Status).await;
        response(result.map(|status| json!({"identity":super::identity(),"status":status})))
    }

    #[tool(
        description = "Read the system flowchart from the right-side panel, including all pages, Mermaid source, current active page, and every user change (added/removed/modified/moved nodes, page renames, and unified diff). Includes live unsaved edits in the node inspector"
    )]
    async fn yi_flow_read(&self, Parameters(p): Parameters<ReadFlow>) -> CallToolResult {
        response(
            self.request(Command::Flow {
                action: Flow::Read {
                    workspace: p.workspace,
                    page: p.page,
                    changes_only: p.changes_only,
                },
            })
            .await,
        )
    }

    #[tool(
        description = "Write one or more Mermaid flowcharts into the workspace's System Flow panel on the right and open the panel automatically. Accepts raw flowchart syntax or markdown with ```mermaid blocks"
    )]
    async fn yi_flow_write(&self, Parameters(p): Parameters<WriteFlow>) -> CallToolResult {
        response(
            self.request(Command::Flow {
                action: Flow::Write {
                    workspace: p.workspace,
                    name: p.name,
                    source: p.source,
                    text: Some(p.mermaid),
                    file: None,
                    replace: p.replace,
                    no_open: !p.open.unwrap_or(true),
                },
            })
            .await,
        )
    }

    #[tool(description = "List available model IDs, reasoning effort, and speed options")]
    async fn yi_provider_models(&self, Parameters(p): Parameters<Models>) -> CallToolResult {
        response(
            self.request(Command::Provider {
                action: Provider::Models {
                    agent: p.agent,
                    refresh: false,
                },
            })
            .await,
        )
    }

    #[tool(
        description = "List sessions with queue, approvals, questions, drafts, and last active time (updated_at). parent matches exact parent session ID, archived includes archived sessions, side_chat filters collaboration panel sessions, and since filters by activity time (e.g. 7d, 24h, 2026-12-14, or RFC3339) in reverse chronological order"
    )]
    async fn yi_session_list(&self, Parameters(p): Parameters<Sessions>) -> CallToolResult {
        self.session(Session::List {
            workspace: p.workspace,
            parent: p.parent,
            archived: p.archived,
            side_chat: p.side_chat,
            since: p.since,
        })
        .await
    }

    #[tool(
        description = "Create a session in the yi-code workbench. Pass standalone=true (without notify/batch) for a regular independent session tab (especially when working independently in a new/other workspace without reporting back); for delegated work that reports back, pass text and notify=true for a single task or batch plus yi_session_batch_close for a batch. Pass allow_delegation=true only when the user asks for multi-level delegation. Keep session_id and message_id"
    )]
    async fn yi_session_create(&self, Parameters(p): Parameters<Create>) -> CallToolResult {
        self.session(Session::New {
            workspace: p.workspace.unwrap_or_else(|| self.workspace.clone()),
            agent: p.agent,
            name: p
                .name
                .unwrap_or_else(|| t("New Session", "新会话").to_string()),
            model: p.model,
            effort: p.effort,
            speed: p.speed,
            standalone: p.standalone,
            allow_delegation: p.allow_delegation,
            message: Box::new(super::SessionMessage {
                text: p.text,
                ..Default::default()
            }),
            notify: p.notify,
            batch: p.batch,
            configs: vec![],
            permission: None,
            wait: false,
            activate: false,
            extensions: super::ExtensionArgs {
                skills: p.skills.map(|names| names.join(",")),
                mcp_servers: p.mcp_servers.map(|names| names.join(",")),
                tools: p.tools.map(|names| names.join(",")),
            },
        })
        .await
    }

    #[tool(
        description = "Send a message to an independent session (queued if busy). notify=true reports back when the task finishes. batch implies notification; close the batch with yi_session_batch_close after dispatching"
    )]
    async fn yi_session_send(&self, Parameters(p): Parameters<SendMessage>) -> CallToolResult {
        self.session(Session::Send {
            id: p.id,
            message: Box::new(super::SessionMessage {
                text: Some(p.text),
                ..Default::default()
            }),
            notify: p.notify,
            batch: p.batch,
        })
        .await
    }

    #[tool(
        description = "Close a named dispatch batch for the calling session. Reports back once when all tasks reach a terminal state (injects into a running steerable turn or wakes the session when idle)"
    )]
    async fn yi_session_batch_close(
        &self,
        Parameters(p): Parameters<BatchClose>,
    ) -> CallToolResult {
        self.session(Session::BatchClose { batch: p.batch }).await
    }

    #[tool(
        description = "Read recent session messages (supports loaded sessions, local disk cache, or archived collaboration records), defaulting to 20. Filter by text substring with search or messages after a time with since (e.g. 7d, 2026-12-14, or RFC3339)"
    )]
    async fn yi_session_read(&self, Parameters(p): Parameters<ReadSession>) -> CallToolResult {
        self.session(Session::Read {
            id: p.id,
            limit: p.limit.unwrap_or(20),
            since: p.since,
            search: p.search,
        })
        .await
    }

    #[tool(
        description = "Query or wait for a reply by message receipt. timeout is in seconds (default 20; 0 checks status once). Inspect state, replies, and timed_out"
    )]
    async fn yi_session_wait(&self, Parameters(p): Parameters<Wait>) -> CallToolResult {
        self.session(Session::Wait {
            id: p.id,
            message: p.message_id,
            timeout: p.timeout.unwrap_or(20),
        })
        .await
    }

    #[tool(description = "List global Bots with their ID, name, agent, and default parameters")]
    async fn yi_bot_list(&self) -> CallToolResult {
        let result = self.request(Command::Bot { action: Bot::List }).await;
        response(result.map(|mut bots| {
            fleet::redact_bot_prompts(&mut bots);
            bots
        }))
    }

    #[tool(
        description = "Run a preset Bot task in the workbench. Pass notify=true for a single task or batch to group tasks. Pass allow_delegation=true only when the user asks for multi-level delegation"
    )]
    async fn yi_bot_run(&self, Parameters(p): Parameters<RunBot>) -> CallToolResult {
        response(
            self.request(Command::Bot {
                action: Bot::Run {
                    workspace: p.workspace.unwrap_or_else(|| self.workspace.clone()),
                    id: p.id,
                    notify: p.notify,
                    batch: p.batch,
                    allow_delegation: p.allow_delegation,
                    activate: false,
                },
            })
            .await,
        )
    }

    #[tool(
        description = "List group chats (normal sessions see groups in the specified or all workspaces; group members see only their own group)"
    )]
    async fn yi_group_list(&self, Parameters(p): Parameters<Groups>) -> CallToolResult {
        self.group(Group::List {
            workspace: p.workspace,
        })
        .await
    }

    #[tool(
        description = "Create a group chat and add the first member. Specify either agent or bot; workspace defaults to the current workspace. Optionally pass host=true to set as host, and model, effort, speed to configure the member"
    )]
    async fn yi_group_create(&self, Parameters(p): Parameters<CreateGroup>) -> CallToolResult {
        let result = match self
            .request(Command::Group {
                action: Group::Create {
                    workspace: p.workspace.unwrap_or_else(|| self.workspace.clone()),
                    name: p.name,
                    agent: p.agent,
                    bot: p.bot,
                    member: p.member,
                    host: p.host,
                },
            })
            .await
        {
            Ok(created) => {
                self.configure_group_member(created, p.model, p.effort, p.speed)
                    .await
            }
            Err(error) => Err(error),
        };
        response(result)
    }

    #[tool(
        description = "Add a member to an existing group chat. Specify either agent or bot; optionally pass host=true to set as host, and model, effort, speed to configure the member"
    )]
    async fn yi_group_add(&self, Parameters(p): Parameters<AddGroupMember>) -> CallToolResult {
        let result = match self
            .request(Command::Group {
                action: Group::Add {
                    group_id: p.group_id,
                    agent: p.agent,
                    bot: p.bot,
                    member: p.member,
                    host: p.host,
                },
            })
            .await
        {
            Ok(added) => {
                self.configure_group_member(added, p.model, p.effort, p.speed)
                    .await
            }
            Err(error) => Err(error),
        };
        response(result)
    }

    #[tool(description = "Inspect group members and their identifiers")]
    async fn yi_group_show(&self, Parameters(p): Parameters<ShowGroup>) -> CallToolResult {
        self.group(Group::Show {
            group_id: p.group_id,
        })
        .await
    }

    #[tool(description = "Read public messages in a group chat, defaulting to the latest 20")]
    async fn yi_group_read(&self, Parameters(p): Parameters<ReadGroup>) -> CallToolResult {
        self.group(Group::Read {
            group_id: p.group_id,
            limit: p.limit.unwrap_or(20),
        })
        .await
    }

    #[tool(
        description = "Send a message to a group chat. Normal sessions can mention @discuss/@讨论, @all/@全体, @member, or pass to/all; group members in the current round can use to for another member or start with @me/@我 to notify the user"
    )]
    async fn yi_group_send(&self, Parameters(p): Parameters<SendGroup>) -> CallToolResult {
        self.group(Group::Send {
            group_id: p.group_id,
            text: p.text,
            to: p.to,
            all: p.all,
        })
        .await
    }

    #[tool(
        description = "Search memory by keyword, or omit query to list all. target can be global, project, self, project:KEY, or a Bot UUID"
    )]
    async fn yi_memory_search(&self, Parameters(p): Parameters<SearchMemory>) -> CallToolResult {
        let result = self
            .request(Command::Memory {
                action: Memory::List { target: p.target },
            })
            .await;
        response(result.map(|mut doc| {
            if let Some(query) = p.query
                && let Some(entries) = doc["entries"].as_array_mut()
            {
                let query = query.trim().to_lowercase();
                entries.retain(|entry| {
                    entry["content"]
                        .as_str()
                        .is_some_and(|text| text.to_lowercase().contains(&query))
                });
            }
            doc
        }))
    }

    #[tool(
        description = "Add a memory entry, or pass 1-based index to update an existing entry. target can be global, project, self, project:KEY, or a Bot UUID"
    )]
    async fn yi_memory_write(&self, Parameters(p): Parameters<WriteMemory>) -> CallToolResult {
        let action = match p.index {
            Some(index) => Memory::Update {
                target: p.target,
                index,
                text: p.text,
            },
            None => Memory::Add {
                target: p.target,
                text: p.text,
            },
        };
        response(self.request(Command::Memory { action }).await)
    }

    #[tool(
        description = "List workbench skill names and descriptions available in the current session"
    )]
    fn yi_skill_list(&self) -> CallToolResult {
        CallToolResult::structured(json!({"items": self.skills.as_ref()}))
    }

    #[tool(
        description = "Read an enabled SKILL.md and list its local directory and relative resource paths"
    )]
    fn yi_skill_read(&self, Parameters(p): Parameters<ReadSkill>) -> CallToolResult {
        response(self.read(&p.name).map(|document| json!(document)))
    }

    #[tool(
        description = "List scheduled tasks (including next run time, target, and last run status)"
    )]
    async fn yi_schedule_list(&self, Parameters(p): Parameters<ListSchedules>) -> CallToolResult {
        self.schedule(Schedule::List { enabled: p.enabled }).await
    }

    #[tool(description = "Show details and recent run history for a scheduled task")]
    async fn yi_schedule_show(&self, Parameters(p): Parameters<ShowSchedule>) -> CallToolResult {
        self.schedule(Schedule::Show {
            id: p.id,
            limit: p.limit.unwrap_or(10),
        })
        .await
    }

    #[tool(
        description = "Create or update a scheduled task. Pick one cadence: once (YYYY-MM-DD HH:MM), every (minutes), daily (HH:MM), weekly (days@HH:MM), or cron (5 fields). Pick one target: agent (+workspace), bot (+workspace), session, or group"
    )]
    async fn yi_schedule_save(&self, Parameters(p): Parameters<SaveSchedule>) -> CallToolResult {
        let workspace = p
            .workspace
            .or_else(|| (p.agent.is_some() || p.bot.is_some()).then(|| self.workspace.clone()));
        self.schedule(Schedule::Save(Box::new(ScheduleSaveArgs {
            delegated: false,
            id: p.id,
            name: p.name,
            once: p.once,
            every: p.every,
            daily: p.daily,
            weekly: p.weekly,
            cron: p.cron,
            workspace,
            agent: p.agent,
            model: p.model,
            bot: p.bot,
            session: p.session,
            group: p.group,
            reuse_session: p.reuse_session,
            text: p.text,
            file: None,
            enabled: p.enabled,
            catch_up: p.catch_up,
        })))
        .await
    }

    #[tool(description = "Enable or pause a scheduled task")]
    async fn yi_schedule_toggle(
        &self,
        Parameters(p): Parameters<ToggleSchedule>,
    ) -> CallToolResult {
        let action = if p.enabled {
            Schedule::Enable { id: p.id }
        } else {
            Schedule::Disable { id: p.id }
        };
        self.schedule(action).await
    }

    #[tool(description = "Manually trigger a scheduled task immediately")]
    async fn yi_schedule_run(&self, Parameters(p): Parameters<ScheduleId>) -> CallToolResult {
        self.schedule(Schedule::Run { id: p.id }).await
    }

    #[tool(description = "Delete a scheduled task")]
    async fn yi_schedule_delete(&self, Parameters(p): Parameters<ScheduleId>) -> CallToolResult {
        self.schedule(Schedule::Delete {
            id: p.id,
            confirm: true,
        })
        .await
    }
}

fn resource_uri(name: &str, file: &str) -> String {
    let mut url = url::Url::parse(&format!("skill://{name}")).expect("validated skill name");
    url.path_segments_mut()
        .expect("hierarchical URI")
        .extend(file.split('/'));
    url.into()
}

fn manifest(skill: &skills::Skill) -> Skill {
    Skill::new(
        format!("skill://{}/SKILL.md", skill.name),
        SkillFrontmatter::new(&skill.name, &skill.description),
        SkillResources::Dynamic,
    )
}

#[tool_handler(router = self.tools)]
impl ServerHandler for Workbench {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_skills()
                .build(),
        )
        .with_server_info(Implementation::new("yi-code", crate::VERSION))
    }

    async fn list_skills(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListSkillsResult, ErrorData> {
        Ok(ListSkillsResult::with_all_items(
            self.skills.iter().map(manifest).collect(),
        ))
    }

    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, ErrorData> {
        self.skills
            .iter()
            .map(manifest)
            .find(|s| s.uri == request.uri)
            .map(GetSkillResult::new)
            .ok_or_else(|| {
                ErrorData::invalid_params(t("Enabled skill not found", "找不到已启用的技能"), None)
            })
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let mut resources = Vec::new();
        for skill in self.skills.iter() {
            resources.push(
                Resource::new(manifest(skill).uri, &skill.name)
                    .with_description(&skill.description)
                    .with_mime_type("text/markdown"),
            );
            let doc = self
                .read(&skill.name)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
            for file in doc.files {
                resources.push(Resource::new(resource_uri(&skill.name, &file), file));
            }
        }
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let missing = || ErrorData::resource_not_found(request.uri.clone(), None);
        let (name, _) = request
            .uri
            .strip_prefix("skill://")
            .and_then(|uri| uri.split_once('/'))
            .ok_or_else(missing)?;
        let doc = self.read(name).map_err(|_| missing())?;
        let content = if request.uri == format!("skill://{name}/SKILL.md") {
            ResourceContents::text(doc.content, request.uri).with_mime_type("text/markdown")
        } else {
            let file = doc
                .files
                .iter()
                .find(|file| resource_uri(name, file) == request.uri)
                .ok_or_else(missing)?;
            let bytes = skills::read_resource(&self.dir, name, file).map_err(|_| missing())?;
            match String::from_utf8(bytes) {
                Ok(text) => ResourceContents::text(text, request.uri),
                Err(err) => ResourceContents::blob(STANDARD.encode(err.as_bytes()), request.uri),
            }
        };
        Ok(ReadResourceResult::new(vec![content]).into())
    }
}

pub fn run(dir: PathBuf) -> Result<()> {
    let server = Workbench::new(dir)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            server
                .serve(rmcp::transport::stdio())
                .await
                .context(t("Failed to start MCP server", "启动 MCP 服务失败"))?
                .waiting()
                .await?;
            Ok(())
        })
}
