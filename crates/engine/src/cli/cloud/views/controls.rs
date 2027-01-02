use super::{
    pages::{Config, PARAMETERS, Tasks},
    *,
};
use serde_json::json;
use std::{
    collections::{BTreeSet, HashSet},
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::time::{Instant, sleep};
use yi_session::question::Question;

// 同一个会话的手机操作要串联完成版本检查和命令提交。
static CONTROLLING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

pub(super) struct Control<'a>(&'a str);

impl<'a> Control<'a> {
    pub(super) fn acquire(id: &'a str) -> Option<Self> {
        if CONTROLLING.lock().unwrap().insert(id.to_owned()) {
            Some(Self(id))
        } else {
            None
        }
    }
}

impl Drop for Control<'_> {
    fn drop(&mut self) {
        CONTROLLING.lock().unwrap().remove(self.0);
    }
}

fn parse_string_list(value: &Value, label: &str) -> Result<BTreeSet<String>> {
    let items = value.as_array().context(rejected(label))?;
    let mut set = BTreeSet::new();
    for item in items {
        let name = nonblank(item)
            .filter(|s| trim(s) == *s && !s.contains(',') && !s.contains('\0'))
            .context(rejected(label))?;
        set.insert(name.to_owned());
    }
    Ok(set)
}

fn parse_extension_args(value: &Value) -> Result<cli::ExtensionArgs> {
    let obj = value.as_object().context(rejected("请检查扩展挂载参数"))?;
    let to_arg = |key: &str, label: &'static str| -> Result<Option<String>> {
        let Some(raw) = obj.get(key) else {
            return Ok(None);
        };
        if raw.is_null() {
            return Ok(None);
        }
        let set = parse_string_list(raw, label)?;
        if set.is_empty() {
            Ok(Some("none".to_owned()))
        } else {
            Ok(Some(set.into_iter().collect::<Vec<_>>().join(",")))
        }
    };
    Ok(cli::ExtensionArgs {
        skills: to_arg("skills", "请检查技能名称")?,
        mcp_servers: to_arg("mcpServers", "请检查 MCP 服务名称")?,
        tools: to_arg("tools", "请检查工具组名称")?,
    })
}

fn format_group_text(text: &str, mode: Option<&str>) -> String {
    if mode == Some("discuss") {
        let trimmed = text.trim_start();
        if !trimmed.starts_with("@讨论") && !trimmed.to_ascii_lowercase().starts_with("@discuss")
        {
            return format!("@讨论 {text}");
        }
    }
    text.to_owned()
}

fn parse_provider_name(raw: &str) -> Result<cli::ProviderName> {
    serde_json::from_value::<cli::ProviderName>(json!(raw.to_ascii_lowercase()))
        .map_err(|_| rejected("智能体类型无效").into())
}

