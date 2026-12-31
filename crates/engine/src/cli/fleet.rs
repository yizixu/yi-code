//! 已配对主机间的受限派单。只传递任务参数，回执和调度状态均以目标引擎为准。
use super::{
    Bot, Command, ErrorCode, Schedule, Session, SessionExtensions, SessionMessage, cloud, dispatch,
};
use crate::i18n::t;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, sync::Mutex};
use yi_session::schedule::ScheduleTarget;

mod args;
#[cfg(test)]
mod tests;

pub use args::Action;
use args::session;
pub(super) use args::{Create, Read, RunBot, Schedules, SendMessage, Sessions, Target, Wait};

fn extensions(id: &str) -> Command {
    session(Session::Extensions {
        action: SessionExtensions::List { id: id.to_owned() },
    })
}

fn has_fleet(tools: &Value) -> Result<bool> {
    let tools = tools
        .as_array()
        .context(t("Missing tool selection", "缺少工具组列表"))?;
    Ok(tools.iter().any(|tool| tool == "fleet"))
}

// 每次派单都询问当前单宿主，确保移除工具组后已经启动的 MCP 也立即失去权限。
async fn check_sender(dir: &Path) -> Result<()> {
    let id = super::active_session_id().unwrap_or_default();
    let env_workspace = std::env::var(super::WORKSPACE_ID)
        .ok()
        .filter(|s| !s.is_empty());
    let env_tools = super::selection(super::TOOLS)?;
    let denied = || {
        ErrorCode::Forbidden.message(t(
            "A managed session needs the fleet tool group and permission to delegate",
            "托管会话需要挂载 fleet 工具组并获得派单权限",
        ))
    };
    ensure!(
        !id.is_empty()
            && env_tools
                .as_ref()
                .is_none_or(|tools| tools.iter().any(|key| key == "fleet")),
        denied()
    );
    let info = dispatch(dir, session(Session::Show { id: id.clone() }), false).await?;
    ensure!(
        info["id"] == id
            && info["workspace_id"].as_str().is_some_and(|ws| {
                !ws.is_empty()
                    && env_workspace
                        .as_deref()
                        .is_none_or(|expected| expected == ws)
            })
            && info["status"] != "archived"
            && (info["helper_for"].is_null() || info["allow_delegation"] == true),
        denied()
    );
    let mounted = dispatch(dir, extensions(&id), false).await?;
    ensure!(
        mounted["session_id"] == id && has_fleet(&mounted["tools"])?,
        denied()
    );
    Ok(())
}

pub fn run(dir: &Path, action: Action) -> Result<Value> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(execute(
            dir,
            action,
            super::is_managed_runtime(),
            &Clients::default(),
        ))
}

fn resolve_host<'a>(
    hosts: &'a [cloud::Host],
    target: &str,
    managed: bool,
) -> Result<&'a cloud::Host> {
    let denied = || {
        ErrorCode::Forbidden.message(t(
            "Use an authorized host ID from fleet hosts",
            "请使用 fleet hosts 列出的已授权主机 ID",
        ))
    };
    // 回执始终指向原主机。授权撤销后，同名设备也不能接收这条请求。
    let host = if let Some(host) = hosts.iter().find(|host| host.id == target) {
        host
    } else {
        ensure!(!managed, denied());
        let mut matches = hosts.iter().filter(|host| host.name == target);
        let host = matches.next().context(denied())?;
        ensure!(
            matches.next().is_none(),
            ErrorCode::Conflict.message(t(
                "Ambiguous host name, use the host ID",
                "主机名重复，请指定主机 ID",
            ))
        );
        host
    };
    ensure!(authorized(host), denied());
    Ok(host)
}

fn authorized(host: &cloud::Host) -> bool {
    host.delegate && host.role == cloud::Role::Owner && host.workspace.is_none()
}

pub(super) type Clients = Mutex<HashMap<String, super::Client>>;

pub(super) async fn execute(
    dir: &Path,
    action: Action,
    managed: bool,
    clients: &Clients,
) -> Result<Value> {
    if managed {
        check_sender(dir).await?;
    }
    let hosts = cloud::hosts(dir)?;
    let Some((target, command)) = action.request() else {
        return Ok(Value::Array(
            hosts
                .iter()
                .filter(|host| authorized(host))
                .map(|host| json!({"id": host.id, "name": host.name}))
                .collect(),
        ));
    };
    let host = resolve_host(&hosts, &target, managed)?;
    // A running MCP server shares its encrypted channels across tool calls.
    // Authorization above and the on-wire permission check run on every request.
    let client = {
        let mut clients = clients.lock().unwrap();
        clients.retain(|id, _| hosts.iter().any(|h| &h.id == id && authorized(h)));
        match clients.entry(host.id.clone()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(cloud::delegated(dir, &host.id)?).clone()
            }
        }
    };
    let bot_list = matches!(command, Command::Bot { action: Bot::List });
    let mut result = client.request_async(command, false).await?;
    if bot_list {
        redact_bot_prompts(&mut result);
    }
    if result.is_array() {
        result = json!({"items": result});
    }
    let receipt = result.as_object_mut().context(t(
        "Invalid task receipt from host",
        "主机返回的派单回执格式无效",
    ))?;
    receipt.insert("host_id".into(), json!(host.id));
    receipt.insert("host".into(), json!(host.name));
    Ok(result)
}

