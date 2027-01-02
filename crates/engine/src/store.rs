use crate::{
    acp::SavedSession, agent::Agent, command, extensions::ExtensionSelection, git, i18n::t,
};
use agent_client_protocol::v1::schema::{SessionConfigId, SessionConfigValueId};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod groups;
mod helper;
mod reply_timing;
use groups::GroupSelection;
pub use groups::{Group, GroupMember};
pub use helper::HelperResult;
pub use reply_timing::ReplyTimings;
pub use yi_session::storage::save_json;
use yi_session::storage::save_json_with_sync;
pub use yi_session::worker::ReplyTiming;
pub use yi_session::{Batch, CallbackRequest, Completion, MessageQueues, QueuedMessage, TaskState};

pub fn session_file_name(slug: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}.json", Sha256::digest(slug.as_bytes()))
}

pub fn session_cache_modified_at(
    dir: &Path,
    slug: &str,
) -> Option<chrono::DateTime<chrono::Local>> {
    let modified = fs::metadata(dir.join(session_file_name(slug)))
        .ok()?
        .modified()
        .ok()?;
    Some(chrono::DateTime::<chrono::Local>::from(modified))
}

#[derive(Clone, Debug)]
pub enum SessionLaunch {
    Active,
    Regular {
        activate: bool,
    },
    CliActive,
    Background,
    Helper {
        parent: String,
        allow_delegation: bool,
        side_chat: bool,
    },
    Scheduled(Uuid),
}

impl SessionLaunch {
    pub fn activates(&self) -> bool {
        matches!(
            self,
            Self::Active | Self::CliActive | Self::Regular { activate: true }
        )
    }

    pub fn is_side_chat(&self) -> bool {
        match self {
            Self::Active | Self::Regular { .. } | Self::Scheduled(_) => false,
            Self::CliActive | Self::Background => true,
            Self::Helper { side_chat, .. } => *side_chat,
        }
    }

    pub fn schedule_id(&self) -> Option<Uuid> {
        match self {
            Self::Scheduled(id) => Some(*id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
    #[serde(skip)]
    pub draft: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_bot_topic: bool,
    pub name: String,
    pub slug: String,
    pub agent: Agent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp: Option<SavedSession>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "SavedSessionConfig::is_empty")]
    pub session_config: SavedSessionConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<Uuid>,
    /// None follows the Bot preset. An explicit empty set disables every extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<ExtensionSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub helper_for: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_delegation: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub side_chat: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<Uuid>,
}

impl Conversation {
    fn new(slug: String, name: String, agent: Agent, draft: bool) -> Self {
        Self {
            archived: false,
            closed: false,
            draft,
            pending_bot_topic: false,
            name,
            slug,
            agent,
            acp: None,
            permission_mode: None,
            session_config: SavedSessionConfig::default(),
            bot_id: None,
            extensions: None,
            helper_for: None,
            allow_delegation: false,
            side_chat: false,
            schedule_id: None,
        }
    }

    pub fn is_scheduled(&self) -> bool {
        self.schedule_id.is_some()
    }

    pub fn is_open(&self) -> bool {
        !self.archived && !self.closed
    }

    pub fn can_configure(&self) -> bool {
        self.draft || self.pending_bot_topic
    }

    pub fn is_regular(&self) -> bool {
        !self.side_chat && !self.is_group_member() && !self.is_scheduled()
    }

