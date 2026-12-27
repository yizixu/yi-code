use super::{Checkout, Command, Library, git};
use crate::{bot_commands::require_terminal_user, cli, i18n::t};
use anyhow::{Context, Result, ensure};
use git::Area;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn workspace_target(
    library: &Library,
    project: &Path,
    new_worktree: bool,
    worktree: Option<PathBuf>,
) -> Result<(usize, Checkout)> {
    let path = project.canonicalize()?;
    let index = library
        .projects
        .iter()
        .position(|p| !p.scratch && p.dir.canonicalize().is_ok_and(|dir| dir == path))
        .context(t(
            "Please add this project directory first",
            "请先添加此项目目录",
        ))?;
    let checkout = if new_worktree {
        Checkout::NewWorktree
    } else {
        worktree.map_or(Checkout::Project, Checkout::ExistingWorktree)
    };
    Ok((index, checkout))
}

pub fn mutation(
    library: &Library,
    action: cli::Workspace,
    sender: Option<&str>,
) -> Result<Command> {
    use cli::Workspace as Work;
    Ok(match action {
        Work::Select { id } => {
            let (p, w) = library
                .workspace_index(&id)
                .context(t("Project workspace not found", "找不到项目工作区"))?;
            Command::SelectWorkspace(p, w)
        }
        Work::Create {
            project,
            name,
            new_worktree,
            worktree,
        } => {
            if new_worktree {
                require_terminal_user(sender, t("Creating a Git worktree", "创建 Git 工作树"))?;
            }
            let (index, checkout) = workspace_target(library, &project, new_worktree, worktree)?;
            Command::NewWorkspace(index, name, checkout)
        }
        Work::Edit {
            id,
            name,
            new_worktree,
            worktree,
            project_dir,
        } => {
            if new_worktree {
                require_terminal_user(sender, t("Creating a Git worktree", "创建 Git 工作树"))?;
            }
            let workspace = library
                .workspace_by_id(&id)
                .context(t("Workspace not found", "找不到指定工作区"))?;
            let checkout = if new_worktree {
                Checkout::NewWorktree
            } else if project_dir {
                Checkout::Project
            } else {
                worktree.map_or_else(|| workspace.checkout(), Checkout::ExistingWorktree)
            };
            Command::EditWorkspace(id, name.unwrap_or_else(|| workspace.name.clone()), checkout)
        }
        Work::Delete { id, confirm } => {
            require_terminal_user(sender, t("Deleting a workspace", "删除工作区"))?;
            ensure!(
                confirm,
                "{}",
                t(
                    "Please pass --confirm to confirm deleting the workspace",
                    "请使用 --confirm 确认删除工作区"
                )
            );
            Command::DeleteWorkspace(id)
        }
        _ => unreachable!("handled workspace query"),
    })
}

pub fn git_operation(
    library: &Library,
    action: cli::Git,
    sender: Option<&str>,
) -> Result<impl FnOnce() -> Result<Value> + Send + use<>> {
    use cli::Git as G;
    let workspace = match &action {
        G::Status { workspace }
        | G::Diff { workspace, .. }
        | G::Stage { workspace, .. }
        | G::Unstage { workspace, .. }
        | G::Review { workspace }
        | G::Commit { workspace, .. } => workspace,
    };
    let (project, area) = library
        .workspaces()
        .find(|(_, area)| area.id == *workspace)
        .context(t("Workspace not found", "找不到指定工作区"))?;
    ensure!(
        project.is_git(),
        "{}",
        t(
            "Selected workspace does not belong to a Git project",
            "指定工作区不属于 Git 项目"
        )
    );
    let project_dir = project.dir.clone();
    let dir = area.directory(project).to_owned();
    let worktree = area.worktree.is_some();
    let refresh_stage = matches!(action, G::Stage { .. });
    if matches!(action, G::Commit { .. }) {
        require_terminal_user(sender, t("Committing Git changes", "提交 Git 变更"))?;
    }
    Ok(move || {
        let dir = dir.canonicalize()?;
        if worktree {
            ensure!(
                git::worktrees(&project_dir)?.iter().any(|w| w.dir == dir),
                "{}",
                t(
                    "Worktree is no longer attached to the current project",
                    "工作树已脱离当前项目"
                )
            );
        }
        git::check_worktree(&dir)?;
        match action {
            G::Status { .. } => Ok(
                json!({"branch": git::branch(&dir)?, "changes": git::changes(&dir)?.iter().map(|f| {
                    json!({"path": f.path, "status": f.status, "area": match f.area { Area::Staged => "staged", Area::Working => "working", Area::Untracked => "untracked" }})
                }).collect::<Vec<_>>()}),
            ),
            G::Diff { path, area, .. } => {
                let area = match area {
                    cli::GitArea::Staged => Area::Staged,
                    cli::GitArea::Working => Area::Working,
                    cli::GitArea::Untracked => Area::Untracked,
                };
                let change = git::changes(&dir)?
                    .into_iter()
                    .find(|f| f.path == path && f.area == area)
                    .context(t("No changes found for this file", "没有找到该文件的变更"))?;
                Ok(json!({"diff": git::diff(&dir, &change)?}))
            }
            G::Stage { path, .. } | G::Unstage { path, .. } => {
                let change = git::changes(&dir)?
                    .into_iter()
                    .find(|f| f.path == path && (f.area != Area::Staged) == refresh_stage)
                    .context(t(
                        "No matching file change found",
                        "没有找到需要操作的文件变更",
                    ))?;
                git::toggle_stage(&dir, &change)?;
                Ok(json!({"applied": true}))
            }
            G::Review { .. } => {
                let review = git::review(&dir)?;
                Ok(
                    json!({"branch": review.branch, "head": review.head, "tree": review.tree, "files": review.files, "reviewed": review_id(&review)}),
                )
            }
            G::Commit {
                message, reviewed, ..
            } => {
                ensure!(
                    !message.trim().is_empty(),
                    "{}",
                    t("Please enter a commit message", "请输入提交说明")
                );
                let review = git::review(&dir)?;
                ensure!(
                    review_id(&review) == reviewed,
                    "{}",
                    t(
                        "Staged changes have changed, please run git review again",
                        "暂存内容已变化，请重新执行 git review"
                    )
                );
                Ok(json!({"commit": git::commit(&review, &message)?}))
            }
        }
    })
}

fn review_id(review: &git::Review) -> String {
    let content = json!([review.dir, review.branch, review.head, review.tree]);
    format!("{:x}", Sha256::digest(content.to_string()))
}
