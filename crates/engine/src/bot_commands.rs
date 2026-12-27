use crate::cli;
use crate::i18n::t;
use crate::{
    agent::Agent,
    memory::{HistorySource, MAX_MEMORY_LINES, MemoryScope, MemoryStore},
    session_commands,
    store::{Bot, CallbackRequest, Conversation, Library, MessageQueues, Project, SessionLaunch},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

pub enum BotCommand {
    Now(Value),
    Save(Bot, Value),
    Delete(Uuid),
    Run {
        workspace: String,
        id: Uuid,
        launch: SessionLaunch,
        notify: bool,
        batch: Option<String>,
    },
}

pub fn validate_member_updates(
    library: &Library,
    id: Uuid,
    busy: impl Fn(&Conversation) -> bool,
) -> Result<()> {
    library
        .sessions()
        .filter(|task| task.is_group_member() && task.bot_id == Some(id))
        .try_for_each(|task| {
            ensure!(
                !busy(task),
                crate::tf!(
                    "Group member \"{}\" is busy; please save the Bot after the task finishes.",
                    "群成员「{}」正在工作，请在任务完成后保存 Bot。",
                    task.name
                )
            );
            Ok(())
        })
}

pub fn prepare_bot(
    library: &Library,
    dir: &Path,
    action: cli::Bot,
    sender: Option<&str>,
    notification_turn: bool,
) -> Result<BotCommand> {
    use cli::Bot as B;
    Ok(match action {
        B::List => BotCommand::Now(json!(library.global_bots)),
        B::Show { id } => BotCommand::Now(json!(
            library
                .global_bot(id)
                .context(t("Bot not found", "找不到指定 Bot"))?
        )),
        B::Save {
            id,
            name,
            agent,
            model,
            effort,
            fast,
            skills,
            tools,
            text,
            ..
        } => {
            require_terminal_user(sender, t("Saving Bot configuration", "保存 Bot 配置"))?;
            let id = id.unwrap_or_else(Uuid::new_v4);
            let agent = agent.into();
            let current = library.global_bot(id);
            let mut defaults = current.map(|bot| bot.defaults.clone()).unwrap_or_default();
            if current.is_some_and(|bot| bot.agent != agent) {
                defaults.fast = None;
                defaults.model = None;
            }
            if model.is_some() {
                defaults.model = model;
            }
            if let Some(effort) = effort {
                defaults.effort =
                    clap::ValueEnum::from_str(&effort, false).map_err(anyhow::Error::msg)?;
            }
            defaults.fast = fast.or(defaults.fast);
            if let Some(skills) = skills {
                let available = crate::skills::list(dir)?;
                defaults.skills =
                    bot_selection(&skills, |key| available.iter().any(|s| s.name == key))?;
            }
            if let Some(tools) = tools {
                defaults.tools = bot_selection(&tools, |key| {
                    crate::skills::TOOL_GROUPS.iter().any(|(id, _)| *id == key)
                })?;
            }
            let bot = Bot {
                id,
                name,
                agent,
                prompt: text.context(t("Task content is empty", "任务内容为空"))?,
                defaults,
            };
            BotCommand::Save(bot, json!({"bot_id": id, "scope": "global"}))
        }
        B::Delete { id, confirm } => {
            require_terminal_user(sender, t("Deleting a Bot", "删除 Bot"))?;
            ensure!(
                confirm,
                t(
                    "Please confirm Bot deletion with --confirm",
                    "请使用 --confirm 确认删除 Bot"
                )
            );
            BotCommand::Delete(id)
        }
        B::Run {
            workspace,
            id,
            activate,
            notify,
            batch,
            allow_delegation,
        } => {
            let launch = session_commands::session_launch(
                library,
                sender.map(|id| (id, notification_turn)),
                &workspace,
                activate,
                allow_delegation,
                false,
                notify || batch.is_some(),
            )?;
            BotCommand::Run {
                workspace,
                id,
                launch,
                notify,
                batch,
            }
        }
    })
}

pub fn dispatch_bot(
    library: &Library,
    queues: &mut MessageQueues,
    workspace: &str,
    id: Uuid,
    callback: Option<CallbackRequest>,
    can_use_provider: impl FnOnce(Agent) -> bool,
) -> Result<(String, Uuid, Value)> {
    let bot = library
        .global_bot(id)
        .context(t("Bot not found", "找不到指定 Bot"))?;
    ensure!(
        can_use_provider(bot.agent),
        t("Provider is currently unavailable", "供应商当前不可用")
    );
    ensure!(
        library.workspaces().any(|(_, area)| area.id == workspace),
        t("Workspace not found", "找不到指定工作区")
    );
    let slug = format!("bot-{}", Uuid::new_v4().simple());
    let (message, mut receipt) =
        queues.dispatch(&slug, bot.prompt.clone(), Default::default(), callback)?;
    receipt["scope"] = json!("global");
    receipt["workspace_id"] = json!(workspace);
    Ok((slug, message, receipt))
}

fn bot_selection(value: &str, known: impl Fn(&str) -> bool) -> Result<Option<Vec<String>>> {
    match value.trim() {
        "all" => Ok(None),
        "none" => Ok(Some(Vec::new())),
        value => {
            let mut selected = Vec::new();
            for key in value.split(',').map(str::trim) {
                ensure!(
                    known(key),
                    crate::tf!(
                        "Unknown skill or tool group: {key}",
                        "未知技能或工具组：{key}"
                    )
                );
                if !selected.iter().any(|s| s == key) {
                    selected.push(key.to_owned());
                }
            }
            Ok(Some(selected))
        }
    }
}

pub fn require_terminal_user(sender: Option<&str>, action: &str) -> Result<()> {
    ensure!(
        sender.is_none(),
        yi_session::ErrorCode::Forbidden.message(crate::tf!(
            "{action} must be performed by the user in the app or a regular terminal",
            "{action}由用户在应用或普通终端中执行"
        ))
    );
    Ok(())
}

fn current_project<'a>(library: &'a Library, sender: Option<&str>) -> Option<&'a Project> {
    sender
        .and_then(|slug| library.session_workspace(slug))
        .map(|(project, _, _)| project)
        .or_else(|| library.project())
        .filter(|project| !project.scratch)
}