    fn is_open_tab(&self) -> bool {
        self.is_open() && self.is_regular()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PermissionMode {
    pub id: SessionConfigId,
    pub value: SessionConfigValueId,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SavedConfigOption {
    pub id: SessionConfigId,
    pub value: SessionConfigValueId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct SavedSessionConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<SavedConfigOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thought_level: Option<SavedConfigOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<SavedConfigOption>,
}

impl SavedSessionConfig {
    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.thought_level.is_none() && self.speed.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Checkout {
    #[default]
    Project,
    NewWorktree,
    ExistingWorktree(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum DefaultThoughtLevel {
    #[default]
    Auto,
    None,
    Minimal,
    Low,
    Medium,
    High,
    #[value(name = "xhigh")]
    XHigh,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotDefaults {
    pub model: Option<String>,
    pub effort: DefaultThoughtLevel,
    pub fast: Option<bool>,
    pub extensions: ExtensionSelection,
}

pub use crate::bot_avatar::BotAvatar;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bot {
    pub id: Uuid,
    pub name: String,
    pub agent: Agent,
    pub prompt: String,
    #[serde(default)]
    pub defaults: BotDefaults,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<BotAvatar>,
}

impl Bot {
    pub fn resolved_avatar(&self) -> BotAvatar {
        self.avatar
            .map(BotAvatar::sanitized)
            .unwrap_or_else(|| BotAvatar::from_uuid(self.id))
    }

    pub fn runtime_config_eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.agent == other.agent
            && self.prompt == other.prompt
            && self.defaults == other.defaults
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkArea {
    pub name: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
    pub sessions: Vec<Conversation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<Group>,
    pub selected: Option<usize>,
}

impl WorkArea {
    fn new(name: String, id: String, worktree: Option<PathBuf>) -> Self {
        Self {
            name,
            id,
            worktree,
            sessions: Vec::new(),
            groups: Vec::new(),
            selected: None,
        }
    }

    pub fn directory<'a>(&'a self, project: &'a Project) -> &'a Path {
        self.worktree.as_deref().unwrap_or(&project.dir)
    }

    pub fn checkout(&self) -> Checkout {
        self.worktree
            .clone()
            .map_or(Checkout::Project, Checkout::ExistingWorktree)
    }

    pub fn session(&self) -> Option<&Conversation> {
        self.selected
            .and_then(|i| self.sessions.get(i))
            .filter(|session| session.is_open_tab())
    }

    pub fn open_tabs(&self) -> impl Iterator<Item = &Conversation> {
        self.sessions.iter().filter(|session| session.is_open_tab())
    }

    pub(crate) fn restore_selection(&mut self, previous_slug: Option<String>) {
        self.selected = previous_slug
            .and_then(|slug| {
                self.sessions
                    .iter()
                    .position(|s| s.slug == slug && s.is_open_tab())
            })
            .or_else(|| self.sessions.iter().rposition(Conversation::is_open_tab));
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectScript {
    pub id: Uuid,
    pub name: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl ProjectScript {
    pub(crate) fn normalize(&mut self) -> Result<()> {
        let name = self.name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 60,
            "{}",
            t(
                "Script name must be 1 to 60 characters",
                "脚本名称需要 1 至 60 个字符"
            )
        );
        let command = self.command.trim();
        ensure!(
            !command.is_empty() && command.chars().count() <= 4000,
            "{}",
            t(
                "Script command cannot be empty and must be at most 4000 characters",
                "脚本命令不能为空且不超过 4000 个字符"
            )
        );
        let description = self.description.trim();
        ensure!(
            description.chars().count() <= 200,
            "{}",
            t(
                "Script description must be at most 200 characters",
                "脚本说明不能超过 200 个字符"
            )
        );
        self.name = name.to_owned();
        self.command = command.to_owned();
        self.description = description.to_owned();

        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scratch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub dir: PathBuf,
    pub workspaces: Vec<WorkArea>,
    pub selected: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<ProjectScript>,
}

impl Project {
    pub fn is_git(&self) -> bool {
        !self.scratch && self.dir.join(".git").exists()
    }

    pub fn name(&self) -> String {
        if self.scratch {
            return t("Chats", "对话").into();
        }
        if let Some(custom) = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return custom.to_owned();
        }
        self.dir
            .file_name()
            .unwrap_or(self.dir.as_os_str())
            .to_string_lossy()
            .into_owned()
    }

    pub fn memory_key(&self) -> String {
        crate::memory::project_memory_key(&self.dir)
    }

    pub(crate) fn project_key(&self) -> Option<String> {
        if self.scratch {
            return None;
        }
        git::project_key(&self.dir)
    }

    pub fn workspace(&self) -> Option<&WorkArea> {
        self.selected.and_then(|i| self.workspaces.get(i))
    }

    pub fn script(&self, id: Uuid) -> Option<&ProjectScript> {
        self.scripts.iter().find(|s| s.id == id)
    }

    pub fn find_script(&self, query: &str) -> Option<&ProjectScript> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(id) = Uuid::parse_str(trimmed)
            && let Some(found) = self.script(id)
        {
            return Some(found);
        }
        self.scripts
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(trimmed))
    }

    fn validate_workspace_name(&self, name: &str, editing: Option<&str>) -> Result<()> {
        ensure!(
            !name.is_empty() && name.chars().count() <= 80,
            "{}",
            t(
                "Workspace name must be 1 to 80 characters",
                "工作区名称需要 1 至 80 个字符"
            )
        );
        ensure!(
            !self.workspaces.iter().any(|workspace| {
                editing != Some(workspace.id.as_str()) && workspace.name.eq_ignore_ascii_case(name)
            }),
            "{}",
            t(
                "A workspace with this name already exists in the project",
                "项目里已有同名工作区"
            )
        );
        Ok(())
    }
}

fn validate_project_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.chars().count() <= 80,
        "{}",
        t(
            "Project name must be 1 to 80 characters",
            "项目名称需要 1 至 80 个字符"
        )
    );
    Ok(())
}

pub fn move_vec_item<T>(items: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from == to || from >= items.len() || to >= items.len() {
        return false;
    }
    let item = items.remove(from);
    items.insert(to, item);
    true
}

pub fn remap_reordered_index(index: Option<usize>, from: usize, to: usize) -> Option<usize> {
    let i = index?;
    if from == to {
        return Some(i);
    }
    Some(if i == from {
        to
    } else if from < to && i > from && i <= to {
        i - 1
    } else if from > to && i >= to && i < from {
        i + 1
    } else {
        i
    })
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Library {
    pub projects: Vec<Project>,
    pub selected: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_selection: Option<GroupSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scheduled_selection: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub global_bots: Vec<Bot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_order: Vec<Uuid>,
}

impl Library {
    pub fn session_extensions(&self, slug: &str) -> ExtensionSelection {
        self.session_workspace(slug)
            .and_then(|(_, _, task)| {
                task.extensions.as_ref().or_else(|| {
                    self.global_bot(task.bot_id?)
                        .map(|bot| &bot.defaults.extensions)
                })
            })
            .cloned()
            .unwrap_or_default()
    }

    pub fn global_bot(&self, id: Uuid) -> Option<&Bot> {
        self.global_bots.iter().find(|bot| bot.id == id)
    }

    pub fn project_by_memory_key(&self, key: &str) -> Option<&Project> {
        self.projects
            .iter()
            .find(|project| !project.scratch && project.memory_key() == key)
    }

    pub fn scratch_workspace(&self) -> Option<&WorkArea> {
        self.projects
            .iter()
            .find(|project| project.scratch)
            .and_then(|project| project.workspaces.first())
    }
    pub fn project(&self) -> Option<&Project> {
        self.selected.and_then(|i| self.projects.get(i))
    }

    pub fn workspace(&self) -> Option<&WorkArea> {
        self.project()?.workspace()
    }

    pub fn workspace_index(&self, id: &str) -> Option<(usize, usize)> {
        self.find_workspace_index(id, false)
    }

    fn find_workspace_index(&self, id: &str, include_scratch: bool) -> Option<(usize, usize)> {
        self.projects
            .iter()
            .enumerate()
            .filter(|(_, project)| include_scratch || !project.scratch)
            .find_map(|(p, project)| {
                project
                    .workspaces
                    .iter()
                    .position(|workspace| workspace.id == id)
                    .map(|w| (p, w))
            })
    }

    pub fn workspace_by_id(&self, id: &str) -> Option<&WorkArea> {
        self.projects
            .iter()
            .flat_map(|project| &project.workspaces)
            .find(|workspace| workspace.id == id)
    }

    pub fn directory(&self) -> Option<&Path> {
        let project = self.project()?;
        Some(project.workspace()?.directory(project))
    }

    pub fn selected_scheduled(&self) -> Option<&str> {
        self.scheduled_selection.as_deref()
    }

    pub fn session(&self) -> Option<&Conversation> {
        let workspace = self.workspace()?;
        if let Some(selection) = &self.group_selection {
            let slug = selection.member.as_deref()?;
            return workspace.sessions.iter().find(|s| s.slug == slug);
        }
        if let Some(slug) = self.scheduled_selection.as_deref() {
            return workspace
                .sessions
                .iter()
                .find(|s| s.slug == slug && s.is_open() && s.is_scheduled());
        }
        workspace.session()
    }

    fn clear_stale_scheduled_selection(&mut self) {
        let valid = self.scheduled_selection.as_deref().is_some_and(|slug| {
            self.workspace()
                .and_then(|ws| ws.sessions.iter().find(|s| s.slug == slug))
                .is_some_and(|s| s.is_open() && s.is_scheduled())
        });
        if !valid {
            self.scheduled_selection = None;
        }
    }

    fn activate_workspace(&mut self, project: usize, workspace: usize) {
        self.projects[project].selected = Some(workspace);
        self.selected = Some(project);
        self.group_selection = None;
        self.scheduled_selection = None;
    }

    pub fn workspaces(&self) -> impl Iterator<Item = (&Project, &WorkArea)> {
        self.projects.iter().flat_map(|project| {
            project
                .workspaces
                .iter()
                .map(move |workspace| (project, workspace))
        })
    }

    pub fn session_workspace(&self, id: &str) -> Option<(&Project, &WorkArea, &Conversation)> {
        self.workspaces().find_map(|(project, workspace)| {
            workspace
                .sessions
                .iter()
                .find(|session| session.slug == id)
                .map(|session| (project, workspace, session))
        })
    }

    pub fn sessions(&self) -> impl Iterator<Item = &Conversation> {
        self.projects
            .iter()
            .flat_map(|p| &p.workspaces)
            .flat_map(|w| &w.sessions)
    }

    fn session_mut(&mut self, slug: &str) -> Result<&mut Conversation> {
        self.projects
            .iter_mut()
            .flat_map(|p| &mut p.workspaces)
            .flat_map(|w| &mut w.sessions)
            .find(|s| s.slug == slug && !s.archived)
            .context(t("Chat has changed", "会话已变化"))
    }

    pub fn reorder_project(&mut self, from: usize, to: usize) -> Result<bool> {
        ensure!(
            from < self.projects.len() && to < self.projects.len(),
            "{}",
            t("Project has changed", "项目已变化")
        );
        ensure!(
            !self.projects[from].scratch && !self.projects[to].scratch,
            "{}",
            t(
                "Cannot move the default Chats group",
                "不能移动默认对话分组"
            )
        );
        if !move_vec_item(&mut self.projects, from, to) {
            return Ok(false);
        }
        self.selected = remap_reordered_index(self.selected, from, to);
        Ok(true)
    }

    pub fn reorder_workspace(&mut self, project: usize, from: usize, to: usize) -> Result<bool> {
        let p = self
            .projects
            .get_mut(project)
            .filter(|p| !p.scratch)
            .context(t("Project has changed", "项目已变化"))?;
        ensure!(
            from < p.workspaces.len() && to < p.workspaces.len(),
            "{}",
            t("Workspace has changed", "工作区已变化")
        );
        if !move_vec_item(&mut p.workspaces, from, to) {
            return Ok(false);
        }
        p.selected = remap_reordered_index(p.selected, from, to);
        Ok(true)
    }

    pub fn reorder_session(
        &mut self,
        workspace_id: &str,
        from_slug: &str,
        to_slug: &str,
    ) -> Result<bool> {
        if from_slug == to_slug {
            return Ok(false);
        }
        let (p, w) = self
            .find_workspace_index(workspace_id, true)
            .context(t("Workspace has been removed", "工作区已移除"))?;
        let workspace = &mut self.projects[p].workspaces[w];
        let from = workspace
            .sessions
            .iter()
            .position(|s| s.slug == from_slug && s.is_open_tab())
            .context(t("Chat has changed", "会话已变化"))?;
        let to = workspace
            .sessions
            .iter()
            .position(|s| s.slug == to_slug && s.is_open_tab())
            .context(t("Chat has changed", "会话已变化"))?;
        if !move_vec_item(&mut workspace.sessions, from, to) {
            return Ok(false);
        }
        workspace.selected = remap_reordered_index(workspace.selected, from, to);
        Ok(true)
    }

    pub fn reorder_global_bot(&mut self, from_id: Uuid, to_id: Uuid) -> Result<bool> {
        if from_id == to_id {
            return Ok(false);
        }
        let from = self
            .global_bots
            .iter()
            .position(|bot| bot.id == from_id)
            .context(t("Global Bot has been removed", "全局 Bot 已移除"))?;
        let to = self
            .global_bots
            .iter()
            .position(|bot| bot.id == to_id)
            .context(t("Global Bot has been removed", "全局 Bot 已移除"))?;
        Ok(move_vec_item(&mut self.global_bots, from, to))
    }

    fn session_index(&self, slug: &str) -> Result<(usize, usize, usize)> {
        for (p, project) in self.projects.iter().enumerate() {
            for (w, workspace) in project.workspaces.iter().enumerate() {
                if let Some(s) = workspace.sessions.iter().position(|s| s.slug == slug) {
                    return Ok((p, w, s));
                }
            }
        }
        anyhow::bail!("{}", t("Chat has been removed", "会话已移除"))
    }
}

struct WorkspaceLock(File);

impl Drop for WorkspaceLock {
    fn drop(&mut self) {
        // Unix 上并发 fork 的子进程可能在 exec 前短暂持有同一文件描述。
        let _ = self.0.unlock();
    }
}

pub struct Store {
    dir: PathBuf,
    pub library: Library,
    _lock: WorkspaceLock,
}

impl Store {
    pub fn open(root: PathBuf) -> Result<Self> {
        let root = std::path::absolute(root)?;
        fs::create_dir_all(&root)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("workspace.lock"))?;
        lock.try_lock().context(t(
            "This data directory is already in use by another yi-code window",
            "此数据目录已被另一个 yi-code 窗口使用",
        ))?;
        let lock = WorkspaceLock(lock);
        let dir = root.join("library");
        fs::create_dir_all(&dir)?;
        let path = dir.join("workspace.json");
        let mut library: Library = if path.try_exists()? {
            command::read_json(&path)
                .context(t("Failed to read workspace state", "无法读取工作区状态"))?
        } else {
            let scratch = dir.join("scratch");
            fs::create_dir_all(&scratch)?;
            Library {
                projects: vec![Project {
                    scratch: true,
                    name: None,
                    dir: scratch,
                    workspaces: vec![WorkArea::new(
                        t("Chats", "对话").into(),
                        "scratch".into(),
                        None,
                    )],
                    selected: Some(0),
                    scripts: Vec::new(),
                }],
                selected: Some(0),
                group_selection: None,
                scheduled_selection: None,
                global_bots: Vec::new(),
                group_order: Vec::new(),
            }
        };
        for workspace in library.projects.iter_mut().flat_map(|p| &mut p.workspaces) {
            if workspace
                .selected
                .and_then(|i| workspace.sessions.get(i))
                .is_some_and(|session| !session.is_regular())
            {
                workspace.restore_selection(None);
            }
        }
        library.clear_stale_scheduled_selection();
        for project in &library.projects {
            let _ = project.project_key();
        }
        Ok(Self {
            dir,
            library,
            _lock: lock,
        })
    }

    fn save(&mut self, library: Library) -> Result<()> {
        self.save_with_durability(library, true)
    }

    pub fn save_fast(&mut self, library: Library) -> Result<()> {
        self.save_with_durability(library, false)
    }

    fn save_with_durability(&mut self, mut library: Library, sync: bool) -> Result<()> {
        if !library.group_order.is_empty() {
            let valid_groups: HashSet<Uuid> = library
                .projects
                .iter()
                .flat_map(|p| &p.workspaces)
                .flat_map(|w| &w.groups)
                .map(|g| g.id)
                .collect();
            let mut seen = HashSet::new();
            library
                .group_order
                .retain(|id| valid_groups.contains(id) && seen.insert(*id));
        }
        library.clear_stale_scheduled_selection();
        let mut persisted = library.clone();
        for workspace in persisted
            .projects
            .iter_mut()
            .flat_map(|p| &mut p.workspaces)
        {
            let slug = workspace
                .session()
                .filter(|s| !s.draft)
                .map(|s| s.slug.clone());
            workspace.sessions.retain(|s| !s.draft);
            if workspace.selected.is_some() {
                workspace.restore_selection(slug);
            }
        }
        persisted.clear_stale_scheduled_selection();
        save_json_with_sync(&self.dir, "workspace.json", &persisted, sync)
            .context(t("Failed to save workspace state", "无法保存工作区状态"))?;
        self.library = library;
        Ok(())
    }

    pub fn open_message_queues(&self) -> Result<MessageQueues> {
        MessageQueues::load(&self.dir, |slug| {
            self.library.session_workspace(slug).is_some()
        })
    }

    pub fn reply_timing_dir(&self) -> PathBuf {
        self.dir.join("reply-timings")
    }

    pub fn session_cache_dir(&self) -> PathBuf {
        self.dir.join("session-cache")
    }

    #[cfg(test)]
    pub fn add(&mut self, path: &Path) -> Result<()> {
        self.add_with_name(path, None)
    }

    pub fn add_with_name(&mut self, path: &Path, name: Option<String>) -> Result<()> {
        ensure!(
            path.is_dir(),
            "{}",
            crate::tf!(
                "Project directory does not exist or is not a folder: {}",
                "项目目录不存在或不是文件夹：{}",
                path.display()
            )
        );
        let custom_name = match name.as_deref().map(str::trim) {
            Some(trimmed) if !trimmed.is_empty() => {
                validate_project_name(trimmed)?;
                Some(trimmed.to_owned())
            }
            _ => None,
        };
        let canonical = path.canonicalize()?;
        let is_git = canonical.ancestors().any(|dir| dir.join(".git").exists());
        let root = if is_git {
            git::root(path)?
        } else {
            std::path::absolute(path)?
        };
        let mut lib = self.library.clone();
        let canonical = root.canonicalize()?;
        let i = if let Some(existing) = lib
            .projects
            .iter()
            .position(|p| !p.scratch && p.dir.canonicalize().ok().as_ref() == Some(&canonical))
        {
            if let Some(custom_name) = custom_name {
                lib.projects[existing].name = Some(custom_name);
            }
            existing
        } else {
            lib.projects.push(Project {
                scratch: false,
                name: custom_name,
                dir: root,
                workspaces: vec![],
                selected: None,
                scripts: Vec::new(),
            });
            lib.projects.len() - 1
        };
        lib.selected = Some(i);
        lib.group_selection = None;
        lib.scheduled_selection = None;
        self.save(lib)?;
        if is_git {
            git::prime_project_key(&self.library.projects[i].dir);
        }
        Ok(())
    }

    pub fn save_project_script(&mut self, project: usize, mut script: ProjectScript) -> Result<()> {
        script.normalize()?;
        let mut lib = self.library.clone();
        let p = lib
            .projects
            .get_mut(project)
            .filter(|p| !p.scratch)
            .context(t("Project not found", "找不到指定项目"))?;
        ensure!(
            !p.scripts.iter().any(|existing| existing.id != script.id
                && existing.name.eq_ignore_ascii_case(&script.name)),
            "{}",
            crate::tf!(
                "A script named \"{}\" already exists in this project",
                "该项目下已存在同名脚本「{}」",
                script.name
            )
        );
        if let Some(existing) = p.scripts.iter_mut().find(|s| s.id == script.id) {
            *existing = script;
        } else {
            p.scripts.push(script);
        }
        self.save(lib)
    }

    pub fn delete_project_script(&mut self, project: usize, id: Uuid) -> Result<()> {
        let mut lib = self.library.clone();
        let p = lib
            .projects
            .get_mut(project)
            .filter(|p| !p.scratch)
            .context(t("Project not found", "找不到指定项目"))?;
        let Some(pos) = p.scripts.iter().position(|s| s.id == id) else {
            anyhow::bail!("{}", t("Script not found", "找不到指定脚本"));
        };
        p.scripts.remove(pos);
        self.save(lib)
    }

    pub fn rename_project(&mut self, project: usize, name: String) -> Result<()> {
        let name = name.trim();
        validate_project_name(name)?;
        let mut lib = self.library.clone();
        let p = lib
            .projects
            .get_mut(project)
            .filter(|p| !p.scratch)
            .context(t("Project has changed", "项目已变化"))?;
        p.name = Some(name.to_owned());
        self.save(lib)
    }

    pub fn delete_project(&mut self, project: usize) -> Result<()> {
        let mut lib = self.library.clone();
        ensure!(
            lib.projects.get(project).is_some_and(|p| !p.scratch),
            "{}",
            t("Project has been removed", "项目已移除")
        );
        if lib.selected == Some(project) {
            lib.group_selection = None;
            lib.scheduled_selection = None;
        }
        lib.projects.remove(project);
        lib.selected = match lib.selected {
            Some(selected) if selected == project => (project < lib.projects.len()
                && !lib.projects[project].scratch)
                .then_some(project)
                .or_else(|| project.checked_sub(1).filter(|&i| !lib.projects[i].scratch))
                .or_else(|| lib.projects.iter().position(|p| !p.scratch))
                .or_else(|| lib.projects.iter().position(|p| p.scratch)),
            Some(selected) if selected > project => Some(selected - 1),
            selected => selected,
        };
        self.save(lib)
    }

    pub fn reorder_project(&mut self, from: usize, to: usize) -> Result<()> {
        let mut lib = self.library.clone();
        if !lib.reorder_project(from, to)? {
            return Ok(());
        }
        self.save(lib)
    }

    pub fn reorder_workspace(&mut self, project: usize, from: usize, to: usize) -> Result<()> {
        let mut lib = self.library.clone();
        if !lib.reorder_workspace(project, from, to)? {
            return Ok(());
        }
        self.save(lib)
    }

    pub fn reorder_session(
        &mut self,
        workspace_id: &str,
        from_slug: &str,
        to_slug: &str,
    ) -> Result<()> {
        let mut lib = self.library.clone();
        if !lib.reorder_session(workspace_id, from_slug, to_slug)? {
            return Ok(());
        }
        self.save(lib)
    }

    pub fn reorder_global_bot(&mut self, from_id: Uuid, to_id: Uuid) -> Result<()> {
        let mut lib = self.library.clone();
        if !lib.reorder_global_bot(from_id, to_id)? {
            return Ok(());
        }
        self.save(lib)
    }

    pub fn create_workspace(
        &mut self,
        project: usize,
        name: String,
        checkout: Checkout,
    ) -> Result<()> {
        let name = name.trim();
        let mut lib = self.library.clone();
        let p = lib
            .projects
            .get_mut(project)
            .filter(|p| !p.scratch)
            .context(t("Please select a project", "请选择项目"))?;
        p.validate_workspace_name(name, None)?;
        let id = Uuid::new_v4().simple().to_string();
        let worktree = self.resolve_checkout(p, checkout, &id)?;
        p.workspaces
            .push(WorkArea::new(name.to_owned(), id, worktree));
        let index = p.workspaces.len() - 1;
        lib.activate_workspace(project, index);
        self.save(lib)
    }

    pub fn edit_workspace(&mut self, id: &str, name: String, checkout: Checkout) -> Result<()> {
        let name = name.trim();
        let (p, w) = self
            .library
            .workspace_index(id)
            .context(t("Workspace has been removed", "工作区已移除"))?;
        let mut lib = self.library.clone();
        let project = &mut lib.projects[p];
        project.validate_workspace_name(name, Some(id))?;
        let workspace = &project.workspaces[w];
        if workspace.checkout() != checkout {
            ensure!(
                workspace.sessions.is_empty(),
                "{}",
                t(
                    "Chats in this workspace depend on the current working directory and the directory cannot be changed",
                    "此工作区的会话依赖当前工作目录，无法更换目录"
                )
            );
            let worktree_id = Uuid::new_v4().simple().to_string();
            project.workspaces[w].worktree =
                self.resolve_checkout(project, checkout, &worktree_id)?;
        }
        project.workspaces[w].name = name.to_owned();
        self.save(lib)
    }

    pub fn delete_workspace(&mut self, id: &str) -> Result<()> {
        let (p, w) = self
            .library
            .workspace_index(id)
            .context(t("Workspace has been removed", "工作区已移除"))?;
        let mut lib = self.library.clone();
        if lib.workspace().is_some_and(|workspace| workspace.id == id) {
            lib.group_selection = None;
            lib.scheduled_selection = None;
        }
        let project = &mut lib.projects[p];
        project.workspaces.remove(w);
        project.selected = match project.selected {
            Some(selected) if selected == w => project
                .workspaces
                .len()
                .checked_sub(1)
                .map(|last| w.min(last)),
            Some(selected) if selected > w => Some(selected - 1),
            selected => selected,
        };
        self.save(lib)
    }

    pub fn is_managed_worktree(&self, path: &Path) -> bool {
        let root = self.dir.join("worktrees");
        let root_canon = root.canonicalize().unwrap_or(root);
        let path_canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        path_canon.starts_with(&root_canon) && path_canon != root_canon
    }

    fn resolve_checkout(
        &self,
        project: &Project,
        checkout: Checkout,
        worktree_id: &str,
    ) -> Result<Option<PathBuf>> {
        ensure!(
            project.dir.is_dir(),
            "{}",
            t("Project directory does not exist", "项目目录不存在")
        );
        ensure!(
            project.is_git() || checkout == Checkout::Project,
            "{}",
            t(
                "Current project is not a Git repository",
                "当前项目不是 Git 仓库"
            )
        );
        Ok(match checkout {
            Checkout::Project => None,
            Checkout::ExistingWorktree(path) => {
                let canonical = path
                    .canonicalize()
                    .context(t("Worktree directory does not exist", "工作树目录不存在"))?;
                ensure!(
                    git::worktrees(&project.dir)?
                        .iter()
                        .any(|w| w.dir == canonical),
                    "{}",
                    t(
                        "This directory is not a worktree of the current project",
                        "此目录不属于当前项目的工作树"
                    )
                );
                Some(canonical)
            }
            Checkout::NewWorktree => {
                let parent = self.dir.join("worktrees");
                fs::create_dir_all(&parent)?;
                let path = parent.join(worktree_id);
                git::worktree(&project.dir, &path, &format!("yi/{}", &worktree_id[..12]))?;
                Some(path)
            }
        })
    }

    pub fn select_workspace(&mut self, project: usize, workspace: usize) -> Result<()> {
        let p = self
            .library
            .projects
            .get(project)
            .context(t("Project has changed", "项目已变化"))?;
        ensure!(
            workspace < p.workspaces.len(),
            "{}",
            t("Workspace has changed", "工作区已变化")
        );
        if self.library.selected == Some(project)
            && p.selected == Some(workspace)
            && self.library.group_selection.is_none()
            && self.library.scheduled_selection.is_none()
        {
            return Ok(());
        }
        let mut lib = self.library.clone();
        lib.activate_workspace(project, workspace);
        self.save_fast(lib)
    }

    pub fn select_session(&mut self, slug: &str) -> Result<()> {
        let mut lib = self.library.clone();
        let (p, w, s) = lib.session_index(slug)?;
        ensure!(
            !lib.projects[p].workspaces[w].sessions[s].archived,
            "{}",
            t("Chat is archived", "会话已归档")
        );
        if lib.projects[p].workspaces[w].sessions[s].side_chat {
            if lib.selected != Some(p) || lib.projects[p].selected != Some(w) {
                lib.activate_workspace(p, w);
            }
            lib.projects[p].workspaces[w].sessions[s].closed = false;
            return self.save_fast(lib);
        }
        lib.activate_workspace(p, w);
        let workspace = &mut lib.projects[p].workspaces[w];
        if workspace.sessions[s].is_group_member() {
            let group = lib
                .member_group(slug)
                .context(t("Group member has been removed", "群成员已移除"))?;
            lib.group_selection = Some(GroupSelection {
                id: group.id,
                member: Some(slug.to_owned()),
            });
        } else if workspace.sessions[s].is_scheduled() {
            workspace.sessions[s].closed = false;
            lib.scheduled_selection = Some(slug.to_owned());
        } else {
            workspace.sessions[s].closed = false;
            workspace.selected = Some(s);
        }
        self.save_fast(lib)
    }

    pub fn close_session(&mut self, slug: &str) -> Result<()> {
        self.close_session_avoid(slug, &std::collections::HashSet::new())
    }

    pub fn close_session_avoid(
        &mut self,
        slug: &str,
        avoid: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let mut lib = self.library.clone();
        let (p, w, s) = lib.session_index(slug)?;
        let workspace = &mut lib.projects[p].workspaces[w];
        ensure!(
            workspace.sessions[s].is_open(),
            "{}",
            t("Chat tab is already closed", "会话标签已关闭")
        );
        let was_draft = workspace.sessions[s].draft;
        workspace.sessions[s].closed = true;
        if workspace.selected == Some(s) {
            workspace.selected = next_open_selection(&workspace.sessions, s, avoid);
        }
        if was_draft {
            workspace.sessions.remove(s);
            if let Some(selected) = workspace.selected.as_mut()
                && *selected > s
            {
                *selected -= 1;
            }
        }
        self.save(lib)
    }

    pub fn close_sessions_avoid(
        &mut self,
        slugs: &[String],
        avoid: &std::collections::HashSet<String>,
    ) -> Result<()> {
        if slugs.is_empty() {
            return Ok(());
        }
        let targets: std::collections::HashSet<&str> = slugs.iter().map(String::as_str).collect();
        let mut lib = self.library.clone();
        let mut changed = false;
        for project in &mut lib.projects {
            for workspace in &mut project.workspaces {
                let mut workspace_changed = false;
                for session in &mut workspace.sessions {
                    if session.is_open() && targets.contains(session.slug.as_str()) {
                        session.closed = true;
                        workspace_changed = true;
                    }
                }
                if workspace_changed {
                    changed = true;
                    if let Some(selected) = workspace.selected
                        && workspace
                            .sessions
                            .get(selected)
                            .is_some_and(|session| !session.is_open())
                    {
                        workspace.selected =
                            next_open_selection(&workspace.sessions, selected, avoid);
                    }
                    let selected_slug = workspace
                        .selected
                        .and_then(|idx| workspace.sessions.get(idx))
                        .map(|session| session.slug.clone());
                    workspace
                        .sessions
                        .retain(|session| !(session.draft && session.closed));
                    workspace.selected = selected_slug.and_then(|slug| {
                        workspace
                            .sessions
                            .iter()
                            .position(|session| session.slug == slug)
                    });
                }
            }
        }
        if !changed {
            return Ok(());
        }
        self.save(lib)
    }

    pub fn new_session(&mut self, project: usize, workspace: usize, agent: Agent) -> Result<()> {
        let mut lib = self.library.clone();
        let p = lib
            .projects
            .get_mut(project)
            .context(t("Project has changed", "项目已变化"))?;
        let w = p
            .workspaces
            .get_mut(workspace)
            .context(t("Please create a workspace first", "请先创建工作区"))?;
        let selected = w
            .sessions
            .iter()
            .position(|s| s.draft && !s.closed)
            .unwrap_or_else(|| {
                w.sessions.push(Conversation::new(
                    format!("chat-{}", Uuid::new_v4().simple()),
                    t("New chat", "新会话").into(),
                    agent,
                    true,
                ));
                w.sessions.len() - 1
            });
        w.sessions[selected].closed = false;
        w.selected = Some(selected);
        lib.activate_workspace(project, workspace);
        self.save(lib)
    }

    pub fn save_global_bot(&mut self, mut bot: Bot) -> Result<()> {
        let mut lib = self.library.clone();
        let name = bot.name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 60,
            "{}",
            t(
                "Bot name must be 1 to 60 characters",
                "Bot 名称需要 1 至 60 个字符"
            )
        );
        ensure!(
            !bot.prompt.trim().is_empty(),
            "{}",
            t("Please enter a system prompt", "请输入角色设定")
        );
        ensure!(
            !lib.global_bots
                .iter()
                .any(|item| item.id != bot.id && item.name.eq_ignore_ascii_case(name)),
            "{}",
            t(
                "A global Bot with this name already exists",
                "已有同名全局 Bot"
            )
        );
        bot.name = name.to_owned();
        bot.prompt = bot.prompt.trim().to_owned();
        bot.defaults.model = bot
            .defaults
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_owned);
        bot.avatar = bot.avatar.map(BotAvatar::sanitized);
        if lib
            .global_bot(bot.id)
            .is_some_and(|previous| !previous.runtime_config_eq(&bot))
        {
            for member in lib
                .projects
                .iter_mut()
                .flat_map(|p| &mut p.workspaces)
                .flat_map(|w| &mut w.sessions)
                .filter(|s| s.is_group_member() && s.bot_id == Some(bot.id))
            {
                if member.agent != bot.agent {
                    member.agent = bot.agent;
                    member.acp = None;
                }
                member.permission_mode = None;
                member.session_config = SavedSessionConfig::default();
            }
        }
        if let Some(current) = lib.global_bots.iter_mut().find(|item| item.id == bot.id) {
            *current = bot;
        } else {
            lib.global_bots.push(bot);
        }
        self.save(lib)
    }

    pub fn delete_global_bot(&mut self, id: Uuid) -> Result<()> {
        ensure!(
            !self.library.group_uses_bot(id),
            "{}",
            t(
                "This Bot is still used by a group member; please remove the member first",
                "此 Bot 仍被群成员使用，请先移除相应成员"
            )
        );
        let mut lib = self.library.clone();
        let index = lib
            .global_bots
            .iter()
            .position(|bot| bot.id == id)
            .context(t("Global Bot has been removed", "全局 Bot 已移除"))?;
        lib.global_bots.remove(index);
        self.save(lib)
    }

    pub fn run_global_bot(
        &mut self,
        target_workspace_id: &str,
        id: Uuid,
        slug: String,
        launch: SessionLaunch,
    ) -> Result<()> {
        let bot = self
            .library
            .global_bot(id)
            .context(t("Global Bot has been removed", "全局 Bot 已移除"))?
            .clone();
        let is_scratch = self
            .library
            .scratch_workspace()
            .is_some_and(|ws| ws.id == target_workspace_id);
        let has_existing_global = self.library.scratch_workspace().is_some_and(|ws| {
            ws.sessions.iter().any(|session| {
                !session.archived && !session.side_chat && session.bot_id == Some(id)
            })
        });
        let title = if launch.schedule_id().is_some() {
            crate::tf!("Scheduled · {}", "定时 · {}", bot.name)
        } else if is_scratch && !has_existing_global {
            bot.name.clone()
        } else {
            crate::tf!("{} · New topic", "{} · 新话题", bot.name)
        };
        let mut session = Conversation::new(slug, title, bot.agent, false);
        session.bot_id = Some(id);
        session.pending_bot_topic = !is_scratch && matches!(launch, SessionLaunch::Active);
        self.insert_session(target_workspace_id, session, launch)
    }

    pub fn create_session(
        &mut self,
        workspace_id: &str,
        slug: String,
        title: String,
        agent: Agent,
        launch: SessionLaunch,
    ) -> Result<()> {
        self.create_session_with_extensions(workspace_id, slug, title, agent, launch, None)
    }

    pub fn create_session_with_extensions(
        &mut self,
        workspace_id: &str,
        slug: String,
        title: String,
        agent: Agent,
        launch: SessionLaunch,
        extensions: Option<ExtensionSelection>,
    ) -> Result<()> {
        let mut session = Conversation::new(slug, title, agent, false);
        session.extensions = extensions;
        self.insert_session(workspace_id, session, launch)
    }

    pub fn create_session_with_bot(
        &mut self,
        workspace_id: &str,
        slug: String,
        title: String,
        agent: Agent,
        launch: SessionLaunch,
        bot_id: Option<Uuid>,
    ) -> Result<()> {
        let mut session = Conversation::new(slug, title, agent, false);
        session.bot_id = bot_id.filter(|id| self.library.global_bot(*id).is_some());
        self.insert_session(workspace_id, session, launch)
    }

    fn insert_session(
        &mut self,
        workspace_id: &str,
        mut session: Conversation,
        launch: SessionLaunch,
    ) -> Result<()> {
        let mut lib = self.library.clone();
        let (p, w) = lib
            .find_workspace_index(workspace_id, true)
            .context(t("Workspace has been removed", "工作区已移除"))?;
        ensure!(
            lib.sessions().all(|existing| existing.slug != session.slug),
            "{}",
            t("Chat already exists", "会话已存在")
        );
        let target_is_active = lib.workspace().is_some_and(|w| w.id == workspace_id);
        let project = &mut lib.projects[p];
        let workspace = &project.workspaces[w];
        ensure!(
            workspace.directory(project).is_dir(),
            "{}",
            t("Workspace directory does not exist", "工作区目录不存在")
        );
        let title = session.name.trim();
        ensure!(
            !title.is_empty() && title.chars().count() <= 80,
            "{}",
            t(
                "Chat name must be 1 to 80 characters",
                "会话名称需要 1 至 80 个字符"
            )
        );
        session.name = title.to_owned();
        let activate = launch.activates();
        let side_chat = launch.is_side_chat();
        let schedule_id = launch.schedule_id();
        session.side_chat = side_chat;
        session.schedule_id = schedule_id;
        if let SessionLaunch::Helper {
            parent,
            allow_delegation,
            ..
        } = launch
        {
            ensure!(
                self.library
                    .session_workspace(&parent)
                    .is_some_and(|(_, _, s)| !s.archived),
                "{}",
                t(
                    "Source chat has been archived or removed",
                    "来源会话已归档或移除"
                )
            );
            session.helper_for = Some(parent);
            session.allow_delegation = allow_delegation;
        }
        let is_scheduled = session.is_scheduled();
        let workspace = &mut project.workspaces[w];
        workspace.sessions.push(session);
        let idx = workspace.sessions.len() - 1;
        if activate {
            if is_scheduled {
                let slug = workspace.sessions[idx].slug.clone();
                lib.activate_workspace(p, w);
                lib.scheduled_selection = Some(slug);
            } else {
                if !side_chat {
                    workspace.selected = Some(idx);
                }
                lib.activate_workspace(p, w);
            }
        } else if !side_chat
            && !is_scheduled
            && (!target_is_active || workspace.session().is_none_or(|s| !s.is_open_tab()))
        {
            workspace.selected = Some(idx);
        }
        self.save(lib)
    }

    pub fn promote_side_chat(&mut self, slug: &str) -> Result<()> {
        let mut lib = self.library.clone();
        let (p, w, s) = lib.session_index(slug)?;
        let workspace = &mut lib.projects[p].workspaces[w];
        let session = &mut workspace.sessions[s];
        ensure!(!session.archived, "{}", t("Chat is archived", "会话已归档"));
        ensure!(
            !session.is_group_member(),
            "{}",
            t(
                "Group member chats cannot be promoted to regular chats",
                "群聊成员会话不能转为常规会话"
            )
        );
        ensure!(
            session.side_chat || session.helper_for.is_some(),
            "{}",
            t("This chat is already a regular chat", "该会话已是常规会话")
        );
        session.side_chat = false;
        session.helper_for = None;
        session.allow_delegation = false;
        session.closed = false;
        workspace.selected = Some(s);
        lib.activate_workspace(p, w);
        self.save(lib)
    }

    pub fn archive(&mut self, slug: &str, archived: bool) -> Result<()> {
        self.library.ensure_standalone_sessions([slug])?;
        let mut lib = self.library.clone();
        let (p, w, s) = lib.session_index(slug)?;
        let project = &mut lib.projects[p];
        let workspace = &mut project.workspaces[w];
        ensure!(
            workspace.sessions[s].archived != archived,
            "{}",
            t("Chat status has changed", "会话状态已变化")
        );
        let selection = workspace.session().map(|s| s.slug.clone());
        if archived && workspace.sessions[s].draft {
            workspace.sessions.remove(s);
        } else {
            workspace.sessions[s].archived = archived;
            workspace.sessions[s].helper_for = None;
            workspace.sessions[s].allow_delegation = false;
        }
        if archived {
            workspace.restore_selection(selection);
        } else {
            let is_side_chat = workspace.sessions[s].side_chat;
            let is_scheduled = workspace.sessions[s].is_scheduled();
            workspace.sessions[s].closed = false;
            if is_scheduled {
                lib.activate_workspace(p, w);
                lib.scheduled_selection = Some(slug.to_owned());
            } else if !is_side_chat {
                workspace.selected = Some(s);
                lib.activate_workspace(p, w);
            } else if lib.selected != Some(p) || lib.projects[p].selected != Some(w) {
                lib.activate_workspace(p, w);
            }
        }
        self.save(lib)
    }

    pub fn delete_session(&mut self, slug: &str) -> Result<()> {
        self.library.ensure_standalone_sessions([slug])?;
        let mut lib = self.library.clone();
        let (p, w, s) = lib.session_index(slug)?;
        let workspace = &mut lib.projects[p].workspaces[w];
        let selection = workspace.session().map(|s| s.slug.clone());
        workspace.sessions.remove(s);
        workspace.restore_selection(selection);
        self.save(lib)
    }

    pub fn archive_sessions(
        &mut self,
        slugs: &[String],
        archived: bool,
        results: &[HelperResult],
    ) -> Result<usize> {
        let targets: HashSet<&str> = slugs.iter().map(String::as_str).collect();
        let mut helpers: HashSet<&str> =
            results.iter().map(|result| result.slug.as_str()).collect();
        ensure!(
            helpers.len() == results.len() && helpers.is_subset(&targets),
            "{}",
            t(
                "Helper results do not match archive targets",
                "协助结果与归档目标不符"
            )
        );
        if targets.is_empty() {
            return Ok(0);
        }
        self.library
            .ensure_standalone_sessions(targets.iter().copied())?;
        let mut lib = self.library.clone();
        let mut count = 0usize;
        for project in &mut lib.projects {
            for workspace in &mut project.workspaces {
                let selection = workspace.session().map(|s| s.slug.clone());
                let mut touched = false;
                let mut idx = 0;
                while idx < workspace.sessions.len() {
                    let is_target = targets.contains(workspace.sessions[idx].slug.as_str());
                    if is_target && workspace.sessions[idx].archived != archived {
                        touched = true;
                        count += 1;
                        if archived && workspace.sessions[idx].draft {
                            workspace.sessions.remove(idx);
                            continue;
                        }
                        let session = &mut workspace.sessions[idx];
                        session.archived = archived;
                        if helpers.remove(session.slug.as_str()) {
                            ensure!(
                                archived && session.helper_for.is_some(),
                                "{}",
                                t("Helper chat status has changed", "协助会话状态已变化")
                            );
                        } else {
                            session.helper_for = None;
                            session.allow_delegation = false;
                        }
                        if !archived {
                            session.closed = false;
                        }
                    }
                    idx += 1;
                }
                if touched && archived && workspace.selected.is_some() {
                    workspace.restore_selection(selection);
                }
            }
        }
        ensure!(
            helpers.is_empty(),
            "{}",
            t("Helper chat status has changed", "协助会话状态已变化")
        );
        if count > 0 {
            self.save_archive(lib, results)?;
        }
        Ok(count)
    }

    pub fn delete_sessions(&mut self, slugs: &[String]) -> Result<usize> {
        let targets: HashSet<&str> = slugs.iter().map(String::as_str).collect();
        if targets.is_empty() {
            return Ok(0);
        }
        self.library
            .ensure_standalone_sessions(targets.iter().copied())?;
        let mut lib = self.library.clone();
        let mut count = 0usize;
        for project in &mut lib.projects {
            for workspace in &mut project.workspaces {
                let selection = workspace.session().map(|s| s.slug.clone());
                let before = workspace.sessions.len();
                workspace
                    .sessions
                    .retain(|session| !targets.contains(session.slug.as_str()));
                let removed = before - workspace.sessions.len();
                if removed > 0 {
                    count += removed;
                    workspace.restore_selection(selection);
                }
            }
        }
        if count > 0 {
            self.save(lib)?;
        }
        Ok(count)
    }

    pub fn set_session_extensions(
        &mut self,
        slug: &str,
        selection: Option<ExtensionSelection>,
    ) -> Result<()> {
        let mut lib = self.library.clone();
        lib.session_mut(slug)?.extensions = selection;
        self.save(lib)
    }

    pub fn save_acp(&mut self, slug: &str, session: SavedSession) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        ensure!(
            conversation
                .acp
                .as_ref()
                .is_none_or(|saved| saved == &session),
            "{}",
            t("ACP session identity has changed", "ACP 会话身份已变化")
        );
        conversation.acp = Some(session);
        self.save(lib)
    }

    pub fn save_permission_mode(
        &mut self,
        slug: &str,
        agent: Agent,
        session: Option<&SavedSession>,
        mode: PermissionMode,
    ) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        ensure!(
            conversation.agent == agent && conversation.acp.as_ref() == session,
            "{}",
            t("Chat has changed", "会话已变化")
        );
        conversation.permission_mode = Some(mode);
        self.save(lib)
    }

    pub fn save_session_config(
        &mut self,
        slug: &str,
        agent: Agent,
        session: Option<&SavedSession>,
        config: SavedSessionConfig,
    ) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        ensure!(
            conversation.agent == agent && conversation.acp.as_ref() == session,
            "{}",
            t("Chat has changed", "会话已变化")
        );
        if conversation.session_config == config {
            return Ok(());
        }
        conversation.session_config = config;
        self.save(lib)
    }

    pub fn commit_draft(&mut self, slug: &str, name: Option<String>) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        if let Some(raw) = name {
            let name = raw.trim();
            ensure!(
                !name.is_empty() && name.chars().count() <= 80,
                "{}",
                t(
                    "Chat name must be 1 to 80 characters",
                    "会话名称需要 1 至 80 个字符"
                )
            );
            conversation.name = name.to_owned();
        }
        conversation.draft = false;
        conversation.pending_bot_topic = false;
        self.save(lib)
    }

