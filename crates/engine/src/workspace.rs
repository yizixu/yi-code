pub use commands::{git_operation, mutation};
mod commands;
mod scripts;
pub use scripts::{ScriptCommand, script};

use crate::{
    acp::SavedSession,
    agent::Agent,
    git,
    i18n::t,
    store::{
        Bot, Checkout, Conversation, Group, HelperResult, Library, PermissionMode, SessionLaunch,
        Store,
    },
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
    Add(PathBuf, Option<String>),
    RenameProject(usize, String),
    DeleteProject(usize),
    ReorderProject(usize, usize),
    ReorderWorkspace(usize, usize, usize),
    ReorderSession(String, String, String),
    ReorderGlobalBot(uuid::Uuid, uuid::Uuid),
    ReorderGroup(uuid::Uuid, uuid::Uuid),
    SelectWorkspace(usize, usize),
    SelectGroup(Option<uuid::Uuid>),
    SelectSession(String),
    CloseSession(String),
    CloseSessionAvoid(String, HashSet<String>),
    CloseSessionsAvoid(Vec<String>, HashSet<String>),
    NewWorkspace(usize, String, Checkout),
    EditWorkspace(String, String, Checkout),
    DeleteWorkspace(String),
    CleanMergedWorkspace {
        id: String,
        branch: String,
        base_branch: String,
    },
    NewSession(usize, usize, Agent),
    SaveGlobalBot(Bot),
    DeleteGlobalBot(uuid::Uuid),
    SaveProjectScript(usize, crate::store::ProjectScript),
    DeleteProjectScript(usize, uuid::Uuid),
    SaveGroup(String, Group, Vec<Conversation>),
    DeleteGroup(String, uuid::Uuid),
    RunGlobalBot(String, uuid::Uuid, String, SessionLaunch),
    CreateSession(
        String,
        String,
        String,
        Agent,
        SessionLaunch,
        Option<crate::extensions::ExtensionSelection>,
    ),
    ForkSession(String, String, String, Agent, Option<uuid::Uuid>),
    CommitCliDraft(String),
    #[allow(dead_code)]
    File(git::Change),
    Stage(String, git::Change),
    StageBatch(String, Vec<String>),
    UnstageBatch(String, Vec<String>),
    StageAll(String),
    UnstageAll(String),
    Discard(String, git::Change),
    DiscardBatch(String, Vec<git::Change>),
    CheckoutBranch(String, String, bool),
    CheckoutRemoteBranch(String, String),
    GitFetch(String),
    GitPull(String),
    GitPush(String),
    #[cfg_attr(not(test), allow(dead_code))]
    Review(String),
    #[allow(dead_code)]
    Commit(git::Review, String),
    QuickCommit(String, String),
    UndoCommit(String),
    Archive(String, bool),
    ArchiveSessions(Vec<String>, bool),
    ArchiveWithResults {
        slugs: Vec<String>,
        results: std::sync::Arc<[HelperResult]>,
        automatic: bool,
    },
    RenameSession(String, String),
    PromoteSideChat(String),
    Delete(String),
    DeleteSessions(Vec<String>),
    SaveAcp(String, SavedSession, uuid::Uuid),
    SavePermissionMode(
        String,
        Agent,
        Option<SavedSession>,
        PermissionMode,
        uuid::Uuid,
    ),
    SaveSessionConfig(
        String,
        Agent,
        Option<SavedSession>,
        crate::store::SavedSessionConfig,
    ),
    CommitDraft(String, Option<String>),
    ConfigureSession(String, Agent),
    AssignSessionBot(String, Option<uuid::Uuid>),
    SetSessionExtensions(String, Option<crate::extensions::ExtensionSelection>),
}
impl Command {
    pub fn refreshes_git_in_backend(&self) -> bool {
        matches!(
            self,
            Command::RefreshGit
                | Command::Stage(..)
                | Command::StageBatch(..)
                | Command::UnstageBatch(..)
                | Command::StageAll(_)
                | Command::UnstageAll(_)
                | Command::Discard(..)
                | Command::DiscardBatch(..)
                | Command::CheckoutBranch(..)
                | Command::CheckoutRemoteBranch(..)
                | Command::GitFetch(_)
                | Command::GitPull(_)
                | Command::GitPush(_)
                | Command::Commit(..)
                | Command::QuickCommit(..)
                | Command::UndoCommit(_)
        )
    }
}

