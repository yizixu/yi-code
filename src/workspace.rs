use crate::{
    acp::SavedSession,
    agent::Agent,
    git,
    store::{Bot, Checkout, Library, PermissionMode, Store},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

#[derive(Clone, Debug)]
pub enum Command {
    Refresh,
    RefreshGit,
    Add(PathBuf),
    SelectWorkspace(usize, usize),
    SelectSession(String),
    CloseSession(String),
    CloseSessionAvoid(String, HashSet<String>),
    CloseSessionsAvoid(Vec<String>, HashSet<String>),
    NewWorkspace(usize, String, Checkout),
    EditWorkspace(String, String, Checkout),
    DeleteWorkspace(String),
    NewSession(usize, usize, Agent),
    SaveBot(String, Bot),
    DeleteBot(String, uuid::Uuid),
    RunBot(String, uuid::Uuid, String, bool),
    CreateSession(String, String, String, Agent, bool),
    CommitCliDraft(String),
    File(git::Change),
    Stage(String, git::Change),
    StageBatch(String, Vec<String>),
    UnstageBatch(String, Vec<String>),
    StageAll(String),
    UnstageAll(String),
    Discard(String, git::Change),
    DiscardBatch(String, Vec<git::Change>),
    CheckoutBranch(String, String, bool),
    GitPull(String),
    GitPush(String),
    Review(String),
    Commit(git::Review, String),
    Archive(String, bool),
    RenameSession(String, String),
    Delete(String),
    SaveAcp(String, SavedSession, uuid::Uuid),
    SavePermissionMode(
        String,
        Agent,
        Option<SavedSession>,
        PermissionMode,
        uuid::Uuid,
    ),
    CommitDraft(String, Option<String>),
    ConfigureSession(String, Agent),
}
#[derive(Clone, Default)]
pub struct View {
    pub library: Library,
    pub work_dir: Option<PathBuf>,
    pub workspace_error: Option<String>,
    pub is_git: bool,
    pub branch: String,
    pub branches: Vec<String>,
    pub commits: Vec<git::CommitSummary>,
    pub files: Vec<git::Change>,
    pub file_stats: HashMap<git::Change, (usize, usize)>,
    pub file: Option<git::Change>,
    pub review: Option<git::Review>,
    pub head: String,
    pub notice: String,
    pub patch: std::sync::Arc<str>,
    pub git_error: String,
}
pub struct Backend {
    pub store: Store,
    view: View,
    review_files: HashMap<PathBuf, git::Change>,
}
impl Backend {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            view: View::default(),
            review_files: HashMap::new(),
        }
    }
    pub fn execute(&mut self, cmd: Command) -> (View, Option<String>) {
        if let Command::File(file) = cmd {
            let result = self.refresh_file_diff(file);
            return (self.view.clone(), result.err().map(|e| format!("{e:#}")));
        }
        let refresh_directory = matches!(cmd, Command::Refresh);
        let refresh_git = matches!(
            cmd,
            Command::RefreshGit
                | Command::Stage(..)
                | Command::StageBatch(..)
                | Command::UnstageBatch(..)
                | Command::StageAll(_)
                | Command::UnstageAll(_)
                | Command::Discard(..)
                | Command::DiscardBatch(..)
                | Command::CheckoutBranch(..)
                | Command::GitPull(_)
                | Command::GitPush(_)
                | Command::Commit(..)
        );
        let result = self.apply(cmd);
        let workspace_changed = self.view.library.workspace().map(|w| &w.id)
            != self.store.library.workspace().map(|w| &w.id)
            || self.view.library.directory() != self.store.library.directory();
        self.view.library = self.store.library.clone();
        if workspace_changed || refresh_directory {
            let project = self.view.library.project();
            let workspace = project.and_then(|p| Some((p, p.workspace()?)));
            let dir = workspace
                .map(|(p, w)| {
                    let dir = w.directory(p);
                    ensure!(dir.is_dir(), "工作区目录不存在：{}", dir.display());
                    check_worktree_membership(p, w)?;
                    if p.is_git() {
                        git::check_worktree(dir)?;
                    }
                    Ok(dir.canonicalize()?)
                })
                .transpose();
            let (dir, error) = match dir {
                Ok(dir) => (dir, None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            self.view.is_git = workspace.is_some_and(|(p, _)| p.is_git());
            self.view.workspace_error = error;
            if dir != self.view.work_dir {
                if let (Some(previous), Some(file)) =
                    (self.view.work_dir.take(), self.view.file.take())
                {
                    self.review_files.insert(previous, file);
                }
                self.view.file = dir.as_ref().and_then(|key| self.review_files.remove(key));
                self.view.work_dir = dir;
            }
            self.view.review = None;
            self.view.git_error.clear();
            self.view.branch.clear();
            self.view.branches.clear();
            self.view.commits.clear();
            self.view.head.clear();
            self.view.files.clear();
            self.view.file_stats.clear();
            self.view.patch = std::sync::Arc::default();
        }
        if refresh_git {
            self.refresh_git();
        }
        (self.view.clone(), result.err().map(|e| format!("{e:#}")))
    }
    fn apply(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Refresh | Command::RefreshGit => {}
            Command::Add(path) => {
                self.store.add(&path)?;
                self.local();
            }
            Command::SelectWorkspace(p, w) => {
                self.store.select_workspace(p, w)?;
                self.local();
            }
            Command::SelectSession(slug) => self.store.select_session(&slug)?,
            Command::CloseSession(slug) => self.store.close_session(&slug)?,
            Command::CloseSessionAvoid(slug, avoid) => {
                self.store.close_session_avoid(&slug, &avoid)?
            }
            Command::CloseSessionsAvoid(slugs, avoid) => {
                self.store.close_sessions_avoid(&slugs, &avoid)?
            }
            Command::NewWorkspace(project, name, checkout) => {
                self.store.create_workspace(project, name, checkout)?;
                self.local();
            }
            Command::EditWorkspace(id, name, checkout) => {
                self.store.edit_workspace(&id, name, checkout)?;
                self.view.notice = "工作区已更新".into();
            }
            Command::DeleteWorkspace(id) => {
                self.store.delete_workspace(&id)?;
                self.local();
                self.view.notice = "工作区已删除".into();
            }
            Command::NewSession(project, workspace, agent) => {
                self.store.new_session(project, workspace, agent)?
            }
            Command::SaveBot(workspace, bot) => self.store.save_bot(&workspace, bot)?,
            Command::DeleteBot(workspace, bot) => self.store.delete_bot(&workspace, bot)?,
            Command::RunBot(workspace, bot, slug, activate) => {
                self.store.run_bot(&workspace, bot, slug, activate)?;
                if activate {
                    self.local();
                }
            }
            Command::CreateSession(workspace, slug, name, agent, activate) => {
                self.store
                    .create_session(&workspace, slug, name, agent, activate)?;
                if activate {
                    self.local();
                }
            }
            Command::CommitCliDraft(slug) => self.store.commit_draft(&slug, None)?,
            Command::File(file) => self.view.file = Some(file),
            Command::Stage(slug, file) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::toggle_stage(&dir, &file)?;
                self.view.notice = format!(
                    "{} · {}",
                    if file.area == git::Area::Staged {
                        "已取消暂存"
                    } else {
                        "已暂存"
                    },
                    file.path
                );
                self.view.file = Some(file);
            }
            Command::StageBatch(slug, paths) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let count = paths.len();
                git::stage_files(&dir, &paths)?;
                self.view.notice = format!("已批量暂存 {count} 个文件");
            }
            Command::UnstageBatch(slug, paths) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let count = paths.len();
                git::unstage_files(&dir, &paths)?;
                self.view.notice = format!("已批量取消暂存 {count} 个文件");
            }
            Command::StageAll(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::stage_all(&dir)?;
                self.view.notice = "已暂存全部变更".into();
            }
            Command::UnstageAll(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::unstage_all(&dir)?;
                self.view.notice = "已取消全部暂存".into();
            }
            Command::Discard(slug, file) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::discard(&dir, &file)?;
                self.view.notice = format!("已丢弃改动 · {}", file.path);
            }
            Command::DiscardBatch(slug, files) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let count = files.len();
                git::discard_files(&dir, &files)?;
                self.view.notice = format!("已批量丢弃 {count} 个文件的改动");
            }
            Command::CheckoutBranch(slug, branch, create) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::checkout_branch(&dir, &branch, create)?;
                self.view.notice = if create {
                    format!("已创建并切换到分支 · {}", branch.trim())
                } else {
                    format!("已切换到分支 · {}", branch.trim())
                };
            }
            Command::GitPull(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let summary = git::pull(&dir)?;
                self.view.notice = format!("拉取成功 · {summary}");
            }
            Command::GitPush(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let summary = git::push(&dir)?;
                self.view.notice = format!("推送成功 · {summary}");
            }
            Command::Review(slug) => {
                self.view.notice.clear();
                self.view.review = None;
                let dir = self.checked_git_dir(&slug)?;
                self.view.review = Some(git::review(&dir)?);
            }
            Command::Commit(review, message) => {
                ensure!(
                    self.view.review.take().as_ref() == Some(&review),
                    "请重新核对暂存内容"
                );
                let id = &self.store.library.workspace().context("请选择工作区")?.id;
                ensure!(
                    self.checked_git_dir(id)? == review.dir,
                    "当前工作区已变化，请重新核对"
                );
                self.view.notice = format!("已提交 · {}", git::commit(&review, &message)?);
            }
            Command::Archive(slug, archived) => {
                self.store.archive(&slug, archived)?;
                self.local();
                self.view.notice = if archived {
                    "会话已归档"
                } else {
                    "已重新打开会话"
                }
                .into();
            }
            Command::RenameSession(slug, name) => {
                self.store.rename_session(&slug, name)?;
                self.view.notice = "会话已重命名".into();
            }
            Command::Delete(slug) => {
                self.store.delete_session(&slug)?;
                self.local();
                self.view.notice = "会话已删除".into();
            }
            Command::SaveAcp(slug, session, _) => self.store.save_acp(&slug, session)?,
            Command::SavePermissionMode(slug, agent, session, mode, _) => {
                self.store
                    .save_permission_mode(&slug, agent, session.as_ref(), mode)?;
            }
            Command::CommitDraft(slug, name) => self.store.commit_draft(&slug, name)?,
            Command::ConfigureSession(slug, agent) => self.store.configure_session(&slug, agent)?,
        }
        Ok(())
    }
    fn checked_git_dir(&self, id: &str) -> Result<PathBuf> {
        let project = self.store.library.project().context("请选择项目")?;
        ensure!(project.is_git(), "当前项目不是 Git 工作区");
        let workspace = project.workspace().context("请选择工作区")?;
        ensure!(workspace.id == id, "当前工作区已变化，请重新选择");
        let dir = workspace.directory(project);
        check_worktree_membership(project, workspace)?;
        git::check_worktree(dir)?;
        Ok(dir.to_owned())
    }
    fn local(&mut self) {
        self.view.review = None;
        self.view.notice.clear();
    }
    fn refresh_file_diff(&mut self, file: git::Change) -> Result<()> {
        self.view.patch = std::sync::Arc::default();
        let Some(w) = self.store.library.workspace() else {
            self.view.file = None;
            return Ok(());
        };
        self.view.file = Some(file.clone());
        let dir = self.checked_git_dir(&w.id)?;
        let raw = git::diff(&dir, &file)?;
        self.view.patch = format_patch(&raw);
        Ok(())
    }
    fn refresh_git(&mut self) {
        let v = &mut self.view;
        v.git_error.clear();
        v.branch.clear();
        v.branches.clear();
        v.commits.clear();
        v.head.clear();
        v.files.clear();
        v.file_stats.clear();
        v.patch = std::sync::Arc::default();
        let Some(dir) = v.work_dir.as_deref().filter(|_| v.is_git) else {
            v.file = None;
            v.review = None;
            return;
        };
        let result = (|| -> Result<()> {
            v.branch = git::branch(dir)?;
            v.branches = git::branches(dir).unwrap_or_default();
            v.commits = git::recent_commits(dir, 12).unwrap_or_default();
            v.head = git::head_summary(dir)?;
            v.files = git::changes(dir)?;
            v.file_stats = git::change_stats(dir, &v.files);
            let chosen = v
                .file
                .as_ref()
                .and_then(|file| {
                    v.files
                        .iter()
                        .find(|f| *f == file)
                        .or_else(|| v.files.iter().find(|f| f.path == file.path))
                })
                .or_else(|| v.files.first());
            v.file = chosen.cloned();
            if let Some(f) = chosen {
                let raw = git::diff(dir, f)?;
                v.patch = format_patch(&raw);
            }
            Ok(())
        })();
        if let Err(e) = result {
            v.git_error = format!("{e:#}");
        }
    }
}

fn check_worktree_membership(
    project: &crate::store::Project,
    workspace: &crate::store::WorkArea,
) -> Result<()> {
    if let Some(path) = &workspace.worktree {
        let canonical = path.canonicalize().context("工作树目录不存在")?;
        ensure!(
            git::worktrees(&project.dir)?
                .iter()
                .any(|w| w.dir == canonical),
            "工作树已脱离当前项目"
        );
    }
    Ok(())
}

fn format_patch(raw: &str) -> std::sync::Arc<str> {
    const MAX_LINES: usize = 800;
    const MAX_CHARS: usize = 400;
    let mut patch = String::new();
    for (i, line) in raw.lines().enumerate() {
        if i > 0 {
            patch.push('\n');
        }
        if i == MAX_LINES {
            patch.push_str(git::DIFF_LIMIT_NOTICE);
            break;
        }
        if let Some((end, _)) = line.char_indices().nth(MAX_CHARS) {
            patch.push_str(&line[..end]);
            patch.push('…');
        } else {
            patch.push_str(line);
        }
    }
    patch.into()
}