    pub fn rename_session(&mut self, slug: &str, name: String) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        let name = name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 80,
            "{}",
            t(
                "Chat name must be 1 to 80 characters",
                "会话名称需要 1 至 80 个字符"
            )
        );
        conversation.name = name.to_owned();
        self.save(lib)
    }

    pub fn configure_session(&mut self, slug: &str, agent: Agent) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        ensure!(
            conversation.can_configure(),
            "{}",
            t(
                "Agent can only be changed before sending the first message",
                "只可在首次发送消息前更换智能体"
            )
        );
        conversation.acp = None;
        conversation.permission_mode = None;
        conversation.session_config = SavedSessionConfig::default();
        conversation.agent = agent;
        self.save(lib)
    }

    pub fn assign_session_bot(&mut self, slug: &str, bot_id: Option<Uuid>) -> Result<()> {
        let mut lib = self.library.clone();
        let bot = match bot_id {
            Some(id) => Some(
                lib.global_bot(id)
                    .context(t("Global Bot has been removed", "全局 Bot 已移除"))?
                    .clone(),
            ),
            None => None,
        };
        let conversation = lib.session_mut(slug)?;
        ensure!(
            conversation.can_configure(),
            "{}",
            t(
                "Bot can only be changed before sending the first message",
                "只可在首次发送消息前切换 Bot"
            )
        );
        conversation.acp = None;
        conversation.permission_mode = None;
        conversation.session_config = SavedSessionConfig::default();
        conversation.extensions = None;
        match bot {
            Some(bot) => {
                conversation.bot_id = Some(bot.id);
                conversation.agent = bot.agent;
                if conversation.name == "新会话"
                    || conversation.name == "New chat"
                    || conversation.name.starts_with("快速会话 ")
                    || conversation.name.starts_with("Quick chat ")
                    || conversation.name.ends_with(" · 新话题")
                    || conversation.name.ends_with(" · New topic")
                {
                    conversation.name = crate::tf!("{} · New topic", "{} · 新话题", bot.name);
                }
            }
            None => {
                conversation.bot_id = None;
                if conversation.name.ends_with(" · 新话题")
                    || conversation.name.ends_with(" · New topic")
                {
                    conversation.name = t("New chat", "新会话").into();
                }
            }
        }
        self.save(lib)
    }
}