fn memory_scope(library: &Library, target: &str, sender: Option<&str>) -> Result<MemoryScope> {
    let trimmed = target.trim();
    if trimmed.eq_ignore_ascii_case("global") {
        return Ok(MemoryScope::Global);
    }
    if trimmed.eq_ignore_ascii_case("self") {
        let slug = sender.context(t(
            "No session is associated with this call; cannot use --target self",
            "当前调用未关联会话，无法使用 --target self",
        ))?;
        let (_, _, session) = library
            .session_workspace(slug)
            .context(t("Current session not found", "找不到当前会话"))?;
        let bot_id = session.bot_id.context(t(
            "Current session is not a Bot session; specify --target global, project, or a Bot UUID",
            "当前会话不是 Bot 会话，请指定 --target global、project 或具体 Bot UUID",
        ))?;
        ensure!(
            library.global_bot(bot_id).is_some(),
            t(
                "The Bot associated with the current session has been removed",
                "当前会话关联的 Bot 已移除"
            )
        );
        return Ok(MemoryScope::Bot(bot_id));
    }
    if trimmed.eq_ignore_ascii_case("project") {
        let project = current_project(library, sender).context(t(
            "Not currently in a project; use --target global or --target project:<KEY> instead",
            "当前不在具体项目中，请改用 --target global 或 --target project:<KEY>",
        ))?;
        return Ok(MemoryScope::Project(project.memory_key()));
    }
    if let Some(key) = trimmed.strip_prefix("project:") {
        let key = key.trim();
        ensure!(
            library.project_by_memory_key(key).is_some(),
            t(
                "Project not found (run `memory targets` to list available project:<KEY> values)",
                "找不到指定项目（请先用 memory targets 查询可用 project:<KEY>）"
            )
        );
        return Ok(MemoryScope::Project(key.to_owned()));
    }
    let id = Uuid::parse_str(trimmed).context(t(
        "target must be global, self, project, project:<KEY>, or a valid Bot UUID (run `memory targets` to list)",
        "target 必须是 global、self、project、project:<KEY> 或有效的 Bot UUID（可用 memory targets 查询）",
    ))?;
    ensure!(
        library.global_bot(id).is_some(),
        t(
            "Bot not found (run `memory targets` to list available IDs)",
            "找不到指定 Bot（请先用 memory targets 查询可用 ID）"
        )
    );
    Ok(MemoryScope::Bot(id))
}