#[derive(Clone, Default)]
pub struct GitSnapshot {
    pub branch: String,
    pub sync: git::SyncStatus,
    pub can_undo_commit: bool,
    pub branches: Vec<String>,
    pub remote_branches: Vec<git::RemoteBranch>,
    pub commits: Vec<git::CommitSummary>,
    pub head: String,
    pub files: Vec<git::Change>,
    pub file_stats: HashMap<git::Change, (usize, usize)>,
    pub file: Option<git::Change>,
    pub patch: std::sync::Arc<str>,
    pub git_error: String,
    pub workspace_error: Option<String>,
}

#[derive(Clone, Default)]
pub struct View {
    pub library: Library,
    pub work_dir: Option<PathBuf>,
    pub workspace_error: Option<String>,
    pub is_git: bool,
    pub branch: String,
    pub sync: git::SyncStatus,
    pub can_undo_commit: bool,
    pub undone_commit_message: Option<String>,
    pub branches: Vec<String>,
    pub remote_branches: Vec<git::RemoteBranch>,
    pub commits: Vec<git::CommitSummary>,
    pub files: Vec<git::Change>,
    pub file_stats: HashMap<git::Change, (usize, usize)>,
    pub file: Option<git::Change>,
    pub review: Option<git::Review>,
    pub head: String,
    pub notice: String,
    pub notice_seq: u64,
    pub patch: std::sync::Arc<str>,
    pub git_error: String,
}

impl View {
    pub fn copy_git_state_from(&mut self, other: &View) {
        self.branch = other.branch.clone();
        self.sync = other.sync.clone();
        self.can_undo_commit = other.can_undo_commit;
        self.branches = other.branches.clone();
        self.remote_branches = other.remote_branches.clone();
        self.commits = other.commits.clone();
        self.head = other.head.clone();
        self.files = other.files.clone();
        self.file_stats = other.file_stats.clone();
        self.file = other.file.clone();
        self.patch = other.patch.clone();
        self.git_error = other.git_error.clone();
    }