impl Host<'_> {
    pub(super) async fn mutate(&self, route: Route<'_>, body: &Value) -> Result<Value> {
        match route {
            Route::Create(workspace) => self.create(workspace, body).await,
            Route::CreateGroup(workspace) => self.create_group(workspace, body).await,
            Route::ScheduleAction(id) => self.schedule_action(id, body).await,
            Route::Group {
                workspace,
                id,
                resource,
            } => {
                let lock_key = format!("group:{id}");
                let _control = Control::acquire(&lock_key)
                    .context(ErrorCode::Conflict.message("正在处理此群聊的操作，请稍后刷新"))?;
                match resource {
                    GroupResource::Messages => self.send_group(workspace, id, body).await,
                    GroupResource::Control => self.control_group(workspace, id, body).await,
                    GroupResource::Detail => unreachable!("POST 路由已经校验"),
                }
            }
            Route::Session {
                workspace,
                id,
                resource,
            } => {
                let _control = Control::acquire(id)
                    .context(ErrorCode::Conflict.message("正在处理此会话的操作，请稍后刷新"))?;
                match resource {
                    Resource::Tasks => self.control(workspace, id, body).await,
                    Resource::Config => {
                        serde_json::to_value(self.change_config(workspace, id, body).await?)
                            .map_err(Into::into)
                    }
                    Resource::Extensions => self.change_extensions(workspace, id, body).await,
                    Resource::Answer => self.answer_question(workspace, id, body).await,
                    Resource::Archive => self.set_archived(workspace, id, body).await,
                    Resource::Read => self.mark_read(workspace, id, body).await,
                    Resource::Messages => self.send(workspace, id, body).await,
                    Resource::Conversation => unreachable!("POST 路由已经校验"),
                }
            }
            _ => unreachable!("POST 路由已经校验"),
        }
    }

    async fn create(&self, workspace: &str, body: &Value) -> Result<Value> {
        let payload = body
            .as_object()
            .context(rejected("请指定智能体并检查会话参数"))?;
        if let Some(raw_bot_id) = payload.get("botId") {
            let bot_id = raw_bot_id
                .as_str()
                .and_then(uuid)
                .context(rejected("Bot ID 无效"))?;
            ensure!(
                payload
                    .keys()
                    .all(|k| matches!(k.as_str(), "botId" | "text")),
                rejected("请检查 Bot 会话参数")
            );
            let receipt = self
                .query_detail(Command::Bot {
                    action: cli::Bot::Run {
                        workspace: workspace.to_owned(),
                        id: bot_id,
                        activate: false,
                        notify: false,
                        batch: None,
                        allow_delegation: false,
                    },
                })
                .await?;
            let id = field(&receipt, "session_id")?;
            ensure!(
                id.starts_with("bot-") && session_id(id) && receipt["workspace_id"] == workspace,
                invalid_response()
            );
            if let Some(text) = payload.get("text").and_then(nonblank) {
                let _ = self
                    .session(Session::Send {
                        id: id.to_owned(),
                        message: message(Some(text)),
                        notify: false,
                        batch: None,
                    })
                    .await?;
            }
            return Ok(json!({"id": id}));
        }

        let invalid = || rejected("请指定智能体并检查会话参数");
        ensure!(
            payload.iter().all(|(key, value)| {
                if key == "extensions" {
                    return value.is_object();
                }
                (matches!(key.as_str(), "agent" | "name" | "text")
                    || PARAMETERS.iter().any(|&(field, _)| field == key))
                    && nonblank(value).is_some()
            }),
            invalid()
        );
        let agent = body["agent"].as_str().context(invalid())?;
        let name = body["name"].as_str().map(trim);
        ensure!(
            name.is_none_or(|name| name.chars().count() <= 80)
                && body["name"]
                    .as_str()
                    .is_none_or(|name| !name.contains(['\r', '\n', '\0'])),
            rejected("会话名称须为 1 至 80 个字符的单行文本")
        );
        let extensions = match payload.get("extensions") {
            Some(raw) => parse_extension_args(raw)?,
            None => cli::ExtensionArgs::default(),
        };
        let providers = self.providers().await?;
        let provider = providers
            .iter()
            .find(|item| item["agent"] == agent)
            .context(rejected("智能体已不可用，请刷新后重新选择"))?;
        for (field, _) in PARAMETERS {
            if let Some(value) = body[field].as_str() {
                ensure!(
                    items(&provider[field])?
                        .iter()
                        .any(|option| option["value"] == value),
                    rejected("模型或参数已不可用，请刷新后重新选择")
                );
            }
        }
        let agent = parse_provider_name(agent)?;
        let text = body["text"].as_str();
        let receipt = self
            .query_detail(Command::Session {
                action: Session::New {
                    workspace: workspace.to_owned(),
                    agent,
                    name: name.unwrap_or("New Session").to_owned(),
                    model: body["model"].as_str().map(str::to_owned),
                    effort: body["effort"].as_str().map(str::to_owned),
                    speed: body["speed"].as_str().map(str::to_owned),
                    permission: None,
                    configs: Vec::new(),
                    wait: false,
                    message: message(text),
                    extensions,
                    activate: false,
                    standalone: true,
                    notify: false,
                    allow_delegation: false,
                    batch: None,
                },
            })
            .await?;
        let id = field(&receipt, "session_id")?;
        ensure!(
            id.starts_with("chat-")
                && session_id(id)
                && receipt["workspace_id"] == workspace
                && (text.is_none() || receipt["message_id"].is_string()),
            invalid_response()
        );
        Ok(json!({"id": id}))
    }

    async fn send(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        let invalid = || rejected("请求体须只包含非空的 text 字符串");
        ensure!(
            body.as_object().is_some_and(|body| body.len() == 1),
            invalid()
        );
        let text = nonblank(&body["text"]).context(invalid())?;
        self.owned_session(workspace, id, false).await?;
        let receipt = self
            .session(Session::Send {
                id: id.to_owned(),
                message: message(Some(text)),
                notify: false,
                batch: None,
            })
            .await?;
        ensure!(receipt["session_id"] == id, invalid_response());
        Ok(json!({"state": field(&receipt, "state")?}))
    }

    async fn answer_question(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        let invalid = || rejected("请检查提问回答内容");
        let payload = body.as_object().context(invalid())?;
        let request = body["request"].as_str().and_then(uuid).context(invalid())?;
        let action = body["action"].as_str().context(invalid())?;
        let (decline, cancel, values) = match action {
            "submit" => {
                ensure!(payload.len() == 3, invalid());
                let raw_values = payload.get("values").context(invalid())?;
                ensure!(raw_values.is_object(), invalid());
                (false, false, Some(raw_values.clone()))
            }
            "decline" => {
                ensure!(payload.len() == 2, invalid());
                (true, false, None)
            }
            "cancel" => {
                ensure!(payload.len() == 2, invalid());
                (false, true, None)
            }
            _ => return Err(invalid().into()),
        };

        self.owned_session(workspace, id, false).await?;
        let details = self.session(Session::Show { id: id.to_owned() }).await?;
        ensure!(
            details["id"] == id
                && details["workspace_id"] == workspace
                && details["status"] != "archived",
            session_not_found()
        );
        let changed = || ErrorCode::Conflict.message("当前问题已变化，请刷新后重新查看");
        if details["approvals"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            return Err(changed().into());
        }
        let first = details["questions"]
            .as_array()
            .and_then(|list| list.first())
            .context(changed())?;
        let current_id = first["id"].as_str().and_then(uuid).context(changed())?;
        ensure!(current_id == request, changed());
        if let Some(ref submitted) = values {
            let question: Question =
                serde_json::from_value(first.clone()).map_err(|_| invalid_response())?;
            question
                .answer_from_json(submitted)
                .map_err(|err| ErrorCode::Rejected.message(err.to_string()))?;
        }
        let receipt = self
            .query_detail(Command::Session {
                action: Session::Answer {
                    id: id.to_owned(),
                    request,
                    file: None,
                    decline,
                    cancel,
                    values,
                },
            })
            .await?;
        ensure!(
            receipt["accepted"] == true
                && receipt["request_id"].as_str().and_then(uuid) == Some(request),
            invalid_response()
        );
        Ok(json!({"accepted": true, "requestId": request}))
    }

    async fn change_extensions(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        let invalid = || rejected("请检查扩展配置参数");
        let payload = body.as_object().context(invalid())?;
        let action = body["action"].as_str().context(invalid())?;
        self.owned_session(workspace, id, false).await?;

        let receipt = if action == "reset" {
            ensure!(payload.len() == 1, invalid());
            self.query_detail(Command::Session {
                action: Session::Extensions {
                    action: cli::SessionExtensions::Reset { id: id.to_owned() },
                },
            })
            .await?
        } else if action == "set" {
            ensure!(
                payload.len() == 4
                    && payload.contains_key("skills")
                    && payload.contains_key("mcpServers")
                    && payload.contains_key("tools"),
                invalid()
            );
            let want_skills = parse_string_list(&body["skills"], "请检查技能列表")?;
            let want_mcp = parse_string_list(&body["mcpServers"], "请检查 MCP 服务列表")?;
            let want_tools = parse_string_list(&body["tools"], "请检查工具组列表")?;
            let current = self
                .query_detail(Command::Session {
                    action: Session::Extensions {
                        action: cli::SessionExtensions::List { id: id.to_owned() },
                    },
                })
                .await?;
            let cur_set = |key: &str| -> BTreeSet<String> {
                current[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            };
            let cur_skills = cur_set("skills");
            let cur_mcp = cur_set("mcp_servers");
            let cur_tools = cur_set("tools");

            if want_skills.is_empty() && want_mcp.is_empty() && want_tools.is_empty() {
                self.query_detail(Command::Session {
                    action: Session::Extensions {
                        action: cli::SessionExtensions::Clear { id: id.to_owned() },
                    },
                })
                .await?
            } else {
                let add_skills: Vec<_> = want_skills.difference(&cur_skills).cloned().collect();
                let add_mcp: Vec<_> = want_mcp.difference(&cur_mcp).cloned().collect();
                let add_tools: Vec<_> = want_tools.difference(&cur_tools).cloned().collect();
                let mut added_tools = Vec::<String>::new();
                let mut latest = current.clone();
                if !add_skills.is_empty() || !add_mcp.is_empty() || !add_tools.is_empty() {
                    latest = self
                        .query_detail(Command::Session {
                            action: Session::Extensions {
                                action: cli::SessionExtensions::Add {
                                    id: id.to_owned(),
                                    names: cli::ExtensionNames {
                                        skills: add_skills,
                                        mcp_servers: add_mcp,
                                        tools: add_tools,
                                    },
                                },
                            },
                        })
                        .await?;
                    added_tools = latest["added_tools"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                }
                let linked_set: BTreeSet<&str> = added_tools.iter().map(String::as_str).collect();
                let rem_skills: Vec<_> = cur_skills.difference(&want_skills).cloned().collect();
                let rem_mcp: Vec<_> = cur_mcp.difference(&want_mcp).cloned().collect();
                let rem_tools: Vec<_> = cur_tools
                    .difference(&want_tools)
                    .filter(|t| !linked_set.contains(t.as_str()))
                    .cloned()
                    .collect();
                if !rem_skills.is_empty() || !rem_mcp.is_empty() || !rem_tools.is_empty() {
                    latest = self
                        .query_detail(Command::Session {
                            action: Session::Extensions {
                                action: cli::SessionExtensions::Remove {
                                    id: id.to_owned(),
                                    names: cli::ExtensionNames {
                                        skills: rem_skills,
                                        mcp_servers: rem_mcp,
                                        tools: rem_tools,
                                    },
                                },
                            },
                        })
                        .await?;
                }
                if !added_tools.is_empty() {
                    latest["added_tools"] = json!(added_tools);
                }
                latest
            }
        } else {
            return Err(invalid().into());
        };

        Ok(json!({
            "custom": receipt["custom"].as_bool().unwrap_or(false),
            "hasBot": receipt.get("bot_id").is_some_and(|v| !v.is_null()),
            "skills": receipt["skills"].as_array().cloned().unwrap_or_default(),
            "mcpServers": receipt["mcp_servers"].as_array().cloned().unwrap_or_default(),
            "tools": receipt["tools"].as_array().cloned().unwrap_or_default(),
            "addedTools": receipt["added_tools"].as_array().cloned().unwrap_or_default(),
        }))
    }

    async fn create_group(&self, workspace: &str, body: &Value) -> Result<Value> {
        let payload = body.as_object().context(rejected("请检查群聊创建参数"))?;
        let name = nonblank(&body["name"])
            .map(trim)
            .filter(|n| n.chars().count() <= 80 && !n.contains(['\r', '\n', '\0']))
            .context(rejected("群聊名称须为 1 至 80 个字符的单行文本"))?;
        let members = payload
            .get("members")
            .and_then(Value::as_array)
            .filter(|list| !list.is_empty() && list.len() <= 8)
            .context(rejected("群聊需包含 1 至 8 名成员"))?;
        let mode = payload.get("mode").and_then(Value::as_str);
        ensure!(
            matches!(mode, None | Some("auto" | "all" | "discuss")),
            rejected("群聊发送模式无效")
        );

        let mut parsed_members = Vec::with_capacity(members.len());
        for raw in members {
            let obj = raw.as_object().context(rejected("群成员格式无效"))?;
            let bot_id = match obj.get("botId") {
                Some(Value::Null) | None => None,
                Some(v) => Some(v.as_str().and_then(uuid).context(rejected("Bot ID 无效"))?),
            };
            let agent = match (bot_id, obj.get("agent")) {
                (Some(_), None | Some(Value::Null)) => None,
                (None, Some(v)) => Some(parse_provider_name(
                    v.as_str().context(rejected("智能体类型无效"))?,
                )?),
                _ => return Err(rejected("成员须指定智能体或 Bot 之一").into()),
            };
            let member_name = obj
                .get("name")
                .and_then(nonblank)
                .map(trim)
                .map(str::to_owned);
            let is_host = obj.get("host").and_then(Value::as_bool).unwrap_or(false);
            parsed_members.push((agent, bot_id, member_name, is_host));
        }

        let (first_agent, first_bot, first_name, first_host) = parsed_members[0].clone();
        let created = self
            .query_detail(Command::Group {
                action: cli::Group::Create {
                    workspace: workspace.to_owned(),
                    name: name.to_owned(),
                    agent: first_agent,
                    bot: first_bot,
                    member: first_name,
                    host: first_host,
                },
            })
            .await?;
        let group_id = created["group_id"]
            .as_str()
            .and_then(uuid)
            .context(invalid_response())?;

        for (agent, bot, member, host) in parsed_members.into_iter().skip(1) {
            self.query_detail(Command::Group {
                action: cli::Group::Add {
                    group_id,
                    agent,
                    bot,
                    member,
                    host,
                },
            })
            .await?;
        }

        if let Some(raw_text) = payload.get("text").and_then(nonblank) {
            let text = format_group_text(raw_text, mode);
            let _ = self
                .query_detail(Command::Group {
                    action: cli::Group::Send {
                        group_id,
                        text,
                        to: None,
                        all: mode == Some("all"),
                    },
                })
                .await?;
        }

        Ok(json!({ "id": group_id }))
    }

    async fn send_group(&self, workspace: &str, group_id: Uuid, body: &Value) -> Result<Value> {
        let payload = body.as_object().context(rejected("请检查群聊消息"))?;
        let raw_text = nonblank(&body["text"]).context(rejected("消息内容不能为空"))?;
        let mode = payload.get("mode").and_then(Value::as_str);
        let to = payload.get("to").and_then(nonblank).map(str::to_owned);
        ensure!(
            matches!(mode, None | Some("auto" | "all" | "discuss")),
            rejected("发送模式无效")
        );
        ensure!(
            !(mode == Some("all") && to.is_some()),
            rejected("不能同时指定 @全体 与具体成员")
        );
        self.owned_group(workspace, group_id).await?;
        let text = if to.is_some() {
            raw_text.to_owned()
        } else {
            format_group_text(raw_text, mode)
        };
        let receipt = self
            .query_detail(Command::Group {
                action: cli::Group::Send {
                    group_id,
                    text,
                    to,
                    all: mode == Some("all"),
                },
            })
            .await?;
        Ok(json!({
            "roundId": receipt["round_id"],
            "members": receipt["members"],
        }))
    }

    async fn control_group(&self, workspace: &str, group_id: Uuid, body: &Value) -> Result<Value> {
        let invalid = || rejected("请检查群聊操作参数");
        let payload = body.as_object().context(invalid())?;
        let action = body["action"].as_str().context(invalid())?;
        self.owned_group(workspace, group_id).await?;

        match action {
            "stop" => {
                let member = payload.get("member").and_then(nonblank).map(str::to_owned);
                self.query_detail(Command::Group {
                    action: cli::Group::Stop { group_id, member },
                })
                .await?;
                Ok(json!({ "accepted": true }))
            }
            "read" => {
                self.query_detail(Command::Group {
                    action: cli::Group::Mentions {
                        group_id: Some(group_id),
                        clear: true,
                    },
                })
                .await?;
                Ok(json!({ "accepted": true }))
            }
            "host" => {
                let clear = payload
                    .get("clear")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let member_slug = if clear {
                    None
                } else {
                    Some(nonblank(&body["member"]).context(invalid())?.to_owned())
                };
                self.query_detail(Command::Group {
                    action: cli::Group::Host {
                        group_id,
                        member_slug,
                        clear,
                    },
                })
                .await?;
                Ok(json!({ "accepted": true }))
            }
            "add-member" => {
                let bot_id = match payload.get("botId") {
                    Some(Value::Null) | None => None,
                    Some(v) => Some(v.as_str().and_then(uuid).context(invalid())?),
                };
                let agent = match (bot_id, payload.get("agent")) {
                    (Some(_), None | Some(Value::Null)) => None,
                    (None, Some(v)) => Some(parse_provider_name(v.as_str().context(invalid())?)?),
                    _ => return Err(invalid().into()),
                };
                let member = payload
                    .get("name")
                    .and_then(nonblank)
                    .map(trim)
                    .map(str::to_owned);
                let host = payload
                    .get("host")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let receipt = self
                    .query_detail(Command::Group {
                        action: cli::Group::Add {
                            group_id,
                            agent,
                            bot: bot_id,
                            member,
                            host,
                        },
                    })
                    .await?;
                Ok(json!({
                    "accepted": true,
                    "memberId": receipt["member_id"],
                }))
            }
            "remove-member" => {
                let member_slug = nonblank(&body["member"]).context(invalid())?.to_owned();
                self.query_detail(Command::Group {
                    action: cli::Group::Remove {
                        group_id,
                        member_slug,
                    },
                })
                .await?;
                Ok(json!({ "accepted": true }))
            }
            "rename" => {
                let name = nonblank(&body["name"])
                    .map(trim)
                    .filter(|n| n.chars().count() <= 80 && !n.contains(['\r', '\n', '\0']))
                    .context(rejected("群聊名称须为 1 至 80 个字符的单行文本"))?
                    .to_owned();
                self.query_detail(Command::Group {
                    action: cli::Group::Rename { group_id, name },
                })
                .await?;
                Ok(json!({ "accepted": true }))
            }
            "delete" => {
                self.query_detail(Command::Group {
                    action: cli::Group::Delete {
                        group_id,
                        confirm: true,
                    },
                })
                .await?;
                Ok(json!({ "accepted": true }))
            }
            "open-member" => {
                let member_slug = nonblank(&body["member"]).context(invalid())?.to_owned();
                self.query_detail(Command::Group {
                    action: cli::Group::Member {
                        action: cli::GroupMember::Open {
                            group_id,
                            member_slug,
                        },
                    },
                })
                .await?;
                Ok(json!({ "accepted": true }))
            }
            _ => Err(invalid().into()),
        }
    }

    async fn schedule_action(&self, id: Uuid, body: &Value) -> Result<Value> {
        let invalid = || rejected("请检查定时任务操作参数");
        let payload = body.as_object().context(invalid())?;
        ensure!(payload.len() == 1, invalid());
        let action = body["action"].as_str().context(invalid())?;
        let command = match action {
            "enable" => cli::Schedule::Enable { id },
            "disable" => cli::Schedule::Disable { id },
            "run" => cli::Schedule::Run { id },
            _ => return Err(invalid().into()),
        };
        let receipt = self
            .query_detail(Command::Schedule { action: command })
            .await?;
        let mut response = json!({
            "accepted": true,
            "id": id,
        });
        if let Some(enabled) = receipt["enabled"].as_bool() {
            response["enabled"] = json!(enabled);
        }
        if let Some(run_id) = receipt["run_id"].as_str() {
            response["runId"] = json!(run_id);
        }
        Ok(response)
    }

    async fn mark_read(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        ensure!(
            body.as_object().is_some_and(|body| body.is_empty()),
            rejected("已读请求体须为空对象")
        );
        self.owned_session(workspace, id, false).await?;
        let receipt = self
            .session(Session::MarkRead { id: id.to_owned() })
            .await?;
        ensure!(receipt["id"] == id, invalid_response());
        Ok(json!({"id": id, "status": field(&receipt, "status")?}))
    }

    async fn set_archived(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        let action = body["action"].as_str();
        ensure!(
            body.as_object().is_some_and(|body| body.len() == 1)
                && matches!(action, Some("archive" | "restore")),
            rejected("请指定归档或恢复操作")
        );
        let archive = action == Some("archive");
        self.owned_session(workspace, id, !archive).await?;
        if !archive {
            let receipt = self.session(Session::Restore { id: id.to_owned() }).await?;
            ensure!(receipt["applied"] == true, invalid_response());
            let mut result = json!({"id": id, "archived": false});
            if let Some(warning) = receipt.get("warning") {
                ensure!(warning.is_string(), invalid_response());
                result["warning"] = warning.clone();
            }
            return Ok(result);
        }
        let receipt = self
            .session(Session::Archive {
                ids: vec![id.to_owned()],
            })
            .await?;
        if let Some(item) = receipt["skipped"]
            .as_array()
            .and_then(|items| items.first())
            && item["id"] == id
        {
            let reason = item["reason"]
                .as_str()
                .filter(|reason| {
                    matches!(
                        *reason,
                        "后台会话正在接回"
                            | "无法读取待发队列"
                            | "有排队消息"
                            | "有待审批操作"
                            | "有待回答的问题"
                            | "会话运行中"
                            | "有待处理的协作任务"
                            | "有未发送的草稿或附件"
                            | "尚未发送消息的临时会话"
                            | "会话正在连接或配置"
                            | "有尚未确认的消息"
                    )
                })
                .unwrap_or("会话状态已变化，请刷新后重试");
            return Err(ErrorCode::Conflict
                .message(format!("无法归档，{reason}"))
                .into());
        }
        ensure!(receipt["archived"] == json!([id]), invalid_response());
        Ok(json!({"id": id, "archived": true}))
    }

    async fn change_config(&self, workspace: &str, id: &str, body: &Value) -> Result<Config> {
        let invalid = || rejected("请检查会话配置和选项");
        let payload = body.as_object().context(invalid())?;
        if payload.len() == 1 && body["action"] == "connect" {
            let mut current = self.config(workspace, id).await?;
            if current.status != "offline" {
                return Ok(current);
            }
            self.connect(id).await?;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                sleep(Duration::from_millis(500)).await;
                current = self.config(workspace, id).await?;
                if !matches!(current.status.as_str(), "offline" | "connecting")
                    || Instant::now() >= deadline
                {
                    return Ok(current);
                }
            }
        }
        let field = body["field"]
            .as_str()
            .filter(|key| PARAMETERS.iter().any(|&(field, _)| field == *key))
            .context(invalid())?;
        let version = body["version"]
            .as_str()
            .filter(|version| hex(version, 64))
            .context(invalid())?;
        let value = nonblank(&body["value"])
            .filter(|value| trim(value) == *value && !value.contains('\0'))
            .context(invalid())?;
        ensure!(payload.len() == 3, invalid());
        let current = self.config(workspace, id).await?;
        let changed = || ErrorCode::Conflict.message("会话状态或配置已变化，请刷新后重新选择");
        ensure!(current.editable && current.version == version, changed());
        let slot = current
            .fields
            .iter()
            .find(|slot| slot.field == field)
            .context(changed())?;
        ensure!(
            slot.options.iter().any(|option| option.value == value),
            changed()
        );
        if slot.current == value {
            return Ok(current);
        }
        let options = cli::ConfigOptions::from_preferences(
            (field == "model").then(|| value.to_owned()),
            (field == "effort").then(|| value.to_owned()),
            (field == "speed").then(|| value.to_owned()),
        );
        let receipt = self
            .session(Session::Config {
                id: id.to_owned(),
                options,
            })
            .await?;
        let updated = current.with_receipt(&receipt)?;
        ensure!(
            updated
                .fields
                .iter()
                .any(|slot| slot.field == field && slot.current == value),
            ErrorCode::Conflict.message("工作台未确认该选项，请刷新配置")
        );
        Ok(updated)
    }

    async fn control(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        let control = TaskControl::parse(body)?;
        let current = self.tasks(workspace, id).await?;
        let receipt = self.session(control.command(id, &current)?).await?;
        control.confirm(&receipt)?;
        Ok(json!({"accepted": true}))
    }
}