fn memory_actor<'a>(library: &'a Library, sender: Option<&str>) -> (HistorySource, &'a str) {
    let Some(slug) = sender else {
        return (HistorySource::Manual, "CLI");
    };
    let Some((_, _, session)) = library.session_workspace(slug) else {
        return (HistorySource::Agent, t("Agent", "智能体"));
    };
    let actor = session
        .bot_id
        .and_then(|id| library.global_bot(id))
        .map_or(session.name.as_str(), |bot| bot.name.as_str());
    (HistorySource::Agent, actor)
}

fn memory_targets(library: &Library, store: &MemoryStore, sender: Option<&str>) -> Result<Value> {
    let global_doc = store.load(&MemoryScope::Global)?;
    let self_info = sender
        .and_then(|slug| library.session_workspace(slug))
        .and_then(|(_, _, session)| session.bot_id)
        .and_then(|bot_id| {
            let bot = library.global_bot(bot_id)?;
            let doc = store.load(&MemoryScope::Bot(bot_id)).ok()?;
            Some(json!({
                "target": "self",
                "bot_id": bot_id,
                "name": bot.name,
                "count": doc.entries.len(),
                "lines": doc.line_count,
                "max_lines": doc.max_lines,
            }))
        });
    let project_info = |project: &Project| {
        let key = project.memory_key();
        let doc = store.load(&MemoryScope::Project(key.clone())).ok();
        json!({
            "target": format!("project:{key}"),
            "name": project.name(),
            "dir": project.dir,
            "count": doc.as_ref().map_or(0, |d| d.entries.len()),
            "lines": doc.as_ref().map_or(0, |d| d.line_count),
            "max_lines": MAX_MEMORY_LINES,
        })
    };
    let current_project = current_project(library, sender).map(|project| {
        let mut value = project_info(project);
        value["project_target"] = value["target"].take();
        value["target"] = json!("project");
        value
    });
    let projects: Vec<Value> = library
        .projects
        .iter()
        .filter(|p| !p.scratch)
        .map(project_info)
        .collect();
    let bots: Vec<Value> = library
        .global_bots
        .iter()
        .map(|bot| {
            let doc = store.load(&MemoryScope::Bot(bot.id)).ok();
            json!({
                "target": bot.id,
                "name": bot.name,
                "agent": bot.agent.name(),
                "count": doc.as_ref().map_or(0, |d| d.entries.len()),
                "lines": doc.as_ref().map_or(0, |d| d.line_count),
                "max_lines": MAX_MEMORY_LINES,
            })
        })
        .collect();
    Ok(json!({
        "global": {
            "target": "global",
            "label": t("Global Memory", "全局记忆"),
            "count": global_doc.entries.len(),
            "lines": global_doc.line_count,
            "max_lines": global_doc.max_lines,
        },
        "self": self_info,
        "current_project": current_project,
        "bots": bots,
        "projects": projects,
    }))
}

pub fn memory(
    library: &Library,
    dir: &Path,
    action: cli::Memory,
    sender: Option<&str>,
) -> Result<Value> {
    use cli::Memory as M;
    let store = MemoryStore::new(dir);
    let target = match &action {
        M::Targets => return memory_targets(library, &store, sender),
        M::List { target } => {
            let scope = memory_scope(library, target, sender)?;
            let doc = store.load(&scope)?;
            return Ok(json!({
                "target": target,
                "file": doc.file_path,
                "lines": doc.line_count,
                "max_lines": doc.max_lines,
                "entries": doc.entries,
            }));
        }
        M::Add { target, .. } | M::Update { target, .. } | M::Delete { target, .. } => target,
    };
    let scope = memory_scope(library, target, sender)?;
    let (source, actor) = memory_actor(library, sender);
    let (field, entry) = match &action {
        M::Add { text, .. } => ("entry", store.add(&scope, text, source, actor)?),
        M::Update { index, text, .. } => {
            ("entry", store.update(&scope, *index, text, source, actor)?)
        }
        M::Delete { index, .. } => ("removed", store.delete(&scope, *index, source, actor)?),
        M::Targets | M::List { .. } => unreachable!(),
    };
    let doc = store.load(&scope)?;
    Ok(json!({
        "target": target,
        (field): entry,
        "lines": doc.line_count,
        "max_lines": doc.max_lines,
    }))
}
