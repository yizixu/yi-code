use crate::{
    cli::Script,
    i18n::t,
    store::{Library, ProjectScript},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

pub enum ScriptCommand {
    Reply(Value),
    Save(usize, ProjectScript, Value),
    Delete(usize, Uuid, Value),
    Run {
        dir: PathBuf,
        script: ProjectScript,
        activate: bool,
        value: Value,
    },
}

fn resolve_project(
    library: &Library,
    workspace: Option<&str>,
    sender: Option<&str>,
) -> Result<(usize, String, PathBuf)> {
    let pair = if let Some(id) = workspace {
        library.workspace_index(id).context(t(
            "Project workspace not found (scripts are only supported in project workspaces)",
            "找不到指定项目工作区（脚本仅支持项目工作区）",
        ))?
    } else if let Some(slug) = sender
        && let Some((p, w)) = library
            .projects
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.scratch)
            .find_map(|(pi, p)| {
                p.workspaces
                    .iter()
                    .enumerate()
                    .find(|(_, w)| w.sessions.iter().any(|s| s.slug == slug))
                    .map(|(wi, _)| (pi, wi))
            })
    {
        (p, w)
    } else if let Some(p) = library.selected
        && let Some(project) = library.projects.get(p)
        && !project.scratch
        && let Some(w) = project.selected
    {
        (p, w)
    } else {
        anyhow::bail!(
            "{}",
            t(
                "Please select a project workspace or specify a project workspace ID with --workspace",
                "请先选中项目工作区或通过 --workspace 指定项目工作区 ID"
            )
        );
    };
    let project = &library.projects[pair.0];
    let ws = &project.workspaces[pair.1];
    Ok((pair.0, ws.id.clone(), ws.directory(project).to_path_buf()))
}

fn script_json(script: &ProjectScript) -> Value {
    json!({"id":script.id, "name":script.name, "command":script.command, "description":script.description})
}

pub fn script(library: &Library, action: Script, sender: Option<&str>) -> Result<ScriptCommand> {
    let workspace = match &action {
        Script::List { workspace }
        | Script::Show { workspace, .. }
        | Script::Add { workspace, .. }
        | Script::Update { workspace, .. }
        | Script::Delete { workspace, .. }
        | Script::Run { workspace, .. } => workspace,
    };
    let (index, workspace, dir) = resolve_project(library, workspace.as_deref(), sender)?;
    let project = &library.projects[index];
    let mut value = json!({"project":project.name(), "workspace_id":workspace});
    let find = |name: &str| {
        project
            .find_script(name)
            .with_context(|| crate::tf!("Script \"{name}\" not found", "找不到脚本「{name}」"))
    };
    let mut item = match action {
        Script::List { .. } => {
            value["scripts"] = Value::Array(project.scripts.iter().map(script_json).collect());
            return Ok(ScriptCommand::Reply(value));
        }
        Script::Show { script, .. } => {
            value["script"] = script_json(find(&script)?);
            return Ok(ScriptCommand::Reply(value));
        }
        Script::Run {
            script, activate, ..
        } => {
            let script = find(&script)?.clone();
            value["script"] = script_json(&script);
            return Ok(ScriptCommand::Run {
                dir,
                script,
                activate: activate || sender.is_none(),
                value,
            });
        }
        Script::Delete { script, .. } => {
            let script = find(&script)?;
            value["deleted_id"] = json!(script.id);
            value["name"] = json!(script.name);
            return Ok(ScriptCommand::Delete(index, script.id, value));
        }
        Script::Add {
            name,
            command,
            description,
            ..
        } => ProjectScript {
            id: Uuid::new_v4(),
            name,
            command,
            description,
        },
        Script::Update {
            script,
            name,
            command,
            description,
            ..
        } => {
            let existing = find(&script)?.clone();
            ProjectScript {
                id: existing.id,
                name: name.unwrap_or(existing.name),
                command: command.unwrap_or(existing.command),
                description: description.unwrap_or(existing.description),
            }
        }
    };
    item.normalize()?;
    value["script"] = script_json(&item);
    Ok(ScriptCommand::Save(index, item, value))
}