fn nonblank(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !trim(text).is_empty())
}

fn message(text: Option<&str>) -> Box<cli::SessionMessage> {
    Box::new(cli::SessionMessage {
        text: text.map(str::to_owned),
        ..Default::default()
    })
}

enum TaskAction {
    Dequeue(Uuid),
    MoveToFront(Uuid),
    Steer(Uuid),
    Resume,
    Cancel,
    Open,
}

pub(super) struct TaskControl<'a> {
    version: &'a str,
    action: TaskAction,
}

impl<'a> TaskControl<'a> {
    pub(super) fn parse(body: &'a Value) -> Result<Self> {
        let invalid = || rejected("请检查任务操作和消息 ID");
        let payload = body.as_object().context(invalid())?;
        let version = body["version"]
            .as_str()
            .filter(|version| hex(version, 64))
            .context(invalid())?;
        let action = match (body["action"].as_str(), payload.len()) {
            (Some(action @ ("dequeue" | "move-to-front" | "steer")), 3) => {
                let message = body["message"].as_str().and_then(uuid).context(invalid())?;
                match action {
                    "dequeue" => TaskAction::Dequeue(message),
                    "move-to-front" => TaskAction::MoveToFront(message),
                    _ => TaskAction::Steer(message),
                }
            }
            (Some("resume"), 2) => TaskAction::Resume,
            (Some("cancel"), 2) => TaskAction::Cancel,
            (Some("open"), 2) => TaskAction::Open,
            _ => return Err(invalid().into()),
        };
        Ok(Self { action, version })
    }

