use crate::{
    cli::{Bot, Client, Command, Project, ProviderName, Session, Workspace},
    i18n::t,
    tf,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Debug, Default)]
pub struct Update {
    pub project: Option<PathBuf>,
    pub workspace: Option<String>,
    pub session: Option<String>,
    pub warning: Option<String>,
}

pub fn new_session(workspace: String, agent: ProviderName) -> Command {
    Command::Session {
        action: Session::New {
            workspace,
            agent,
            name: t("New chat", "新会话").into(),
            model: None,
            effort: None,
            speed: None,
            permission: None,
            configs: Vec::new(),
            wait: false,
            message: Box::default(),
            extensions: Default::default(),
            activate: false,
            standalone: true,
            notify: false,
            allow_delegation: false,
            batch: None,
        },
    }
}

enum Expected {
    Project,
    Workspace,
    Session(String),
    Archive(Vec<String>),
    Applied { restored: Option<String> },
}

/// A single mutation. Selecting the returned target is local to the client.
pub fn execute(client: &Client, command: Command) -> Result<Update> {
    let expected = match &command {
        Command::Project {
            action: Project::Add { .. },
        } => {
            ensure!(
                client.cloud_id().is_none(),
                t(
                    "Choose a project folder on the host",
                    "请在主机上选择项目目录"
                )
            );
            Expected::Project
        }
        Command::Workspace {
            action: Workspace::Create { .. },
        } => Expected::Workspace,
        Command::Session {
            action: Session::New { workspace, .. },
        }
        | Command::Bot {
            action: Bot::Run { workspace, .. },
        } => Expected::Session(workspace.clone()),
        Command::Session {
            action: Session::Archive { ids },
        } => Expected::Archive(ids.clone()),
        Command::Session {
            action: Session::Restore { id },
        } => Expected::Applied {
            restored: Some(id.clone()),
        },
        Command::Session {
            action: Session::Delete { .. },
        }
        | Command::Workspace {
            action: Workspace::Edit { .. } | Workspace::Delete { .. },
        } => Expected::Applied { restored: None },
        _ => bail!(t("Unsupported workbench operation", "工作台不支持此操作")),
    };
    expected.update(client.call_connected(command)?)
}

impl Expected {
    fn update(self, receipt: Value) -> Result<Update> {
        let field = |key: &str| receipt[key].as_str().filter(|s| !s.trim().is_empty());
        let mut update = Update {
            warning: field("warning").map(str::to_owned),
            ..Update::default()
        };
        match self {
            Self::Project => {
                let path = field("path").context(t(
                    "Host did not return the project directory",
                    "宿主未返回项目目录",
                ))?;
                update.project = Some(PathBuf::from(path));
            }
            Self::Workspace => {
                let id = field("id").context(t(
                    "Host did not return the new workspace ID",
                    "宿主未返回新工作区 ID",
                ))?;
                update.workspace = Some(id.to_owned());
            }
            Self::Session(workspace) => {
                ensure!(
                    receipt["workspace_id"] == workspace,
                    t(
                        "Host did not confirm the target workspace",
                        "宿主未确认目标工作区"
                    )
                );
                let id = field("session_id").context(t(
                    "Host did not return the new session ID",
                    "宿主未返回新会话 ID",
                ))?;
                update.workspace = Some(workspace);
                update.session = Some(id.to_owned());
            }
            Self::Archive(ids) => {
                if let Some(skipped) = archive_warning(ids, receipt)? {
                    update.warning = Some(match update.warning {
                        Some(warning) => format!("{warning}\n{skipped}"),
                        None => skipped,
                    });
                }
            }
            Self::Applied { restored } => {
                ensure!(
                    receipt["applied"] == true,
                    t("Host did not confirm the operation", "宿主未确认操作")
                );
                update.session = restored;
            }
        }
        Ok(update)
    }
}

#[derive(Deserialize)]
struct ArchiveReceipt {
    archived: Vec<String>,
    skipped: Vec<Skipped>,
}

#[derive(Deserialize)]
struct Skipped {
    id: String,
    reason: String,
}

fn archive_warning(mut ids: Vec<String>, receipt: Value) -> Result<Option<String>> {
    let invalid = t(
        "Host did not confirm the archive request",
        "宿主未确认归档请求",
    );
    let ArchiveReceipt { archived, skipped } = serde_json::from_value(receipt).context(invalid)?;
    let mut returned: Vec<_> = archived
        .iter()
        .chain(skipped.iter().map(|s| &s.id))
        .collect();
    ids.sort_unstable();
    returned.sort_unstable();
    ensure!(!ids.is_empty() && returned.into_iter().eq(&ids), invalid);
    if skipped.is_empty() {
        return Ok(None);
    }
    if ids.len() == 1 {
        bail!("{}", skipped[0].reason);
    }
    let reasons = skipped
        .iter()
        .map(|s| format!("{} · {}", s.id, s.reason))
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(!archived.is_empty(), "{reasons}");
    Ok(Some(tf!(
        "Some sessions could not be archived:\n{reasons}",
        "以下会话未能归档：\n{reasons}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn archive_checks_all_ids_and_keeps_the_host_reason() -> Result<()> {
        let receipt = json!({"archived": ["b"], "skipped": [{"id": "a", "reason": "busy"}]});
        let expected = Expected::Archive(vec!["a".into(), "b".into()]);
        let update = expected.update(receipt.clone())?;
        assert!(update.warning.unwrap().contains("a · busy"));
        assert!(
            Expected::Archive(vec!["a".into(), "c".into()])
                .update(receipt)
                .is_err()
        );

        let skipped = json!({"archived": [], "skipped": [{"id": "a", "reason": "busy"}]});
        let error = Expected::Archive(vec!["a".into()])
            .update(skipped)
            .unwrap_err();
        assert_eq!(error.to_string(), "busy");
        Ok(())
    }

    #[test]
    fn restored_session_with_cleanup_warning_is_still_selected() -> Result<()> {
        let expected = Expected::Applied {
            restored: Some("chat-a".into()),
        };
        let update = expected.update(json!({"applied": true, "warning": "cleanup"}))?;
        assert_eq!(update.session.as_deref(), Some("chat-a"));
        assert_eq!(update.warning.as_deref(), Some("cleanup"));
        Ok(())
    }
}