    pub fn clear_git_state(&mut self) {
        self.git_error.clear();
        self.branch.clear();
        self.sync = git::SyncStatus::default();
        self.can_undo_commit = false;
        self.branches.clear();
        self.remote_branches.clear();
        self.commits.clear();
        self.head.clear();
        self.files.clear();
        self.file_stats.clear();
        self.patch = std::sync::Arc::default();
    }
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
        let defer_git_worktree_check = matches!(
            cmd,
            Command::SelectWorkspace(..) | Command::SelectSession(..) | Command::SelectGroup(..)
        );
        let refresh_git = cmd.refreshes_git_in_backend();
        let prev_target = self
            .view
            .library
            .project()
            .and_then(|p| Some((p.dir.clone(), p.workspace()?.worktree.clone(), p.is_git())));
        self.view.undone_commit_message = None;
        let result = self.apply(cmd);
        let next_target = self
            .store
            .library
            .project()
            .and_then(|p| Some((p.dir.clone(), p.workspace()?.worktree.clone(), p.is_git())));
        let workspace_changed = self.view.library.workspace().map(|w| &w.id)
            != self.store.library.workspace().map(|w| &w.id)
            || self.view.library.directory() != self.store.library.directory();
        let same_validated_dir = !refresh_directory
            && prev_target == next_target
            && self.view.workspace_error.is_none()
            && (next_target.is_none() || self.view.work_dir.is_some());
        self.view.library = self.store.library.clone();
        if refresh_directory || (workspace_changed && !same_validated_dir) {
            let project = self.view.library.project();
            let workspace = project.and_then(|p| Some((p, p.workspace()?)));
            let dir = workspace
                .map(|(p, w)| {
                    let dir = w.directory(p);
                    ensure!(
                        dir.is_dir(),
                        "{}",
                        crate::tf!(
                            "Workspace directory does not exist: {}",
                            "工作区目录不存在：{}",
                            dir.display()
                        )
                    );
                    if !defer_git_worktree_check {
                        check_worktree_membership(p, w)?;
                        if p.is_git() {
                            git::check_worktree(dir)?;
                        }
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
            self.view.clear_git_state();
        } else if workspace_changed {
            self.view.review = None;
        }
        if refresh_git {
            self.refresh_git();
        }
        (self.view.clone(), result.err().map(|e| format!("{e:#}")))
    }
    fn apply(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Refresh | Command::RefreshGit => {}
            Command::SaveGroup(workspace, group, additions) => {
                self.store.save_group(&workspace, group, additions)?;
            }
            Command::DeleteGroup(workspace, id) => self.store.delete_group(&workspace, id)?,
            Command::Add(path, name) => {
                self.store.add_with_name(&path, name)?;
                self.local();
                self.set_notice(t("Project added", "项目已添加"));
            }
            Command::RenameProject(project, name) => {
                self.store.rename_project(project, name)?;
                self.set_notice(t("Project renamed", "项目已重命名"));
            }
            Command::DeleteProject(project) => {
                self.store.delete_project(project)?;
                self.local();
                self.set_notice(t("Project deleted", "项目已删除"));
            }
            Command::ReorderProject(from, to) => self.store.reorder_project(from, to)?,
            Command::ReorderWorkspace(project, from, to) => {
                self.store.reorder_workspace(project, from, to)?
            }
            Command::ReorderSession(workspace_id, from, to) => {
                self.store.reorder_session(&workspace_id, &from, &to)?
            }
            Command::ReorderGlobalBot(from, to) => self.store.reorder_global_bot(from, to)?,
            Command::ReorderGroup(from, to) => self.store.reorder_group(from, to)?,
            Command::SelectWorkspace(p, w) => {
                self.store.select_workspace(p, w)?;
                self.local();
            }
            Command::SelectSession(slug) => self.store.select_session(&slug)?,
            Command::SelectGroup(id) => self.store.select_group(id)?,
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
                self.set_notice(t("Workspace created", "工作区已创建"));
            }
            Command::EditWorkspace(id, name, checkout) => {
                self.store.edit_workspace(&id, name, checkout)?;
                self.set_notice(t("Workspace updated", "工作区已更新"));
            }
            Command::DeleteWorkspace(id) => {
                self.store.delete_workspace(&id)?;
                self.local();
                self.set_notice(t("Workspace deleted", "工作区已删除"));
            }
            Command::CleanMergedWorkspace {
                id,
                branch,
                base_branch: _,
            } => {
                let Some((p, w)) = self.store.library.workspace_index(&id) else {
                    return Ok(());
                };
                let project = &self.store.library.projects[p];
                let workspace = &project.workspaces[w];
                let Some(worktree_path) = workspace.worktree.clone() else {
                    return Ok(());
                };
                if !project.is_git() || !worktree_path.is_dir() {
                    return Ok(());
                }
                let Some(info) = git::merged_branch_info(&worktree_path) else {
                    return Ok(());
                };
                if info.branch != branch || !info.clean {
                    return Ok(());
                }
                let project_dir = project.dir.clone();
                let managed = self.store.is_managed_worktree(&worktree_path);
                let shared_worktree = self
                    .store
                    .library
                    .projects
                    .iter()
                    .flat_map(|proj| proj.workspaces.iter())
                    .any(|other| {
                        other.id != id && other.worktree.as_deref() == Some(worktree_path.as_path())
                    });
                self.store.delete_workspace(&id)?;
                self.local();
                if managed && !shared_worktree {
                    let _ = git::remove_worktree(&project_dir, &worktree_path, Some(&info.branch));
                }
            }
            Command::NewSession(project, workspace, agent) => {
                self.store.new_session(project, workspace, agent)?
            }
            Command::SaveGlobalBot(bot) => {
                self.store.save_global_bot(bot)?;
                self.set_notice(t("Bot saved", "Bot 已保存"));
            }
            Command::DeleteGlobalBot(bot) => {
                self.store.delete_global_bot(bot)?;
                self.set_notice(t("Bot deleted", "Bot 已删除"));
            }
            Command::SaveProjectScript(project, script) => {
                self.store.save_project_script(project, script)?;
                self.set_notice(t("Script saved", "脚本已保存"));
            }
            Command::DeleteProjectScript(project, id) => {
                self.store.delete_project_script(project, id)?;
                self.set_notice(t("Script deleted", "脚本已删除"));
            }
            Command::RunGlobalBot(workspace, bot, slug, launch) => {
                let active = launch.activates();
                self.store.run_global_bot(&workspace, bot, slug, launch)?;
                if active {
                    self.local();
                }
            }
            Command::CreateSession(workspace, slug, name, agent, launch, selection) => {
                let active = launch.activates();
                self.store.create_session_with_extensions(
                    &workspace, slug, name, agent, launch, selection,
                )?;
                if active {
                    self.local();
                }
            }
            Command::ForkSession(workspace, slug, name, agent, bot_id) => {
                self.store.create_session_with_bot(
                    &workspace,
                    slug,
                    name,
                    agent,
                    SessionLaunch::Active,
                    bot_id,
                )?;
                self.local();
            }
            Command::CommitCliDraft(slug) => self.store.commit_draft(&slug, None)?,
            Command::File(file) => self.view.file = Some(file),
            Command::Stage(slug, file) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::toggle_stage(&dir, &file)?;
                self.set_notice(format!(
                    "{} · {}",
                    if file.area == git::Area::Staged {
                        t("Unstaged", "已取消暂存")
                    } else {
                        t("Staged", "已暂存")
                    },
                    file.path
                ));
                self.view.file = Some(file);
            }
            Command::StageBatch(slug, paths) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let count = paths.len();
                git::stage_files(&dir, &paths)?;
                self.set_notice(crate::tf!(
                    "Staged {count} files",
                    "已批量暂存 {count} 个文件"
                ));
            }
            Command::UnstageBatch(slug, paths) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let count = paths.len();
                git::unstage_files(&dir, &paths)?;
                self.set_notice(crate::tf!(
                    "Unstaged {count} files",
                    "已批量取消暂存 {count} 个文件"
                ));
            }
            Command::StageAll(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::stage_all(&dir)?;
                self.set_notice(t("Staged all changes", "已暂存全部变更"));
            }
            Command::UnstageAll(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::unstage_all(&dir)?;
                self.set_notice(t("Unstaged all changes", "已取消全部暂存"));
            }
            Command::Discard(slug, file) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::discard(&dir, &file)?;
                self.set_notice(crate::tf!(
                    "Discarded changes · {}",
                    "已丢弃改动 · {}",
                    file.path
                ));
            }
            Command::DiscardBatch(slug, files) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let count = files.len();
                git::discard_files(&dir, &files)?;
                self.set_notice(crate::tf!(
                    "Discarded changes in {count} files",
                    "已批量丢弃 {count} 个文件的改动"
                ));
            }
            Command::CheckoutBranch(slug, branch, create) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                git::checkout_branch(&dir, &branch, create)?;
                self.set_notice(if create {
                    crate::tf!(
                        "Created and switched to branch · {}",
                        "已创建并切换到分支 · {}",
                        branch.trim()
                    )
                } else {
                    crate::tf!(
                        "Switched to branch · {}",
                        "已切换到分支 · {}",
                        branch.trim()
                    )
                });
            }
            Command::CheckoutRemoteBranch(slug, remote_branch) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let local_branch = git::checkout_remote_branch(&dir, &remote_branch)?;
                self.set_notice(crate::tf!(
                    "Checked out remote branch {} · current branch {}",
                    "已检出远程分支 {} · 当前分支 {}",
                    remote_branch.trim(),
                    local_branch
                ));
            }
            Command::GitFetch(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let summary = git::fetch(&dir)?;
                self.set_notice(crate::tf!(
                    "Fetch complete · {summary}",
                    "获取远端完成 · {summary}"
                ));
            }
            Command::GitPull(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let summary = git::pull(&dir)?;
                self.set_notice(crate::tf!(
                    "Pull succeeded · {summary}",
                    "拉取成功 · {summary}"
                ));
            }
            Command::GitPush(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let summary = git::push(&dir)?;
                self.set_notice(crate::tf!(
                    "Push succeeded · {summary}",
                    "推送成功 · {summary}"
                ));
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
                    "{}",
                    t("Please review staged changes again", "请重新核对暂存内容")
                );
                let id = &self
                    .store
                    .library
                    .workspace()
                    .context(t("Please select a workspace", "请选择工作区"))?
                    .id;
                ensure!(
                    self.checked_git_dir(id)? == review.dir,
                    "{}",
                    t(
                        "Current workspace has changed, please review again",
                        "当前工作区已变化，请重新核对"
                    )
                );
                self.set_notice(crate::tf!(
                    "Committed · {}",
                    "已提交 · {}",
                    git::commit(&review, &message)?
                ));
            }
            Command::QuickCommit(slug, message) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let review = git::review(&dir)?;
                self.set_notice(crate::tf!(
                    "Committed · {}",
                    "已提交 · {}",
                    git::commit(&review, &message)?
                ));
            }
            Command::UndoCommit(slug) => {
                self.view.notice.clear();
                let dir = self.checked_git_dir(&slug)?;
                let undone = git::undo_last_commit(&dir)?;
                self.view.undone_commit_message = Some(undone.message);
                self.set_notice(crate::tf!(
                    "Undid commit · {}",
                    "已撤销提交 · {}",
                    undone.summary
                ));
            }
            Command::Archive(slug, archived) => {
                self.store.archive(&slug, archived)?;
                self.local();
                self.set_notice(if archived {
                    t("Chat archived", "会话已归档")
                } else {
                    t("Chat reopened", "已重新打开会话")
                });
            }
            Command::ArchiveWithResults {
                slugs,
                results,
                automatic,
            } => {
                let count = self.store.archive_sessions(&slugs, true, &results)?;
                if !automatic {
                    self.local();
                    self.set_notice(crate::tf!(
                        "Archived {count} chats",
                        "已归档 {count} 个会话"
                    ));
                }
            }
            Command::ArchiveSessions(slugs, archived) => {
                let count = self.store.archive_sessions(&slugs, archived, &[])?;
                self.local();
                if count > 0 {
                    self.set_notice(if archived {
                        crate::tf!("Archived {count} chats", "已归档 {count} 个会话")
                    } else {
                        crate::tf!("Restored {count} chats", "已恢复 {count} 个会话")
                    });
                }
            }
            Command::RenameSession(slug, name) => {
                self.store.rename_session(&slug, name)?;
                self.set_notice(t("Chat renamed", "会话已重命名"));
            }
            Command::PromoteSideChat(slug) => {
                self.store.promote_side_chat(&slug)?;
                self.set_notice(t("Promoted to regular chat", "已转为常规会话"));
            }
            Command::Delete(slug) => {
                self.store.delete_session(&slug)?;
                self.local();
                self.set_notice(t("Chat deleted", "会话已删除"));
            }
            Command::DeleteSessions(slugs) => {
                let count = self.store.delete_sessions(&slugs)?;
                self.local();
                if count > 0 {
                    self.set_notice(crate::tf!("Deleted {count} chats", "已删除 {count} 个会话"));
                }
            }
            Command::SaveAcp(slug, session, _) => self.store.save_acp(&slug, session)?,
            Command::SavePermissionMode(slug, agent, session, mode, _) => {
                self.store
                    .save_permission_mode(&slug, agent, session.as_ref(), mode)?;
            }
            Command::SaveSessionConfig(slug, agent, session, config) => {
                self.store
                    .save_session_config(&slug, agent, session.as_ref(), config)?;
            }
            Command::CommitDraft(slug, name) => self.store.commit_draft(&slug, name)?,
            Command::ConfigureSession(slug, agent) => self.store.configure_session(&slug, agent)?,
            Command::AssignSessionBot(slug, bot_id) => {
                self.store.assign_session_bot(&slug, bot_id)?
            }
            Command::SetSessionExtensions(slug, selection) => {
                self.store.set_session_extensions(&slug, selection)?
            }
        }
        Ok(())
    }
    fn checked_git_dir(&self, id: &str) -> Result<PathBuf> {
        let project = self
            .store
            .library
            .project()
            .context(t("Please select a project", "请选择项目"))?;
        ensure!(
            project.is_git(),
            "{}",
            t(
                "Current project is not a Git workspace",
                "当前项目不是 Git 工作区"
            )
        );
        let workspace = project
            .workspace()
            .context(t("Please select a workspace", "请选择工作区"))?;
        ensure!(
            workspace.id == id,
            "{}",
            t(
                "Current workspace has changed, please select again",
                "当前工作区已变化，请重新选择"
            )
        );
        let dir = workspace.directory(project);
        check_worktree_membership(project, workspace)?;
        git::check_worktree(dir)?;
        Ok(dir.to_owned())
    }
    fn set_notice(&mut self, message: impl Into<String>) {
        self.view.notice = message.into();
        self.view.notice_seq = self.view.notice_seq.wrapping_add(1);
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
        v.clear_git_state();
        let Some(dir) = v.work_dir.as_deref().filter(|_| v.is_git) else {
            v.file = None;
            v.review = None;
            return;
        };
        let snapshot = load_git_snapshot(None, None, dir, v.file.as_ref());
        v.branch = snapshot.branch;
        v.sync = snapshot.sync;
        v.can_undo_commit = snapshot.can_undo_commit;
        v.branches = snapshot.branches;
        v.remote_branches = snapshot.remote_branches;
        v.commits = snapshot.commits;
        v.head = snapshot.head;
        v.files = snapshot.files;
        v.file_stats = snapshot.file_stats;
        v.file = snapshot.file;
        v.patch = snapshot.patch;
        v.git_error = snapshot.git_error;
    }
}

