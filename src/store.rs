use crate::{acp::SavedSession, agent::Agent, command, git};
use agent_client_protocol::v1::schema::{SessionConfigId, SessionConfigValueId};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod message_queue;
mod reply_timing;
pub use message_queue::{MessageQueues, QueuedMessage};
pub use reply_timing::{ReplyTiming, ReplyTimings};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
    #[serde(skip)]
    pub draft: bool,
    pub name: String,
    pub slug: String,
    pub agent: Agent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp: Option<SavedSession>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<Uuid>,
}

impl Conversation {
    fn new(slug: String, name: String, agent: Agent, draft: bool) -> Self {
        Self {
            archived: false,
            closed: false,
            draft,
            name,
            slug,
            agent,
            acp: None,
            permission_mode: None,
            bot_id: None,
        }
    }

    pub fn is_open(&self) -> bool {
        !self.archived && !self.closed
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PermissionMode {
    pub id: SessionConfigId,
    pub value: SessionConfigValueId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Checkout {
    #[default]
    Project,
    NewWorktree,
    ExistingWorktree(PathBuf),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bot {
    pub id: Uuid,
    pub name: String,
    pub agent: Agent,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkArea {
    pub name: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
    pub sessions: Vec<Conversation>,
    pub selected: Option<usize>,
}

impl WorkArea {
    fn new(name: String, id: String, worktree: Option<PathBuf>) -> Self {
        Self {
            name,
            id,
            worktree,
            sessions: Vec::new(),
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
            .filter(|session| session.is_open())
    }

    pub fn open_sessions(&self) -> impl Iterator<Item = &Conversation> {
        self.sessions.iter().filter(|session| session.is_open())
    }

    fn restore_selection(&mut self, previous_slug: Option<String>) {
        self.selected = previous_slug
            .and_then(|slug| {
                self.sessions
                    .iter()
                    .position(|s| s.slug == slug && s.is_open())
            })
            .or_else(|| self.sessions.iter().rposition(Conversation::is_open));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scratch: bool,
    pub dir: PathBuf,
    pub workspaces: Vec<WorkArea>,
    pub selected: Option<usize>,
}

impl Project {
    pub fn is_git(&self) -> bool {
        !self.scratch && self.dir.join(".git").exists()
    }

    pub fn name(&self) -> String {
        if self.scratch {
            return "对话".into();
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

    pub fn workspace(&self) -> Option<&WorkArea> {
        self.selected.and_then(|i| self.workspaces.get(i))
    }

    fn validate_workspace_name(&self, name: &str, editing: Option<&str>) -> Result<()> {
        ensure!(
            !name.is_empty() && name.chars().count() <= 80,
            "工作区名称需要 1 至 80 个字符"
        );
        ensure!(
            !self.workspaces.iter().any(|workspace| {
                editing != Some(workspace.id.as_str()) && workspace.name.eq_ignore_ascii_case(name)
            }),
            "项目里已有同名工作区"
        );
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Library {
    pub projects: Vec<Project>,
    pub selected: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub global_bots: Vec<Bot>,
}

impl Library {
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
        self.projects
            .iter()
            .enumerate()
            .filter(|(_, project)| !project.scratch)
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

    pub fn session(&self) -> Option<&Conversation> {
        self.workspace()?.session()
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
            .context("会话已变化")
    }

    fn session_index(&self, slug: &str) -> Result<(usize, usize, usize)> {
        for (p, project) in self.projects.iter().enumerate() {
            for (w, workspace) in project.workspaces.iter().enumerate() {
                if let Some(s) = workspace.sessions.iter().position(|s| s.slug == slug) {
                    return Ok((p, w, s));
                }
            }
        }
        anyhow::bail!("会话已移除")
    }
}

pub struct Store {
    dir: PathBuf,
    pub library: Library,
    _lock: File,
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
        fs2::FileExt::try_lock_exclusive(&lock).context("此数据目录已被另一个 yi-code 窗口使用")?;
        let dir = root.join("library");
        fs::create_dir_all(&dir)?;
        let path = dir.join("workspace.json");
        let library: Library = if path.try_exists()? {
            command::read_json(&path).context("无法读取工作区状态")?
        } else {
            let scratch = dir.join("scratch");
            fs::create_dir_all(&scratch)?;
            Library {
                projects: vec![Project {
                    scratch: true,
                    dir: scratch,
                    workspaces: vec![WorkArea::new("对话".into(), "scratch".into(), None)],
                    selected: Some(0),
                }],
                selected: Some(0),
                global_bots: Vec::new(),
            }
        };
        Ok(Self {
            dir,
            library,
            _lock: lock,
        })
    }

    fn save(&mut self, library: Library) -> Result<()> {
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
        save_json(&self.dir, "workspace.json", &persisted).context("无法保存工作区状态")?;
        self.library = library;
        Ok(())
    }

    pub fn open_message_queues(&self) -> Result<MessageQueues> {
        MessageQueues::load(&self.dir, &self.library)
    }

    pub fn reply_timing_dir(&self) -> PathBuf {
        self.dir.join("reply-timings")
    }

    pub fn add(&mut self, path: &Path) -> Result<()> {
        ensure!(
            path.is_dir(),
            "项目目录不存在或不是文件夹：{}",
            path.display()
        );
        let canonical = path.canonicalize()?;
        let root = if canonical.ancestors().any(|dir| dir.join(".git").exists()) {
            git::root(path)?
        } else {
            std::path::absolute(path)?
        };
        let mut lib = self.library.clone();
        let canonical = root.canonicalize()?;
        let i = lib
            .projects
            .iter()
            .position(|p| !p.scratch && p.dir.canonicalize().ok().as_ref() == Some(&canonical))
            .unwrap_or_else(|| {
                lib.projects.push(Project {
                    scratch: false,
                    dir: root,
                    workspaces: vec![],
                    selected: None,
                });
                lib.projects.len() - 1
            });
        lib.selected = Some(i);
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
            .context("请选择项目")?;
        p.validate_workspace_name(name, None)?;
        let id = Uuid::new_v4().simple().to_string();
        let worktree = self.resolve_checkout(p, checkout, &id)?;
        p.workspaces
            .push(WorkArea::new(name.to_owned(), id, worktree));
        p.selected = Some(p.workspaces.len() - 1);
        lib.selected = Some(project);
        self.save(lib)
    }

    pub fn edit_workspace(&mut self, id: &str, name: String, checkout: Checkout) -> Result<()> {
        let name = name.trim();
        let (p, w) = self.library.workspace_index(id).context("工作区已移除")?;
        let mut lib = self.library.clone();
        let project = &mut lib.projects[p];
        project.validate_workspace_name(name, Some(id))?;
        let workspace = &project.workspaces[w];
        if workspace.checkout() != checkout {
            ensure!(
                workspace.sessions.is_empty(),
                "此工作区的会话依赖当前工作目录，无法更换目录"
            );
            let worktree_id = Uuid::new_v4().simple().to_string();
            project.workspaces[w].worktree =
                self.resolve_checkout(project, checkout, &worktree_id)?;
        }
        project.workspaces[w].name = name.to_owned();
        self.save(lib)
    }

    pub fn delete_workspace(&mut self, id: &str) -> Result<()> {
        let (p, w) = self.library.workspace_index(id).context("工作区已移除")?;
        let mut lib = self.library.clone();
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

    fn resolve_checkout(
        &self,
        project: &Project,
        checkout: Checkout,
        worktree_id: &str,
    ) -> Result<Option<PathBuf>> {
        ensure!(project.dir.is_dir(), "项目目录不存在");
        ensure!(
            project.is_git() || checkout == Checkout::Project,
            "当前项目不是 Git 仓库"
        );
        Ok(match checkout {
            Checkout::Project => None,
            Checkout::ExistingWorktree(path) => {
                let canonical = path.canonicalize().context("工作树目录不存在")?;
                ensure!(
                    git::worktrees(&project.dir)?
                        .iter()
                        .any(|w| w.dir == canonical),
                    "此目录不属于当前项目的工作树"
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
        let mut lib = self.library.clone();
        let p = lib.projects.get_mut(project).context("项目已变化")?;
        ensure!(workspace < p.workspaces.len(), "工作区已变化");
        p.selected = Some(workspace);
        lib.selected = Some(project);
        self.save(lib)
    }

    pub fn select_session(&mut self, slug: &str) -> Result<()> {
        let mut lib = self.library.clone();
        let (p, w, s) = lib.session_index(slug)?;
        let workspace = &mut lib.projects[p].workspaces[w];
        ensure!(!workspace.sessions[s].archived, "会话已归档");
        workspace.sessions[s].closed = false;
        workspace.selected = Some(s);
        lib.projects[p].selected = Some(w);
        lib.selected = Some(p);
        self.save(lib)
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
        ensure!(workspace.sessions[s].is_open(), "会话标签已关闭");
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
        let p = lib.projects.get_mut(project).context("项目已变化")?;
        let w = p.workspaces.get_mut(workspace).context("请先创建工作区")?;
        let selected = w
            .sessions
            .iter()
            .position(|s| s.draft && !s.closed)
            .unwrap_or_else(|| {
                w.sessions.push(Conversation::new(
                    format!("chat-{}", Uuid::new_v4().simple()),
                    "新会话".into(),
                    agent,
                    true,
                ));
                w.sessions.len() - 1
            });
        w.sessions[selected].closed = false;
        w.selected = Some(selected);
        p.selected = Some(workspace);
        lib.selected = Some(project);
        self.save(lib)
    }

    pub fn save_global_bot(&mut self, mut bot: Bot) -> Result<()> {
        let mut lib = self.library.clone();
        let name = bot.name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 60,
            "Bot 名称需要 1 至 60 个字符"
        );
        ensure!(!bot.prompt.trim().is_empty(), "请输入角色设定");
        ensure!(
            !lib.global_bots
                .iter()
                .any(|item| item.id != bot.id && item.name.eq_ignore_ascii_case(name)),
            "已有同名全局 Bot"
        );
        bot.name = name.to_owned();
        bot.prompt = bot.prompt.trim().to_owned();
        if let Some(current) = lib.global_bots.iter_mut().find(|item| item.id == bot.id) {
            *current = bot;
        } else {
            lib.global_bots.push(bot);
        }
        self.save(lib)
    }

    pub fn delete_global_bot(&mut self, id: Uuid) -> Result<()> {
        let mut lib = self.library.clone();
        let index = lib
            .global_bots
            .iter()
            .position(|bot| bot.id == id)
            .context("全局 Bot 已移除")?;
        lib.global_bots.remove(index);
        self.save(lib)
    }

    pub fn run_global_bot(
        &mut self,
        target_workspace_id: &str,
        id: Uuid,
        slug: String,
        activate: bool,
    ) -> Result<()> {
        let bot = self
            .library
            .global_bot(id)
            .context("全局 Bot 已移除")?
            .clone();
        let is_scratch = self
            .library
            .scratch_workspace()
            .is_some_and(|ws| ws.id == target_workspace_id);
        let has_existing_global = self.library.scratch_workspace().is_some_and(|ws| {
            ws.sessions
                .iter()
                .any(|session| !session.archived && session.bot_id == Some(id))
        });
        let title = if is_scratch && !has_existing_global {
            bot.name.clone()
        } else {
            format!("{} · 新话题", bot.name)
        };
        self.create_session_with_bot(
            target_workspace_id,
            slug,
            title,
            bot.agent,
            activate,
            Some(id),
        )
    }

    pub fn create_session(
        &mut self,
        workspace_id: &str,
        slug: String,
        title: String,
        agent: Agent,
        activate: bool,
    ) -> Result<()> {
        self.create_session_with_bot(workspace_id, slug, title, agent, activate, None)
    }

    pub(crate) fn create_session_with_bot(
        &mut self,
        workspace_id: &str,
        slug: String,
        title: String,
        agent: Agent,
        activate: bool,
        bot_id: Option<Uuid>,
    ) -> Result<()> {
        let mut lib = self.library.clone();
        let (p, w) = lib
            .projects
            .iter()
            .enumerate()
            .find_map(|(p, project)| {
                project
                    .workspaces
                    .iter()
                    .position(|workspace| workspace.id == workspace_id)
                    .map(|w| (p, w))
            })
            .context("工作区已移除")?;
        ensure!(
            lib.sessions().all(|session| session.slug != slug),
            "会话已存在"
        );
        let project = &mut lib.projects[p];
        let workspace = &project.workspaces[w];
        ensure!(workspace.directory(project).is_dir(), "工作区目录不存在");
        let title = title.trim();
        ensure!(
            !title.is_empty() && title.chars().count() <= 80,
            "会话名称需要 1 至 80 个字符"
        );
        let mut session = Conversation::new(slug, title.to_owned(), agent, false);
        session.bot_id = bot_id.filter(|id| self.library.global_bot(*id).is_some());
        let workspace = &mut project.workspaces[w];
        workspace.sessions.push(session);
        if activate {
            workspace.selected = Some(workspace.sessions.len() - 1);
            project.selected = Some(w);
            lib.selected = Some(p);
        }
        self.save(lib)
    }

    pub fn archive(&mut self, slug: &str, archived: bool) -> Result<()> {
        let mut lib = self.library.clone();
        let (p, w, s) = lib.session_index(slug)?;
        let project = &mut lib.projects[p];
        let workspace = &mut project.workspaces[w];
        ensure!(workspace.sessions[s].archived != archived, "会话状态已变化");
        let selection = workspace.session().map(|s| s.slug.clone());
        if archived && workspace.sessions[s].draft {
            workspace.sessions.remove(s);
        } else {
            workspace.sessions[s].archived = archived;
        }
        if archived {
            workspace.restore_selection(selection);
        } else {
            workspace.sessions[s].closed = false;
            workspace.selected = Some(s);
            project.selected = Some(w);
            lib.selected = Some(p);
        }
        self.save(lib)
    }

    pub fn delete_session(&mut self, slug: &str) -> Result<()> {
        let mut lib = self.library.clone();
        let (p, w, s) = lib.session_index(slug)?;
        let workspace = &mut lib.projects[p].workspaces[w];
        let selection = workspace.session().map(|s| s.slug.clone());
        workspace.sessions.remove(s);
        workspace.restore_selection(selection);
        self.save(lib)
    }

    pub fn archive_sessions(&mut self, slugs: &[String], archived: bool) -> Result<usize> {
        let targets: HashSet<&str> = slugs.iter().map(String::as_str).collect();
        if targets.is_empty() {
            return Ok(0);
        }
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
                        workspace.sessions[idx].archived = archived;
                        if !archived {
                            workspace.sessions[idx].closed = false;
                        }
                    }
                    idx += 1;
                }
                if touched && archived {
                    workspace.restore_selection(selection);
                }
            }
        }
        if count > 0 {
            self.save(lib)?;
        }
        Ok(count)
    }

    pub fn delete_sessions(&mut self, slugs: &[String]) -> Result<usize> {
        let targets: HashSet<&str> = slugs.iter().map(String::as_str).collect();
        if targets.is_empty() {
            return Ok(0);
        }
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

    pub fn save_acp(&mut self, slug: &str, session: SavedSession) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        ensure!(
            conversation
                .acp
                .as_ref()
                .is_none_or(|saved| saved == &session),
            "ACP 会话身份已变化"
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
            "会话已变化"
        );
        conversation.permission_mode = Some(mode);
        self.save(lib)
    }

    pub fn commit_draft(&mut self, slug: &str, name: Option<String>) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        if let Some(raw) = name {
            let name = raw.trim();
            ensure!(
                !name.is_empty() && name.chars().count() <= 80,
                "会话名称需要 1 至 80 个字符"
            );
            conversation.name = name.to_owned();
        }
        conversation.draft = false;
        self.save(lib)
    }

    pub fn rename_session(&mut self, slug: &str, name: String) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        let name = name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 80,
            "会话名称需要 1 至 80 个字符"
        );
        conversation.name = name.to_owned();
        self.save(lib)
    }

    pub fn configure_session(&mut self, slug: &str, agent: Agent) -> Result<()> {
        let mut lib = self.library.clone();
        let conversation = lib.session_mut(slug)?;
        ensure!(conversation.draft, "只可在首次发送消息前更换智能体");
        conversation.acp = None;
        conversation.permission_mode = None;
        conversation.agent = agent;
        self.save(lib)
    }

    pub fn assign_session_bot(&mut self, slug: &str, bot_id: Option<Uuid>) -> Result<()> {
        let mut lib = self.library.clone();
        let bot = match bot_id {
            Some(id) => Some(lib.global_bot(id).context("全局 Bot 已移除")?.clone()),
            None => None,
        };
        let conversation = lib.session_mut(slug)?;
        ensure!(conversation.draft, "只可在首次发送消息前切换 Bot");
        conversation.acp = None;
        conversation.permission_mode = None;
        match bot {
            Some(bot) => {
                conversation.bot_id = Some(bot.id);
                conversation.agent = bot.agent;
                if conversation.name == "新会话"
                    || conversation.name.starts_with("快速会话 ")
                    || conversation.name.ends_with(" · 新话题")
                {
                    conversation.name = format!("{} · 新话题", bot.name);
                }
            }
            None => {
                conversation.bot_id = None;
                if conversation.name.ends_with(" · 新话题") {
                    conversation.name = "新会话".into();
                }
            }
        }
        self.save(lib)
    }
}

fn next_open_selection(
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
                        session.is_open() && (allow_avoided || !avoid.contains(&session.slug))
                    })
                    .map(|next| closed_index + 1 + next)
            })
            .or_else(|| {
                sessions[..closed_index.min(sessions.len())]
                    .iter()
                    .rposition(|session| {
                        session.is_open() && (allow_avoided || !avoid.contains(&session.slug))
                    })
            })
    };
    pick(false).or_else(|| if avoid.is_empty() { pick(true) } else { None })
}

fn save_json(dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name))?;
    Ok(())
}
