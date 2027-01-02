//! Project the host's directory and session list into the workbench's in-memory model.
use super::{Client, Command, ProviderName, Session};
use crate::{
    agent::Agent,
    i18n::t,
    session_commands,
    store::{Bot, Conversation, Library, Project, WorkArea},
    workspace::View,
};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Local};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};
use uuid::Uuid;
use yi_session::SessionStatus;

mod commands;
pub use commands::{Update, execute, new_session};

#[derive(Default)]
pub struct Desktop {
    pub view: View,
    pub providers: Vec<ProviderName>,
    pub states: HashMap<String, State>,
}

fn session_list() -> Command {
    Command::Session {
        action: Session::List {
            workspace: None,
            archived: true,
            side_chat: false,
            parent: None,
            since: None,
        },
    }
}

pub fn load(client: &Client) -> Result<Desktop> {
    let catalog = client.call_connected(Command::Catalog { refresh: false })?;
    let sessions = client.call_connected(session_list())?;
    project(catalog, sessions)
}

pub fn cached(client: &Client) -> Option<Desktop> {
    let catalog = client.cached(&Command::Catalog { refresh: false })?;
    let sessions = client.cached(&session_list())?;
    project(catalog, sessions).ok()
}

#[derive(Clone, Debug, Deserialize)]
pub struct State {
    pub status: String,
    pub unread: bool,
    pub queue_count: usize,
    pub pending_approvals: usize,
    pub pending_questions: usize,
    pub updated_at: Option<DateTime<Local>>,
    pub error: Option<String>,
    pub provider_session_id: Option<String>,
}

impl State {
    pub fn session_status(&self) -> SessionStatus {
        match self.status.as_str() {
            "awaiting_approval" => SessionStatus::Approval,
            "awaiting_answer" => SessionStatus::Question,
            "failed" => SessionStatus::Failed,
            "running" => SessionStatus::Running,
            "connecting" => SessionStatus::Connecting,
            "queued" => SessionStatus::Queued,
            "unread" => SessionStatus::Unread,
            "ready" => SessionStatus::Ready,
            _ => SessionStatus::Offline,
        }
    }
}

#[derive(Deserialize)]
struct Catalog {
    current: Current,
    workspaces: Vec<WorkspaceRow>,
    providers: Vec<Provider>,
    #[serde(default)]
    global_bots: Vec<BotSummary>,
    #[serde(default)]
    empty_projects: Vec<EmptyProject>,
}

#[derive(Deserialize)]
struct Current {
    project_index: Option<usize>,
    workspace_id: Option<String>,
    session_id: Option<String>,
}

#[derive(Deserialize)]
struct WorkspaceRow {
    id: String,
    name: String,
    project: PathBuf,
    project_name: String,
    worktree: Option<PathBuf>,
    selected_session_id: Option<String>,
    scratch: bool,
}

#[derive(Deserialize)]
struct EmptyProject {
    index: usize,
    path: PathBuf,
    name: String,
}

#[derive(Deserialize)]
struct Provider {
    agent: ProviderName,
    available: bool,
}

#[derive(Deserialize)]
struct BotSummary {
    id: Uuid,
    name: String,
    agent: Agent,
    #[serde(default)]
    avatar: Option<crate::bot_avatar::BotAvatar>,
}

#[derive(Deserialize)]
struct SessionRow {
    id: String,
    workspace_id: String,
    name: String,
    agent: String,
    closed: bool,
    draft: bool,
    bot_id: Option<Uuid>,
    helper_for: Option<String>,
    allow_delegation: bool,
    #[serde(flatten)]
    state: State,
}

fn activate(area: &mut WorkArea, id: &str) -> bool {
    let Some(index) = area
        .sessions
        .iter()
        .position(|s| s.slug == id && !s.archived && s.is_regular())
    else {
        return false;
    };
    area.sessions[index].closed = false;
    area.selected = Some(index);
    true
}