pub fn load_git_snapshot(
    project_dir: Option<&std::path::Path>,
    worktree: Option<&std::path::Path>,
    dir: &std::path::Path,
    preferred_file: Option<&git::Change>,
) -> GitSnapshot {
    let mut snapshot = GitSnapshot::default();
    if let Some(project_dir) = project_dir {
        let validation = (|| -> Result<()> {
            check_worktree_membership_paths(project_dir, worktree)?;
            git::check_worktree(dir)?;
            Ok(())
        })();
        if let Err(error) = validation {
            snapshot.workspace_error = Some(format!("{error:#}"));
            return snapshot;
        }
    }
    let result = (|| -> Result<()> {
        snapshot.branch = git::branch(dir)?;
        snapshot.sync = git::sync_status(dir);
        snapshot.can_undo_commit = git::can_undo_commit_with_sync(dir, &snapshot.sync);
        snapshot.branches = git::branches(dir).unwrap_or_default();
        snapshot.remote_branches = git::remote_branches(dir).unwrap_or_default();
        snapshot.commits = git::recent_commits(dir, 12).unwrap_or_default();
        snapshot.head = git::head_summary(dir)?;
        snapshot.files = git::changes(dir)?;
        snapshot.file_stats = git::change_stats(dir, &snapshot.files);
        let chosen = preferred_file
            .and_then(|file| {
                snapshot
                    .files
                    .iter()
                    .find(|f| *f == file)
                    .or_else(|| snapshot.files.iter().find(|f| f.path == file.path))
            })
            .or_else(|| snapshot.files.first());
        snapshot.file = chosen.cloned();
        if let Some(f) = chosen {
            let raw = git::diff(dir, f)?;
            snapshot.patch = format_patch(&raw);
        }
        Ok(())
    })();
    if let Err(e) = result {
        snapshot.git_error = format!("{e:#}");
    }
    snapshot
}

pub fn load_file_diff(
    project_dir: &std::path::Path,
    worktree: Option<&std::path::Path>,
    dir: &std::path::Path,
    file: &git::Change,
) -> Result<std::sync::Arc<str>> {
    check_worktree_membership_paths(project_dir, worktree)?;
    git::check_worktree(dir)?;
    let raw = git::diff(dir, file)?;
    Ok(format_patch(&raw))
}

fn check_worktree_membership(
    project: &crate::store::Project,
    workspace: &crate::store::WorkArea,
) -> Result<()> {
    check_worktree_membership_paths(&project.dir, workspace.worktree.as_deref())
}

fn check_worktree_membership_paths(
    project_dir: &std::path::Path,
    worktree: Option<&std::path::Path>,
) -> Result<()> {
    if let Some(path) = worktree {
        let canonical = path
            .canonicalize()
            .context(t("Worktree directory does not exist", "工作树目录不存在"))?;
        ensure!(
            git::worktrees(project_dir)?
                .iter()
                .any(|w| w.dir == canonical),
            "{}",
            t(
                "Worktree is no longer attached to the current project",
                "工作树已脱离当前项目"
            )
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
            patch.push_str(git::diff_limit_notice());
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
