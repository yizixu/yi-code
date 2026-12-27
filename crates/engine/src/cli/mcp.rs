use super::{
    Bot, Command, ConfigOptions, Group, GroupMember, Memory, Provider, ProviderName, Schedule,
    ScheduleSaveArgs, Session, dispatch,
};
use crate::skills;
use anyhow::{Context, Result, ensure};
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
struct ScheduleId {
    id: Uuid,
}

#[derive(Clone)]
struct Workbench {
    dir: PathBuf,
    workspace: String,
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
        let mut skills = skills::list(&dir)?;
        if let Some(names) = selected {
            skills.retain(|skill| names.contains(&skill.name));
        }
        let groups = super::selection(super::TOOLS)?;
        let mut tools = Self::tool_router();
        for tool in tools.list_all() {
            let group = match tool.name.split('_').nth(1) {
                Some("catalog" | "status" | "provider") => "workspace",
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
            skills: Arc::new(skills),
            tools,
        })
    }

    async fn request(&self, command: Command) -> Result<Value> {
        ensure!(
            !self.workspace.is_empty()
                && std::env::var(super::SESSION_ID).is_ok_and(|v| !v.is_empty()),
            "工作台操作需要 yi-code 托管会话身份"
        );
        dispatch(&self.dir, command, true).await
    }

    async fn session(&self, action: Session) -> CallToolResult {
        response(self.request(Command::Session { action }).await)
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
            .context("群聊返回缺少有效 group_id")?;
        let member_slug = created["member_id"]
            .as_str()
            .context("群聊返回缺少有效 member_id")?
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
                format!(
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

    fn read(&self, name: &str) -> Result<String> {
        ensure!(
            self.skills.iter().any(|skill| skill.name == name),
            "找不到已启用的技能"
        );
        skills::read(&self.dir, name)
    }
}

#[tool_router]
impl Workbench {
    #[tool(description = "查询项目、工作区 ID 和供应商目录")]
    async fn yi_catalog(&self) -> CallToolResult {
        response(self.request(Command::Catalog { refresh: false }).await)
    }

    #[tool(description = "查看调用者 identity 和窗口当前选中项 status")]
    async fn yi_status(&self) -> CallToolResult {
        let result = self.request(Command::Status).await;
        response(result.map(|status| json!({"identity":super::identity(),"status":status})))
    }

    #[tool(description = "查看可用模型 ID、思考程度和速度选项")]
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
        description = "列出会话及队列、审批、追问、草稿和最近活跃时间 updated_at。parent 精确匹配发起会话 ID，archived 包含归档，side_chat 筛选协作面板会话，since 按活跃时间筛选（如 7d、24h、2026-12-14 或 RFC3339）并倒序排列"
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
        description = "在 yi-code 工作台创建会话。新开独立常规会话（尤其在新建/其他工作区独立工作、无需回传汇总）传 standalone=true 且不传 notify/batch；需要协作回传时单任务传 text 和 notify=true，批量传 batch 并调用 yi_session_batch_close。仅在用户要求多层协作时传 allow_delegation=true。保留 session_id 和 message_id"
    )]
    async fn yi_session_create(&self, Parameters(p): Parameters<Create>) -> CallToolResult {
        self.session(Session::New {
            workspace: p.workspace.unwrap_or_else(|| self.workspace.clone()),
            agent: p.agent,
            name: p.name.unwrap_or_else(|| "新会话".to_string()),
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
        })
        .await
    }

    #[tool(
        description = "向独立会话发送消息，忙时排队。notify=true 在任务结束时自动回传。batch 隐含通知，派发完用 yi_session_batch_close 收批"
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
        description = "关闭调用会话的同名派发批次。全部任务进入终态后统一回传一次（支持插话的运行中轮次自动注入，否则空闲时唤醒）"
    )]
    async fn yi_session_batch_close(
        &self,
        Parameters(p): Parameters<BatchClose>,
    ) -> CallToolResult {
        self.session(Session::BatchClose { batch: p.batch }).await
    }

    #[tool(
        description = "读取最近的会话消息（支持已加载会话、离线本地缓存或已归档协助记录），默认 20 条。可用 search 按正文子串搜索，since（如 7d、2026-12-14 或 RFC3339）筛选指定时间之后的消息"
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
        description = "按发送回执查询或等待回复。timeout 单位秒，默认 20，0 仅查状态。检查 state、replies 和 timed_out"
    )]
    async fn yi_session_wait(&self, Parameters(p): Parameters<Wait>) -> CallToolResult {
        self.session(Session::Wait {
            id: p.id,
            message: p.message_id,
            timeout: p.timeout.unwrap_or(20),
        })
        .await
    }

    #[tool(description = "列出全局 Bot 的 ID、名称、智能体和默认参数")]
    async fn yi_bot_list(&self) -> CallToolResult {
        let result = self.request(Command::Bot { action: Bot::List }).await;
        response(result.map(|mut bots| {
            if let Some(items) = bots.as_array_mut() {
                for bot in items {
                    if let Some(fields) = bot.as_object_mut() {
                        fields.remove("prompt");
                    }
                }
            }
            bots
        }))
    }

    #[tool(
        description = "在工作台运行 Bot 预设任务，单任务传 notify=true 或用 batch 分组。仅在用户要求多层协作时传 allow_delegation=true"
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

    #[tool(description = "列出群聊（普通会话可见指定或全部工作区群聊，群成员仅见所在群）")]
    async fn yi_group_list(&self, Parameters(p): Parameters<Groups>) -> CallToolResult {
        self.group(Group::List {
            workspace: p.workspace,
        })
        .await
    }

    #[tool(
        description = "创建群聊并添加首位成员。agent 与 bot 二选一，workspace 默认为当前工作区；可传 host=true 设为主持人，也可直接传 model、effort、speed 配置该成员"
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
        description = "向已有群聊添加成员。agent 与 bot 二选一；可传 host=true 设为主持人，也可直接传 model、effort、speed 配置该成员"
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

    #[tool(description = "查看群成员及其标识")]
    async fn yi_group_show(&self, Parameters(p): Parameters<ShowGroup>) -> CallToolResult {
        self.group(Group::Show {
            group_id: p.group_id,
        })
        .await
    }

    #[tool(description = "读取群内公开消息，默认最近 20 条")]
    async fn yi_group_read(&self, Parameters(p): Parameters<ReadGroup>) -> CallToolResult {
        self.group(Group::Read {
            group_id: p.group_id,
            limit: p.limit.unwrap_or(20),
        })
        .await
    }

    #[tool(
        description = "向群聊发消息。普通会话可发 @讨论、@全体、@成员名 或指定 to/all；群成员在当前轮次用 to 指定其他成员或以 @我 开头提醒用户"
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
        description = "按关键词查询记忆，省略 query 列出全部。target 可为 global、project、self、项目键 project:KEY 或 Bot UUID"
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
        description = "新增记忆。传入从 1 开始的 index 更新该条。target 为 global、project、self、project:KEY 或 Bot UUID"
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

    #[tool(description = "查询当前会话可用的工作台技能名称和适用场景")]
    fn yi_skill_list(&self) -> CallToolResult {
        CallToolResult::structured(json!({"items": self.skills.as_ref()}))
    }

    #[tool(description = "按名称读取一份已启用的 SKILL.md")]
    fn yi_skill_read(&self, Parameters(p): Parameters<ReadSkill>) -> CallToolResult {
        response(
            self.read(&p.name)
                .map(|content| json!({"name":p.name,"content":content})),
        )
    }

    #[tool(description = "列出定时任务（含下次执行时间、目标与上次执行状态）")]
    async fn yi_schedule_list(&self, Parameters(p): Parameters<ListSchedules>) -> CallToolResult {
        self.schedule(Schedule::List { enabled: p.enabled }).await
    }

    #[tool(description = "查看单个定时任务详情与最近执行记录")]
    async fn yi_schedule_show(&self, Parameters(p): Parameters<ShowSchedule>) -> CallToolResult {
        self.schedule(Schedule::Show {
            id: p.id,
            limit: p.limit.unwrap_or(10),
        })
        .await
    }

    #[tool(
        description = "新建或更新定时任务。调度参数五选一：once(YYYY-MM-DD HH:MM)、every(分钟)、daily(HH:MM)、weekly(星期@HH:MM)、cron(5字段)。目标参数四选一：agent(+workspace)、bot(+workspace)、session、group"
    )]
    async fn yi_schedule_save(&self, Parameters(p): Parameters<SaveSchedule>) -> CallToolResult {
        let workspace = p
            .workspace
            .or_else(|| (p.agent.is_some() || p.bot.is_some()).then(|| self.workspace.clone()));
        self.schedule(Schedule::Save(Box::new(ScheduleSaveArgs {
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

    #[tool(description = "启用或暂停指定定时任务")]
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

    #[tool(description = "立即手动触发执行一次指定定时任务")]
    async fn yi_schedule_run(&self, Parameters(p): Parameters<ScheduleId>) -> CallToolResult {
        self.schedule(Schedule::Run { id: p.id }).await
    }

    #[tool(description = "删除指定定时任务")]
    async fn yi_schedule_delete(&self, Parameters(p): Parameters<ScheduleId>) -> CallToolResult {
        self.schedule(Schedule::Delete {
            id: p.id,
            confirm: true,
        })
        .await
    }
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
            .ok_or_else(|| ErrorData::invalid_params("找不到已启用的技能", None))
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let resources = self
            .skills
            .iter()
            .map(|s| {
                Resource::new(manifest(s).uri, &s.name)
                    .with_description(&s.description)
                    .with_mime_type("text/markdown")
            })
            .collect();
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let skill = self
            .skills
            .iter()
            .find(|s| manifest(s).uri == request.uri)
            .ok_or_else(|| ErrorData::resource_not_found(request.uri.clone(), None))?;
        let text = self
            .read(&skill.name)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        let content = ResourceContents::text(text, request.uri).with_mime_type("text/markdown");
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
                .context("启动 MCP 服务失败")?
                .waiting()
                .await?;
            Ok(())
        })
}