/// The paths identify resources on the host. Never activate a local checkout or a Store.
pub fn project(catalog: Value, sessions: Value) -> Result<Desktop> {
    let catalog: Catalog = serde_json::from_value(catalog)?;
    let rows: Vec<SessionRow> = serde_json::from_value(sessions)?;
    let mut desktop = Desktop {
        providers: catalog
            .providers
            .into_iter()
            .filter(|provider| provider.available)
            .map(|provider| provider.agent)
            .collect(),
        ..Desktop::default()
    };
    let library = &mut desktop.view.library;
    library.global_bots = catalog
        .global_bots
        .into_iter()
        .map(|bot| Bot {
            id: bot.id,
            name: bot.name,
            agent: bot.agent,
            prompt: String::new(),
            defaults: Default::default(),
            avatar: bot.avatar,
        })
        .collect();
    let mut by_workspace: HashMap<String, Vec<Conversation>> = HashMap::new();
    for row in rows {
        let agent = Agent::ALL
            .into_iter()
            .find(|agent| agent.name() == row.agent)
            .context(t("Unknown session agent", "未知会话智能体"))?;
        let task = Conversation {
            name: row.name,
            slug: row.id.clone(),
            agent,
            archived: row.state.status == "archived",
            closed: row.closed,
            draft: row.draft,
            pending_bot_topic: false,
            bot_id: row.bot_id,
            helper_for: row.helper_for,
            allow_delegation: row.allow_delegation,
            // The attached workbench opens every listed session in its main chat.
            side_chat: false,
            schedule_id: None,
            acp: None,
            permission_mode: None,
            session_config: Default::default(),
            extensions: None,
        };
        ensure!(
            desktop.states.insert(row.id, row.state).is_none(),
            t("Duplicate session ID", "会话 ID 重复")
        );
        by_workspace.entry(row.workspace_id).or_default().push(task);
    }
    // The host emits workspaces in project order and sessions in tab order.
    for row in catalog.workspaces {
        if library
            .projects
            .last()
            .is_none_or(|project| project.dir != row.project || project.scratch != row.scratch)
        {
            library.projects.push(Project {
                scratch: row.scratch,
                name: Some(row.project_name),
                dir: row.project,
                workspaces: Vec::new(),
                selected: Some(0),
                scripts: Vec::new(),
            });
        }
        let mut area = WorkArea {
            sessions: by_workspace.remove(&row.id).unwrap_or_default(),
            id: row.id,
            name: row.name,
            worktree: row.worktree,
            groups: Vec::new(),
            selected: None,
        };
        area.restore_selection(row.selected_session_id);
        library.projects.last_mut().unwrap().workspaces.push(area);
    }
    ensure!(
        by_workspace.is_empty(),
        t(
            "The host directory changed while reading sessions",
            "读取会话时主机目录发生变化"
        )
    );
    for empty in catalog.empty_projects {
        ensure!(
            empty.index <= library.projects.len(),
            t("Invalid project order", "项目顺序有误")
        );
        library.projects.insert(
            empty.index,
            Project {
                scratch: false,
                name: Some(empty.name),
                dir: empty.path,
                workspaces: Vec::new(),
                selected: None,
                scripts: Vec::new(),
            },
        );
    }
    let current = catalog.current;
    library.selected = current
        .project_index
        .filter(|&i| i < library.projects.len());
    if let Some(id) = current.workspace_id.as_deref() {
        select(library, Some(id), None);
    }
    if let Some(id) = current.session_id.as_deref()
        && library
            .session_workspace(id)
            .is_some_and(|(_, _, task)| task.is_open())
    {
        select(library, None, Some(id));
    }
    Ok(desktop)
}

/// Selection belongs to the connected client. Only an explicit selection reopens a closed tab.
pub fn select(library: &mut Library, workspace: Option<&str>, session: Option<&str>) -> bool {
    for (p, project) in library.projects.iter_mut().enumerate() {
        for (w, area) in project.workspaces.iter_mut().enumerate() {
            let matched = match session {
                Some(id) => activate(area, id),
                None => workspace == Some(area.id.as_str()),
            };
            if !matched {
                continue;
            }
            project.selected = Some(w);
            library.selected = Some(p);
            return true;
        }
    }
    false
}

/// A client can close a tab without changing the host's selection or deleting a draft.
pub fn close_tabs(library: &mut Library, closed: &HashSet<String>) {
    let avoid = HashSet::new();
    for area in library
        .projects
        .iter_mut()
        .flat_map(|project| &mut project.workspaces)
    {
        for task in &mut area.sessions {
            if !task.archived && closed.contains(&task.slug) {
                task.closed = true;
            }
        }
        if let Some(selected) = area.selected
            && area.session().is_none()
        {
            area.selected = crate::store::next_open_selection(&area.sessions, selected, &avoid);
        }
    }
}

impl Desktop {
    pub fn select_latest(&mut self) {
        let recent = self
            .view
            .library
            .sessions()
            .filter(|session| !session.archived)
            .max_by_key(|session| {
                self.states
                    .get(&session.slug)
                    .and_then(|state| state.updated_at)
            })
            .map(|session| session.slug.clone());
        if let Some(id) = recent {
            select(&mut self.view.library, None, Some(&id));
        }
    }

    pub fn resolve_session(&self, id: &str) -> Result<String> {
        session_commands::resolve_session(&self.view.library, id, |task| {
            self.states.get(&task.slug)?.provider_session_id.clone()
        })
    }

    /// Preserve per-workspace selections by ID across renames and reordering.
    pub fn retain_selection(&mut self, previous: &Library) {
        let old: HashMap<_, _> = previous
            .workspaces()
            .map(|(project, area)| (area.id.as_str(), (project, area)))
            .collect();
        let library = &mut self.view.library;
        for project in &mut library.projects {
            for (index, area) in project.workspaces.iter_mut().enumerate() {
                let Some((prev_project, prev_area)) = old.get(area.id.as_str()) else {
                    continue;
                };
                if let Some(selected) = prev_area.session()
                    && !activate(area, &selected.slug)
                {
                    // The host may be looking at an unrelated session when our tab disappears.
                    area.restore_selection(None);
                }
                if prev_project.workspace().is_some_and(|w| w.id == area.id) {
                    project.selected = Some(index);
                }
            }
        }
        if let Some(area) = previous.workspace() {
            select(library, Some(&area.id), None);
        } else if let Some(previous) = previous.project()
            && let Some(index) = library.projects.iter().position(|p| p.dir == previous.dir)
        {
            library.selected = Some(index);
        }
    }
}

#[cfg(test)]
mod tests;