pub(crate) fn next_open_selection(
    sessions: &[Conversation],
    closed_index: usize,
    avoid: &std::collections::HashSet<String>,
) -> Option<usize> {
    let pick = |allow_avoided: bool| {
        sessions
            .get(closed_index + 1..)
            .and_then(|tail| {
                tail.iter()
                    .position(|session| {
                        session.is_open_tab() && (allow_avoided || !avoid.contains(&session.slug))
                    })
                    .map(|next| closed_index + 1 + next)
            })
            .or_else(|| {
                sessions[..closed_index.min(sessions.len())]
                    .iter()
                    .rposition(|session| {
                        session.is_open_tab() && (allow_avoided || !avoid.contains(&session.slug))
                    })
            })
    };
    pick(false).or_else(|| if avoid.is_empty() { pick(true) } else { None })
}

#[cfg(test)]
mod script_tests {
    use super::{Checkout, ProjectScript, SessionLaunch, Store, save_json};
    use crate::agent::Agent;
    use uuid::Uuid;

    #[test]
    fn scheduled_session_selection_does_not_clobber_workspace_tab_and_repairs_legacy_state() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let mut store = Store::open(data.path().to_path_buf()).unwrap();
        store
            .add_with_name(repo.path(), Some("yi-code".into()))
            .unwrap();
        let project = store.library.selected.unwrap();
        store
            .create_workspace(project, "开发".into(), Checkout::Project)
            .unwrap();
        let ws_id = store.library.workspace().unwrap().id.clone();

