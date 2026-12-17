use super::{Bot, Command, Group, Memory, Provider, ProviderName, Session, dispatch};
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
        Err(error) => CallToolResult::structured_error(json!({"error":format!("{error:#}")})),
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
        dispatch(&self.dir, command).await
    }

    async fn session(&self, action: Session) -> CallToolResult {
        response(self.request(Command::Session { action }).await)
    }

    async fn group(&self, action: Group) -> CallToolResult {
        response(self.request(Command::Group { action }).await)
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
        description = "列出会话及队列、审批、追问和草稿状态。parent 精确匹配发起会话 ID，archived 包含归档，side_chat 筛选协作面板会话"
    )]
    async fn yi_session_list(&self, Parameters(p): Parameters<Sessions>) -> CallToolResult {
        self.session(Session::List {
            workspace: p.workspace,
            parent: p.parent,
            archived: p.archived,
            side_chat: p.side_chat,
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
            text: p.text,
            notify: p.notify,
            batch: p.batch,
            configs: vec![],
            permission: None,
            wait: false,
            file: None,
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
            text: Some(p.text),
            notify: p.notify,
            batch: p.batch,
            file: None,
        })
        .await
    }

    #[tool(
        description = "关闭调用会话的同名派发批次。全部任务进入终态后只唤醒一次，可直接结束当前轮次"
    )]
    async fn yi_session_batch_close(
        &self,
        Parameters(p): Parameters<BatchClose>,
    ) -> CallToolResult {
        self.session(Session::BatchClose { batch: p.batch }).await
    }

    #[tool(description = "读取最近的会话消息或已归档协助记录，默认 20 条")]
    async fn yi_session_read(&self, Parameters(p): Parameters<ReadSession>) -> CallToolResult {
        self.session(Session::Read {
            id: p.id,
            limit: p.limit.unwrap_or(20),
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

    #[tool(description = "列出调用者所在的群聊")]
    async fn yi_group_list(&self, Parameters(p): Parameters<Groups>) -> CallToolResult {
        self.group(Group::List {
            workspace: p.workspace,
        })
        .await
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

    #[tool(description = "在当前群聊轮次用 to 指定成员 slug，或以 @我 开头提醒用户")]
    async fn yi_group_send(&self, Parameters(p): Parameters<SendGroup>) -> CallToolResult {
        self.group(Group::Send {
            group_id: p.group_id,
            text: p.text,
            to: p.to,
            all: false,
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
        .with_server_info(Implementation::new("yi-code", env!("CARGO_PKG_VERSION")))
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