pub(super) fn redact_bot_prompts(bots: &mut Value) {
    if let Some(items) = bots.as_array_mut() {
        for bot in items {
            if let Some(fields) = bot.as_object_mut() {
                fields.remove("prompt");
            }
        }
    }
}

fn plain_message(message: &SessionMessage) -> bool {
    message.file.is_none()
        && message.attach.is_empty()
        && message.attachments.is_empty()
        && message
            .text
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty() && crate::skills::mentions(text).is_empty())
}

/// 客户端和目标主机都只接受可由上面的派单参数构造的命令。
pub(super) fn check_delegated(command: &Command) -> Result<()> {
    let allowed = match command {
        Command::Catalog { refresh: false } | Command::Bot { action: Bot::List } => true,
        Command::Session { action } => match action {
            Session::List {
                archived: false,
                side_chat: false,
                parent: None,
                since: None,
                ..
            }
            | Session::Wait { .. }
            | Session::Read { .. } => true,
            Session::New {
                workspace,
                message,
                extensions,
                configs,
                permission: None,
                effort: None,
                speed: None,
                wait: false,
                activate: false,
                standalone: false,
                notify: false,
                allow_delegation: false,
                batch: None,
                ..
            } => {
                !workspace.trim().is_empty()
                    && configs.is_empty()
                    && extensions.is_empty()
                    && plain_message(message)
            }
            Session::Send {
                message,
                notify: false,
                batch: None,
                ..
            } => plain_message(message),
            _ => false,
        },
        Command::Bot {
            action:
                Bot::Run {
                    workspace,
                    activate: false,
                    notify: false,
                    batch: None,
                    allow_delegation: false,
                    ..
                },
        } => !workspace.trim().is_empty(),
        Command::Schedule {
            action:
                Schedule::List { .. }
                | Schedule::Show { .. }
                | Schedule::Run { .. }
                | Schedule::Enable { .. }
                | Schedule::Disable { .. },
        } => true,
        Command::Schedule {
            action: Schedule::Save(args),
        } => {
            args.id.is_none()
                && args.session.is_none()
                && args.group.is_none()
                && args.file.is_none()
                && args
                    .workspace
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty())
                && args.agent.is_some() != args.bot.is_some()
                && (args.model.is_none() || args.agent.is_some())
                && args.reuse_session == Some(false)
                && args
                    .text
                    .as_deref()
                    .is_none_or(|text| crate::skills::mentions(text).is_empty())
        }
        _ => false,
    };
    ensure!(
        allowed,
        ErrorCode::Forbidden.message(t(
            "This operation is not permitted for delegated work",
            "跨机派单无权执行此操作",
        ))
    );
    Ok(())
}

/// 在目标端核实已存在的会话、Bot 和定时任务，禁止借它们继续派单。
pub(super) async fn check_target(dir: &Path, command: &mut Command, name: &str) -> Result<()> {
    check_delegated(command)?;
    let denied = || {
        ErrorCode::Forbidden.message(t(
            "Use a fresh agent or a target without the fleet tool group",
            "请选择新智能体或未挂载 fleet 工具组的目标",
        ))
    };
    let bot = match &*command {
        Command::Session {
            action: Session::Send { id, .. },
        } => {
            let mounted = dispatch(dir, extensions(id), false).await?;
            ensure!(
                mounted["session_id"] == *id && !has_fleet(&mounted["tools"])?,
                denied()
            );
            None
        }
        Command::Bot {
            action: Bot::Run { id, .. },
        } => Some(*id),
        Command::Schedule {
            action: Schedule::Save(args),
        } => args.bot,
        Command::Schedule {
            action: Schedule::Run { id } | Schedule::Enable { id } | Schedule::Disable { id },
        } => {
            let query = Command::Schedule {
                action: Schedule::Show { id: *id, limit: 1 },
            };
            let mut task = dispatch(dir, query, false).await?;
            ensure!(
                task["prompt"]
                    .as_str()
                    .is_some_and(|text| crate::skills::mentions(text).is_empty()),
                denied()
            );
            match serde_json::from_value(task["target"].take())? {
                ScheduleTarget::Agent {
                    reuse_session: false,
                    ..
                } => None,
                ScheduleTarget::Bot {
                    bot_id,
                    reuse_session: false,
                    ..
                } => Some(bot_id),
                _ => return Err(denied().into()),
            }
        }
        _ => None,
    };
    if let Some(id) = bot {
        let bot = dispatch(
            dir,
            Command::Bot {
                action: Bot::Show { id },
            },
            false,
        )
        .await?;
        ensure!(
            !has_fleet(&bot["defaults"]["extensions"]["tools"])?,
            denied()
        );
    }
    // 仅用配对记录中的设备名标识消息来源。去掉控制符、双向标记和技能引用分隔符。
    let text = match command {
        Command::Session {
            action: Session::New { message, .. } | Session::Send { message, .. },
        } => &mut message.text,
        Command::Schedule {
            action: Schedule::Save(args),
        } => {
            args.delegated = true;
            &mut args.text
        }
        _ => return Ok(()),
    };
    if let Some(text) = text.as_mut().filter(|s| !s.trim().is_empty()) {
        let name: String = name
            .chars()
            .take(64)
            .filter(|ch| ch.is_alphanumeric() || " -_.".contains(*ch))
            .collect();
        *text = crate::tf!(
            "Task delegated by paired device \"{name}\"\n\n{text}",
            "来自配对设备「{name}」的跨机派单\n\n{text}"
        );
    }
    Ok(())
}