        store
            .create_session(
                &ws_id,
                "one".into(),
                "常规会话 1".into(),
                Agent::CodexChat,
                SessionLaunch::Active,
            )
            .unwrap();
        store
            .create_session(
                &ws_id,
                "two".into(),
                "常规会话 2".into(),
                Agent::CodexChat,
                SessionLaunch::Regular { activate: false },
            )
            .unwrap();
        assert_eq!(store.library.session().unwrap().slug, "one");

        // Creating a scheduled session in background keeps regular selection intact
        let task_id = Uuid::new_v4();
        store
            .create_session(
                &ws_id,
                "sched-1".into(),
                "每周四写周报".into(),
                Agent::CodexChat,
                SessionLaunch::Scheduled(task_id),
            )
            .unwrap();
        assert!(store.library.selected_scheduled().is_none());
        assert_eq!(store.library.session().unwrap().slug, "one");

        // Selecting the scheduled session must not overwrite workspace.selected
        store.select_session("sched-1").unwrap();
        assert_eq!(store.library.selected_scheduled(), Some("sched-1"));
        assert_eq!(store.library.session().unwrap().slug, "sched-1");
        assert_eq!(
            store.library.workspace().unwrap().session().unwrap().slug,
            "one"
        );
        assert_eq!(
            store
                .library
                .workspace()
                .unwrap()
                .open_tabs()
                .map(|s| s.slug.as_str())
                .collect::<Vec<_>>(),
            ["one", "two"]
        );