    pub(super) fn command(&self, id: &str, current: &Tasks) -> Result<Session> {
        ensure!(self.version == current.version, task_conflict());
        let id = id.to_owned();
        let pending = matches!(
            current.status.as_str(),
            "awaiting_approval" | "awaiting_answer"
        );
        let running = current.status == "running";
        let position = |message| {
            current
                .queue
                .iter()
                .position(|item| item.id == message && !item.notification)
                .context(task_conflict())
        };
        Ok(match self.action {
            TaskAction::Dequeue(message) => {
                position(message)?;
                Session::Dequeue { id, message }
            }
            TaskAction::MoveToFront(message) => {
                ensure!(position(message)? != 0, task_conflict());
                Session::MoveToFront { id, message }
            }
            TaskAction::Steer(message) => {
                position(message)?;
                ensure!(
                    running && current.can_steer && current.active_turn_id.is_some(),
                    task_conflict()
                );
                Session::Steer {
                    id,
                    message,
                    turn: current.active_turn_id,
                }
            }
            TaskAction::Resume => {
                ensure!(
                    !current.queue.is_empty()
                        && !pending
                        && !running
                        && current.status != "connecting",
                    task_conflict()
                );
                Session::Resume { id }
            }
            TaskAction::Cancel => {
                ensure!(running || pending, task_conflict());
                Session::Cancel {
                    id,
                    message: current.active_turn_id,
                }
            }
            TaskAction::Open => {
                ensure!(pending, task_conflict());
                Session::Open { id }
            }
        })
    }

    pub(super) fn confirm(&self, receipt: &Value) -> Result<()> {
        match self.action {
            TaskAction::Dequeue(message)
            | TaskAction::MoveToFront(message)
            | TaskAction::Steer(message) => {
                ensure!(
                    receipt["message_id"].as_str().and_then(uuid) == Some(message),
                    invalid_response()
                );
            }
            _ => {}
        }
        match self.action {
            TaskAction::Cancel | TaskAction::Resume | TaskAction::Steer(_) => {
                ensure!(receipt["accepted"] == true, invalid_response())
            }
            TaskAction::Open => ensure!(receipt["applied"] == true, invalid_response()),
            _ => {}
        }
        Ok(())
    }
}