        // Reloading preserves scheduled selection while keeping workspace tab intact
        drop(store);
        let mut store = Store::open(data.path().to_path_buf()).unwrap();
        assert_eq!(store.library.selected_scheduled(), Some("sched-1"));
        assert_eq!(store.library.session().unwrap().slug, "sched-1");
        assert_eq!(
            store.library.workspace().unwrap().session().unwrap().slug,
            "one"
        );

        // Clicking the host workspace in sidebar returns to its preserved regular tab
        store.select_workspace(project, 0).unwrap();
        assert!(store.library.selected_scheduled().is_none());
        assert_eq!(store.library.session().unwrap().slug, "one");

        // Archiving an active scheduled session clears scheduled_selection and falls back
        store.select_session("sched-1").unwrap();
        store.archive("sched-1", true).unwrap();
        assert!(store.library.selected_scheduled().is_none());
        assert_eq!(store.library.session().unwrap().slug, "one");

        // Restoring an archived scheduled session selects it via scheduled_selection, not workspace.selected
        store.archive("sched-1", false).unwrap();
        assert_eq!(store.library.selected_scheduled(), Some("sched-1"));
        assert_eq!(store.library.session().unwrap().slug, "sched-1");
        assert_eq!(
            store.library.workspace().unwrap().session().unwrap().slug,
            "one"
        );

        // Deleting an active scheduled session clears scheduled_selection cleanly
        store.delete_session("sched-1").unwrap();
        assert!(store.library.selected_scheduled().is_none());
        assert_eq!(store.library.session().unwrap().slug, "one");

        // Legacy persisted workspace.json where workspace.selected pointed to a scheduled session is repaired on open
        store
            .create_session(
                &ws_id,
                "sched-legacy".into(),
                "历史定时会话".into(),
                Agent::CodexChat,
                SessionLaunch::Scheduled(task_id),
            )
            .unwrap();
        let mut corrupted = store.library.clone();
        let ws = &mut corrupted.projects[project].workspaces[0];
        let legacy_idx = ws
            .sessions
            .iter()
            .position(|s| s.slug == "sched-legacy")
            .unwrap();
        ws.selected = Some(legacy_idx);
        corrupted.scheduled_selection = None;
        save_json(&data.path().join("library"), "workspace.json", &corrupted).unwrap();
        drop(store);

        let reopened = Store::open(data.path().to_path_buf()).unwrap();
        assert!(reopened.library.selected_scheduled().is_none());
        assert_eq!(reopened.library.session().unwrap().slug, "two");
    }

    #[test]
    fn project_scripts_crud_validation_and_persistence() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let mut store = Store::open(data.path().to_path_buf()).unwrap();
        store
            .add_with_name(repo.path(), Some("demo".into()))
            .unwrap();
        let project_idx = store.library.selected.unwrap();

        let id = Uuid::new_v4();
        store
            .save_project_script(
                project_idx,
                ProjectScript {
                    id,
                    name: "Build".into(),
                    command: "cargo build".into(),
                    description: "构建项目".into(),
                },
            )
            .unwrap();

        // Duplicate name rejected (case-insensitive)
        assert!(
            store
                .save_project_script(
                    project_idx,
                    ProjectScript {
                        id: Uuid::new_v4(),
                        name: "build".into(),
                        command: "cargo check".into(),
                        description: String::new(),
                    },
                )
                .is_err()
        );

        // Lookup by UUID and case-insensitive name
        let project = &store.library.projects[project_idx];
        assert_eq!(project.find_script(&id.to_string()).unwrap().name, "Build");
        assert_eq!(project.find_script("build").unwrap().command, "cargo build");

        // Update existing script
        store
            .save_project_script(
                project_idx,
                ProjectScript {
                    id,
                    name: "Build Release".into(),
                    command: "cargo build --release".into(),
                    description: String::new(),
                },
            )
            .unwrap();

        // Reload from disk and verify persistence
        drop(store);
        let mut reloaded = Store::open(data.path().to_path_buf()).unwrap();
        let found = reloaded.library.projects[project_idx]
            .find_script("Build Release")
            .unwrap();
        assert_eq!(found.id, id);
        assert_eq!(found.command, "cargo build --release");

        // Delete script
        reloaded.delete_project_script(project_idx, id).unwrap();
        assert!(reloaded.library.projects[project_idx].scripts.is_empty());
    }
}
