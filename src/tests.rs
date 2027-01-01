use crate::{
    agent::Agent,
    git,
    store::{Bot, Checkout, SessionLaunch, Store},
    workspace::{Backend, Command},
};
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};
use uuid::Uuid;

fn git_cmd(path: &Path, args: &[&str]) -> Result<()> {
    let out = crate::command::command(&crate::command::executable("git.exe")?)
        .arg("-C")
        .arg(path)
        .args(args)
        .output()
        .with_context(|| format!("无法运行 git {args:?}"))?;
    ensure!(
        out.status.success(),
        "git {args:?} ({})\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn bot_config_and_runs_persist_globally_across_workspaces() -> Result<()> {
    let root = tempfile::tempdir()?;
    let data = root.path().join("data");
    let project = root.path().join("project");
    fs::create_dir(&project)?;
    let id = Uuid::new_v4();
    let workspace_id;
    let other;
    {
        let mut store = Store::open(data.clone())?;
        store.add_with_name(&project, None)?;
        let p = store.library.selected.unwrap();
        store.create_workspace(p, "审查".into(), Checkout::Project)?;
        workspace_id = store.library.workspace().unwrap().id.clone();
        store.create_workspace(p, "其他工作区".into(), Checkout::Project)?;
        other = store.library.workspace().unwrap().id.clone();
        let mut bot = Bot {
            id,
            name: " 检查改动 ".into(),
            agent: Agent::CodexChat,
            prompt: " 列出需要补测的地方。 ".into(),
            defaults: Default::default(),
            avatar: None,
        };
        store.save_global_bot(bot.clone())?;
        // Global Bot can run directly in any workspace
        store.run_global_bot(
            &other,
            id,
            "other-workspace-run".into(),
            SessionLaunch::Active,
        )?;
        store.new_session(p, 0, Agent::AntigravityChat)?;
        store.run_global_bot(&workspace_id, id, "first-run".into(), SessionLaunch::Active)?;
        bot.prompt = "按严重程度列出回归风险。".into();
        store.save_global_bot(bot)?;
        store.run_global_bot(
            &workspace_id,
            id,
            "second-run".into(),
            SessionLaunch::Active,
        )?;
        assert!(
            store
                .run_global_bot(&workspace_id, id, "first-run".into(), SessionLaunch::Active)
                .is_err()
        );
        let workspace = store.library.workspace().unwrap();
        assert_eq!(workspace.sessions.len(), 3);
        assert_eq!(workspace.session().unwrap().slug, "second-run");
        assert!(workspace.session().unwrap().can_configure());
        store.configure_session("second-run", Agent::AntigravityChat)?;
        assert_eq!(store.library.session().unwrap().bot_id, Some(id));
        assert_eq!(
            store.library.global_bot(id).unwrap().agent,
            Agent::CodexChat
        );
        store.commit_draft("second-run", None)?;
        assert!(
            store
                .configure_session("second-run", Agent::CodexChat)
                .is_err()
        );
    }
    let mut store = Store::open(data)?;
    let bot = store.library.global_bot(id).unwrap();
    assert_eq!(bot.name, "检查改动");
    assert_eq!(bot.prompt, "按严重程度列出回归风险。");
    let workspace = store.library.workspace().unwrap();
    assert_eq!(workspace.sessions.len(), 2);
    assert_eq!(workspace.sessions[0].agent, Agent::CodexChat);
    assert_eq!(workspace.sessions[1].agent, Agent::AntigravityChat);
    assert!(!workspace.sessions[1].can_configure());
    store.delete_global_bot(id)?;
    assert!(store.library.global_bots.is_empty());
    let workspace = store.library.workspace().unwrap();
    assert_eq!(workspace.sessions.len(), 2);
    Ok(())
}

#[test]
fn global_bot_persists_and_attaches_bot_id_to_runs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let id = uuid::Uuid::new_v4();
    {
        let mut store = Store::open(data.clone())?;
        store.save_global_bot(Bot {
            id,
            name: "秘书".into(),
            agent: Agent::CodexChat,
            prompt: "整理今天的待办事项与周报。".into(),
            defaults: Default::default(),
            avatar: None,
        })?;
        assert!(
            store
                .save_global_bot(Bot {
                    id: uuid::Uuid::new_v4(),
                    name: "秘书".into(),
                    agent: Agent::AntigravityChat,
                    prompt: "重名检查".into(),
                    defaults: Default::default(),
                    avatar: None,
                })
                .is_err()
        );
        let scratch_id = store.library.scratch_workspace().unwrap().id.clone();
        store.run_global_bot(
            &scratch_id,
            id,
            "global-run-1".into(),
            SessionLaunch::Active,
        )?;
        let session = store.library.session().unwrap();
        assert_eq!(session.slug, "global-run-1");
        assert_eq!(session.bot_id, Some(id));
        let found = store.library.global_bot(id).unwrap();
        assert_eq!(found.name, "秘书");
        store.create_session_with_bot(
            &scratch_id,
            "fork".into(),
            "分叉".into(),
            session.agent,
            SessionLaunch::Active,
            session.bot_id,
        )?;
        assert_eq!(store.library.session().unwrap().bot_id, Some(id));

        // Assigning/unassigning a global Bot on a draft session before first message
        let project = temp.path().join("repo");
        std::fs::create_dir_all(&project)?;
        store.add_with_name(&project, None)?;
        let p = store.library.selected.unwrap();
        store.create_workspace(p, "主目录".into(), Checkout::Project)?;
        store.new_session(p, 0, Agent::AntigravityChat)?;
        let draft_slug = store.library.session().unwrap().slug.clone();
        store.assign_session_bot(&draft_slug, Some(id))?;
        let assigned = store.library.session().unwrap();
        assert_eq!(assigned.bot_id, Some(id));
        assert_eq!(assigned.agent, Agent::CodexChat);
        assert_eq!(assigned.name, "秘书 · New topic");

        store.assign_session_bot(&draft_slug, None)?;
        let cleared = store.library.session().unwrap();
        assert_eq!(cleared.bot_id, None);
        assert_eq!(cleared.name, "New chat");

        store.select_session("global-run-1")?;
    }
    let mut store = Store::open(data)?;
    assert_eq!(store.library.global_bots.len(), 1);
    assert_eq!(store.library.session().unwrap().bot_id, Some(id));
    store.delete_global_bot(id)?;
    assert!(store.library.global_bots.is_empty());
    Ok(())
}

#[test]
fn changes_belong_to_selected_worktree() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let main = temp.path().join("主 仓库");
    fs::create_dir(&main)?;
    git_cmd(&main, &["init", "-b", "main"])?;
    fs::write(main.join("说明.txt"), "base\n")?;
    git_cmd(&main, &["add", "--", "."])?;
    git_cmd(
        &main,
        &[
            "-c",
            "user.name=Smoke",
            "-c",
            "user.email=yi@example.invalid",
            "commit",
            "-m",
            "test: 初始化隔离工作树",
        ],
    )?;
    let wt = temp.path().join("任务 空格");
    git::worktree(&main, &wt, "yi/中文任务")?;
    fs::write(wt.join("说明.txt"), "staged\n")?;
    git_cmd(&wt, &["add", "说明.txt"])?;
    fs::write(wt.join("说明.txt"), "pending\n")?;
    fs::write(wt.join("新增 [1].txt"), "new line\n")?;
    let files = git::changes(&wt)?;
    assert_eq!(files.len(), 3);
    let find = |area| {
        files
            .iter()
            .find(|f| f.area == area)
            .context("缺少对应的变更")
    };
    let staged = find(git::Area::Staged)?;
    let pending = find(git::Area::Working)?;
    assert_eq!(staged.path, pending.path);
    let staged_patch = git::diff(&wt, staged)?;
    assert!(staged_patch.contains("+staged") && !staged_patch.contains("pending"));
    assert!(git::diff(&wt, pending)?.contains("+pending"));
    let new = find(git::Area::Untracked)?;
    assert!(git::diff(&wt, new)?.contains("+new line"));
    let preview = git::review(&wt)?;
    assert_eq!(preview.files, ["说明.txt"]);
    git_cmd(&wt, &["config", "user.name", "Smoke"])?;
    git_cmd(&wt, &["config", "user.email", "smoke@example.invalid"])?;
    git::toggle_stage(&wt, new)?;
    assert!(git::commit(&preview, "test: 应当拒绝过期确认").is_err());
    let added = git::changes(&wt)?
        .into_iter()
        .find(|f| f.path == new.path)
        .context("新增路径")?;
    git::toggle_stage(&wt, &added)?;
    assert_eq!(fs::read_to_string(wt.join(&new.path))?, "new line\n");
    assert!(git::commit(&preview, "  ").is_err());
    let head = git::summary(&wt, "HEAD")?;
    let hook = main.join(".git/hooks/pre-commit");
    fs::write(
        &hook,
        "#!/bin/sh\ngit --literal-pathspecs add -- '新增 [1].txt'\n",
    )?;
    let error = git::commit(&preview, "test: 拒绝执行中暂存变化")
        .unwrap_err()
        .to_string();
    assert!(error.contains("重新核对"), "{error}");
    assert_eq!(git::summary(&wt, "HEAD")?, head);
    fs::remove_file(hook)?;
    git::toggle_stage(&wt, &added)?;
    let done = git::commit(&git::review(&wt)?, "fix: 提交已暂存版本")?;
    assert!(done.contains("fix: 提交已暂存版本"));
    assert_eq!(git::changes(&wt)?.len(), 2);
    assert!(git::diff(&wt, pending)?.contains("-staged"));
    assert!(git::changes(&main)?.is_empty());
    Ok(())
}

#[test]
fn workspace_lock_and_invalid_state() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().to_owned();
    let store = Store::open(root.clone())?;
    assert!(Store::open(root.clone()).is_err());
    drop(store);
    let state = root.join("library/workspace.json");
    fs::write(&state, "{broken")?;
    assert!(Store::open(root).is_err());
    assert_eq!(fs::read_to_string(state)?, "{broken");
    Ok(())
}

#[test]
fn scratch_workspace_starts_without_git_repo() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut store = Store::open(temp.path().to_owned())?;
    assert_eq!(store.library.projects.len(), 1);
    assert!(store.library.projects[0].scratch);
    assert_eq!(store.library.projects[0].name(), "Chats");
    assert!(store.library.workspace().is_some());
    store.new_session(0, 0, Agent::AntigravityChat)?;
    assert_eq!(store.library.session().unwrap().name, "New chat");
    assert!(store.library.directory().unwrap().is_dir());
    Ok(())
}

fn new_named_session(
    store: &mut Store,
    project: usize,
    workspace: usize,
    name: &str,
) -> Result<String> {
    store.new_session(project, workspace, Agent::CodexChat)?;
    let slug = store
        .library
        .session()
        .context("应当自动选中新会话")?
        .slug
        .clone();
    store.commit_draft(&slug, Some(name.to_owned()))?;
    Ok(slug)
}

#[test]
fn plain_project_requires_workspace_and_restores_selected_tabs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let folder = temp.path().join("普通 项目");
    let data = temp.path().join("data");
    fs::create_dir(&folder)?;
    fs::write(folder.join("note.txt"), "hello")?;
    let mut store = Store::open(data.clone())?;
    assert!(store.add_with_name(&folder.join("missing"), None).is_err());
    assert!(store.add_with_name(&folder.join("note.txt"), None).is_err());
    store.add_with_name(&folder, None)?;
    store.add_with_name(&folder.join("."), None)?;
    assert_eq!(store.library.projects.len(), 2);
    let project = store.library.selected.unwrap();
    assert!(store.new_session(project, 0, Agent::CodexChat).is_err());
    assert!(
        store
            .create_workspace(project, "不适用".into(), Checkout::NewWorktree)
            .is_err()
    );
    store.create_workspace(project, "规划".into(), Checkout::Project)?;
    let first = new_named_session(&mut store, project, 0, "会话 A")?;
    let second = new_named_session(&mut store, project, 0, "会话 B")?;
    store.select_session(&first)?;
    store.create_workspace(project, "实现".into(), Checkout::Project)?;
    let third = new_named_session(&mut store, project, 1, "会话 C")?;
    assert_eq!(store.library.workspace().unwrap().sessions.len(), 1);
    assert_eq!(
        store.library.directory().unwrap().canonicalize()?,
        folder.canonicalize()?
    );
    drop(store);

    let mut backend = Backend::new(Store::open(data.clone())?);
    let (view, error) = backend.execute(Command::Refresh);
    assert!(error.is_none() && !view.is_git);
    assert_eq!(view.library.workspace().unwrap().name, "实现");
    assert_eq!(view.library.session().unwrap().slug, third);
    let (view, error) = backend.execute(Command::SelectWorkspace(project, 0));
    assert!(error.is_none());
    assert_eq!(view.library.workspace().unwrap().sessions.len(), 2);
    assert_eq!(view.library.session().unwrap().slug, first);
    let (view, error) = backend.execute(Command::SelectSession(second.clone()));
    assert!(error.is_none());
    assert_eq!(view.library.session().unwrap().slug, second);
    let (view, error) = backend.execute(Command::Archive(second.clone(), true));
    assert!(error.is_none());
    assert_eq!(view.library.session().unwrap().slug, first);
    let (view, error) = backend.execute(Command::Archive(second.clone(), false));
    assert!(error.is_none());
    assert_eq!(view.library.session().unwrap().slug, second);
    assert!(!folder.join(".git").exists());
    Ok(())
}

#[test]
fn workspace_edits_preserve_identity_and_deletion_keeps_selection_valid() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let folder = temp.path().join("project");
    let data = temp.path().join("data");
    fs::create_dir(&folder)?;
    fs::write(folder.join("keep.txt"), "keep")?;
    let mut store = Store::open(data.clone())?;
    store.add_with_name(&folder, None)?;
    let p = store.library.selected.unwrap();
    for name in ["一", "二", "三"] {
        store.create_workspace(p, name.into(), Checkout::Project)?;
    }
    let first = store.library.projects[p].workspaces[0].id.clone();
    let middle = store.library.projects[p].workspaces[1].id.clone();
    let last = store.library.projects[p].workspaces[2].id.clone();
    let session = new_named_session(&mut store, p, 1, "有记录的会话")?;
    store.select_workspace(p, 2)?;
    assert!(
        store
            .edit_workspace(&middle, "三".into(), Checkout::Project)
            .is_err()
    );
    store.edit_workspace(&middle, " 修改后的名称 ".into(), Checkout::Project)?;
    assert_eq!(store.library.workspace().unwrap().id, last);
    store.delete_workspace(&first)?;
    assert_eq!(store.library.projects[p].selected, Some(1));
    assert_eq!(store.library.workspace().unwrap().id, last);
    drop(store);

    let mut store = Store::open(data)?;
    assert_eq!(store.library.workspace().unwrap().id, last);
    store.delete_workspace(&last)?;
    assert_eq!(store.library.workspace().unwrap().id, middle);
    assert_eq!(store.library.workspace().unwrap().name, "修改后的名称");
    assert_eq!(store.library.session().unwrap().slug, session);
    assert!(store.delete_workspace("scratch").is_err());
    store.delete_workspace(&middle)?;
    assert_eq!(store.library.selected, Some(p));
    assert!(store.library.workspace().is_none());
    assert!(store.library.sessions().all(|task| task.slug != session));
    assert_eq!(fs::read_to_string(folder.join("keep.txt"))?, "keep");
    Ok(())
}

#[test]
fn delete_project_removes_workspaces_and_reselects_preserving_files() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let first_dir = temp.path().join("proj-a");
    let second_dir = temp.path().join("proj-b");
    let third_dir = temp.path().join("proj-c");
    for dir in [&first_dir, &second_dir, &third_dir] {
        fs::create_dir(dir)?;
        fs::write(dir.join("keep.txt"), "keep")?;
    }

    let mut store = Store::open(data.clone())?;
    assert!(store.delete_project(0).is_err());

    store.add_with_name(&first_dir, Some("项目A".into()))?;
    let p1 = store.library.selected.unwrap();
    store.create_workspace(p1, "默认".into(), Checkout::Project)?;
    let s1 = new_named_session(&mut store, p1, 0, "A 的会话")?;

    store.add_with_name(&second_dir, Some("项目B".into()))?;
    let p2 = store.library.selected.unwrap();
    store.create_workspace(p2, "开发".into(), Checkout::Project)?;

    store.add_with_name(&third_dir, Some("项目C".into()))?;
    assert_eq!(store.library.selected, Some(3));

    // Delete unselected project A (index 1): selected shifts from 3 -> 2 (still 项目C)
    store.delete_project(1)?;
    assert_eq!(store.library.selected, Some(2));
    assert_eq!(store.library.project().unwrap().name(), "项目C");
    assert!(store.library.sessions().all(|t| t.slug != s1));
    assert_eq!(fs::read_to_string(first_dir.join("keep.txt"))?, "keep");

    // Delete selected last project C (index 2): selects previous real project B (index 1)
    let mut backend = Backend::new(store);
    let (view, err) = backend.execute(Command::DeleteProject(2));
    assert!(err.is_none());
    assert_eq!(view.notice, "Project deleted");
    assert_eq!(view.library.selected, Some(1));
    assert_eq!(view.library.project().unwrap().name(), "项目B");
    assert_eq!(fs::read_to_string(third_dir.join("keep.txt"))?, "keep");

    // Delete final real project B (index 1): falls back cleanly to scratch (index 0)
    let (view, err) = backend.execute(Command::DeleteProject(1));
    assert!(err.is_none());
    assert_eq!(view.library.selected, Some(0));
    assert!(view.library.project().unwrap().scratch);
    assert_eq!(fs::read_to_string(second_dir.join("keep.txt"))?, "keep");
    drop(backend);

    // Persisted cleanly across reopen
    let reopened = Store::open(data)?;
    assert_eq!(reopened.library.projects.len(), 1);
    assert!(reopened.library.projects[0].scratch);
    assert_eq!(reopened.library.selected, Some(0));
    Ok(())
}

#[test]
fn git_project_supports_workspace_worktree_bindings() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("demo-repo");
    fs::create_dir(&repo)?;
    git_cmd(&repo, &["init", "-b", "main"])?;
    fs::write(repo.join("README.md"), "hello\n")?;
    git_cmd(&repo, &["add", "."])?;
    git_cmd(
        &repo,
        &[
            "-c",
            "user.name=Smoke",
            "-c",
            "user.email=yi@example.invalid",
            "commit",
            "-m",
            "init",
        ],
    )?;
    let linked = temp.path().join("已有 工作树");
    git::worktree(&repo, &linked, "yi/existing")?;
    let worktrees = git::worktrees(&repo)?;
    assert!(
        worktrees
            .iter()
            .any(|w| w.dir == linked.canonicalize().unwrap() && w.branch == "yi/existing")
    );
    let mut store = Store::open(temp.path().join("data"))?;
    store.add_with_name(&repo, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "主目录".into(), Checkout::Project)?;
    assert_eq!(
        store.library.directory().unwrap().canonicalize()?,
        repo.canonicalize()?
    );
    assert!(
        store
            .create_workspace(
                p,
                "无关目录".into(),
                Checkout::ExistingWorktree(temp.path().to_owned())
            )
            .is_err()
    );
    store.create_workspace(
        p,
        "已有目录".into(),
        Checkout::ExistingWorktree(linked.clone()),
    )?;
    assert_eq!(
        store.library.directory().unwrap().canonicalize()?,
        linked.canonicalize()?
    );
    store.create_workspace(p, "新目录".into(), Checkout::NewWorktree)?;
    let workspace = store.library.workspace().unwrap();
    let worktree = store.library.directory().unwrap().to_owned();
    assert_eq!(
        git::branch(&worktree)?,
        format!("yi/{}", &workspace.id[..12])
    );
    fs::write(worktree.join("workspace.txt"), "worktree change\n")?;
    let a = new_named_session(&mut store, p, 2, "开发")?;
    let _ = new_named_session(&mut store, p, 2, "审查")?;
    let mut backend = Backend::new(store);
    let (initial, err) = backend.execute(Command::Refresh);
    assert!(err.is_none() && initial.workspace_error.is_none());
    assert!(initial.is_git && initial.files.is_empty());
    assert_eq!(initial.work_dir, Some(worktree.canonicalize()?));
    let (before, err) = backend.execute(Command::RefreshGit);
    assert!(err.is_none() && before.git_error.is_empty());
    let (after, err) = backend.execute(Command::SelectSession(a));
    assert!(err.is_none() && after.git_error.is_empty());
    assert_eq!(before.work_dir, after.work_dir);
    assert_eq!(before.files, after.files);
    let dir = after.work_dir.unwrap();
    assert_eq!(
        crate::acp::resolve_cwd(after.library.session().unwrap(), &dir)?.1,
        worktree.canonicalize()?
    );
    let ws_id = after.library.workspace().unwrap().id.clone();
    let checkout = after.library.workspace().unwrap().checkout();
    let (_, err) = backend.execute(Command::EditWorkspace(
        ws_id.clone(),
        "新名称".into(),
        Checkout::Project,
    ));
    assert!(err.is_some());
    let (renamed, err) = backend.execute(Command::EditWorkspace(
        ws_id.clone(),
        "新名称".into(),
        checkout,
    ));
    assert!(err.is_none());
    assert_eq!(renamed.library.workspace().unwrap().name, "新名称");
    assert_eq!(renamed.files, after.files);
    let change = after
        .files
        .iter()
        .find(|f| f.path == "workspace.txt")
        .unwrap()
        .clone();
    let (_, err) = backend.execute(Command::Stage(ws_id.clone(), change.clone()));
    assert!(err.is_none());
    let (review, err) = backend.execute(Command::Review(ws_id.clone()));
    assert!(err.is_none() && review.review.is_some());
    let (_, err) = backend.execute(Command::SelectWorkspace(p, 0));
    assert!(err.is_none());
    let (_, err) = backend.execute(Command::Stage(ws_id.clone(), change));
    assert!(err.is_some());
    let primary = backend.store.library.workspace().unwrap().id.clone();
    let (rebound, err) = backend.execute(Command::EditWorkspace(
        primary.clone(),
        "绑定现有工作树".into(),
        Checkout::ExistingWorktree(linked.clone()),
    ));
    assert!(err.is_none());
    assert_eq!(rebound.library.workspace().unwrap().id, primary);
    assert_eq!(rebound.work_dir, Some(linked.canonicalize()?));
    let (deleted, err) = backend.execute(Command::DeleteWorkspace(ws_id));
    assert!(err.is_none());
    assert_eq!(deleted.library.workspace().unwrap().id, primary);
    assert!(deleted.library.sessions().next().is_none());
    assert_eq!(
        fs::read_to_string(worktree.join("workspace.txt"))?,
        "worktree change\n"
    );
    let retained = worktree.canonicalize()?;
    assert!(
        git::worktrees(&repo)?
            .iter()
            .any(|tree| tree.dir == retained)
    );
    Ok(())
}

#[test]
fn drafts_are_kept_in_tabs_until_exit_and_never_persisted() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().to_owned();
    let existing;
    {
        let mut store = Store::open(root.clone())?;
        existing = new_named_session(&mut store, 0, 0, "已有会话")?;
        store.new_session(0, 0, Agent::AntigravityChat)?;
        let draft = store.library.session().unwrap().slug.clone();
        store.configure_session(&draft, Agent::CodexChat)?;
        assert_eq!(store.library.session().unwrap().agent, Agent::CodexChat);
        store.save_acp(
            &draft,
            crate::acp::SavedSession {
                id: "thread-unused".into(),
                cwd: store.library.directory().unwrap().canonicalize()?,
            },
        )?;
        store.select_session(&existing)?;
        assert_eq!(store.library.workspace().unwrap().sessions.len(), 2);
        store.new_session(0, 0, Agent::AntigravityChat)?;
        assert_eq!(store.library.session().unwrap().slug, draft);

        // Closing a draft discards it completely so reopening '+' starts with fresh default config.
        store.close_session(&draft)?;
        assert_eq!(store.library.workspace().unwrap().sessions.len(), 1);
        store.new_session(0, 0, Agent::AntigravityChat)?;
        let fresh = store.library.session().unwrap();
        assert_ne!(fresh.slug, draft);
        assert_eq!(fresh.agent, Agent::AntigravityChat);
        assert_eq!(fresh.bot_id, None);
        assert_eq!(fresh.name, "New chat");
    }
    let reopened = Store::open(root)?;
    assert_eq!(reopened.library.workspace().unwrap().sessions.len(), 1);
    assert_eq!(reopened.library.session().unwrap().slug, existing);
    Ok(())
}

#[test]
fn side_chats_keep_their_location_across_selection_archive_and_restart() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().to_owned();
    let mut store = Store::open(root.clone())?;
    let main = new_named_session(&mut store, 0, 0, "主对话")?;
    for (slug, launch) in [
        ("background", SessionLaunch::Background),
        (
            "helper",
            SessionLaunch::Helper {
                parent: main.clone(),
                allow_delegation: false,
                side_chat: true,
            },
        ),
        ("active", SessionLaunch::CliActive),
    ] {
        store.create_session(
            "scratch",
            slug.into(),
            slug.into(),
            Agent::CodexChat,
            launch,
        )?;
        let tabs: Vec<_> = store.library.workspace().unwrap().open_tabs().collect();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].slug, main);
    }
    assert_eq!(store.library.session().unwrap().slug, main);
    store.archive("active", true)?;
    assert_eq!(store.library.session().unwrap().slug, main);
    store.archive("active", false)?;
    assert_eq!(store.library.session().unwrap().slug, main);
    drop(store);
    let mut store = Store::open(root)?;
    assert_eq!(store.library.session().unwrap().slug, main);
    store.select_session("helper")?;
    assert_eq!(store.library.session().unwrap().slug, main);
    store.close_session("helper")?;
    assert_eq!(store.library.session().unwrap().slug, main);
    store.close_session(&main)?;
    assert!(store.library.session().is_none());
    assert_eq!(store.library.workspace().unwrap().open_tabs().count(), 0);
    assert_eq!(store.library.sessions().filter(|s| s.side_chat).count(), 3);
    Ok(())
}

#[test]
fn regular_launch_and_promote_keep_sessions_in_workspace_tabs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let proj_dir = temp.path().join("new-proj");
    fs::create_dir(&proj_dir)?;

    let mut store = Store::open(data)?;
    let origin = new_named_session(&mut store, 0, 0, "发起会话")?;
    store.add_with_name(&proj_dir, Some("新项目".into()))?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "新工作区".into(), Checkout::Project)?;
    let new_ws = store.library.workspace().unwrap().id.clone();
    // Switch back to scratch so creating a Regular background session in new_ws shouldn't steal focus
    store.select_workspace(0, 0)?;

    store.create_session(
        &new_ws,
        "standalone-1".into(),
        "独立任务".into(),
        Agent::CodexChat,
        SessionLaunch::Regular { activate: false },
    )?;
    // Active workspace stays on scratch
    assert_eq!(store.library.workspace().unwrap().id, "scratch");
    // New workspace automatically has the regular session as an open & selected tab
    let target_ws = store.library.workspace_by_id(&new_ws).unwrap();
    let tabs: Vec<_> = target_ws.open_tabs().collect();
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].slug, "standalone-1");
    assert!(!tabs[0].side_chat);
    assert!(tabs[0].helper_for.is_none());
    assert_eq!(target_ws.session().unwrap().slug, "standalone-1");

    // Promote an existing side_chat helper into a regular workspace tab
    store.create_session(
        &new_ws,
        "legacy-helper".into(),
        "误建的协作会话".into(),
        Agent::CodexChat,
        SessionLaunch::Helper {
            parent: origin,
            allow_delegation: false,
            side_chat: true,
        },
    )?;
    assert_eq!(
        store
            .library
            .workspace_by_id(&new_ws)
            .unwrap()
            .open_tabs()
            .count(),
        1
    );
    store.promote_side_chat("legacy-helper")?;
    let target_ws = store.library.workspace_by_id(&new_ws).unwrap();
    assert_eq!(target_ws.open_tabs().count(), 2);
    let promoted = target_ws
        .sessions
        .iter()
        .find(|s| s.slug == "legacy-helper")
        .unwrap();
    assert!(!promoted.side_chat);
    assert!(promoted.helper_for.is_none());
    assert_eq!(target_ws.session().unwrap().slug, "legacy-helper");

    // Side chats stay in the right collaboration panel and never steal main workspace selection.
    store.create_session(
        &new_ws,
        "only-side".into(),
        "旧协作".into(),
        Agent::CodexChat,
        SessionLaunch::Background,
    )?;
    store.select_session("only-side")?;
    assert_eq!(store.library.session().unwrap().slug, "legacy-helper");
    store.select_workspace(0, 0)?;
    store.create_session(
        &new_ws,
        "standalone-2".into(),
        "新独立会话".into(),
        Agent::AntigravityChat,
        SessionLaunch::Regular { activate: false },
    )?;
    assert_eq!(store.library.workspace().unwrap().id, "scratch");
    let target_ws = store.library.workspace_by_id(&new_ws).unwrap();
    assert_eq!(target_ws.session().unwrap().slug, "standalone-2");
    Ok(())
}

#[test]
fn mixed_archive_rolls_back_partial_results_and_retries() -> Result<()> {
    use crate::store::HelperResult;
    let temp = tempfile::tempdir()?;
    let root = temp.path().to_owned();
    let mut store = Store::open(root.clone())?;
    let parent = new_named_session(&mut store, 0, 0, "发起会话")?;
    let mut results = Vec::new();
    for slug in ["first", "second"] {
        store.create_session(
            "scratch",
            slug.into(),
            slug.into(),
            Agent::CodexChat,
            SessionLaunch::Helper {
                parent: parent.clone(),
                allow_delegation: false,
                side_chat: true,
            },
        )?;
        results.push(HelperResult {
            slug: slug.into(),
            messages: vec![serde_json::json!({"role":"assistant", "text":slug})],
            replies: Default::default(),
        });
    }
    let targets = ["first".into(), "second".into(), parent.clone()];
    let blocker = root.join("library/helper-results/second.json");
    fs::create_dir_all(&blocker)?;
    assert!(store.archive_sessions(&targets, true, &results).is_err());
    assert!(!root.join("library/helper-results/first.json").exists());
    assert!(store.library.sessions().all(|s| !s.archived));
    fs::remove_dir(blocker)?;
    drop(store);
    let mut store = Store::open(root.clone())?;
    assert!(store.library.sessions().all(|s| !s.archived));
    assert_eq!(store.archive_sessions(&targets, true, &results)?, 3);
    drop(store);
    let store = Store::open(root)?;
    for slug in ["first", "second"] {
        let (_, _, task) = store.library.session_workspace(slug).unwrap();
        assert!(task.archived);
        assert_eq!(task.helper_for.as_deref(), Some(parent.as_str()));
        assert_eq!(
            HelperResult::load(temp.path(), slug)?.messages[0]["text"],
            slug
        );
    }
    assert!(store.library.session_workspace(&parent).unwrap().2.archived);
    Ok(())
}

#[test]
fn closing_tabs_preserves_sessions_and_restores_the_nearest_open_tab() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().to_owned();
    let mut store = Store::open(root.clone())?;
    let first = new_named_session(&mut store, 0, 0, "甲")?;
    let middle = new_named_session(&mut store, 0, 0, "乙")?;
    let last = new_named_session(&mut store, 0, 0, "丙")?;
    store.select_session(&middle)?;
    store.close_session(&first)?;
    assert_eq!(store.library.session().unwrap().slug, middle);
    store.close_session(&middle)?;
    assert_eq!(store.library.session().unwrap().slug, last);
    store.close_session(&last)?;
    assert!(store.library.session().is_none());
    let saved = crate::acp::SavedSession {
        id: "closed-session".into(),
        cwd: store.library.directory().unwrap().canonicalize()?,
    };
    store.save_acp(&middle, saved.clone())?;
    drop(store);

    let mut store = Store::open(root)?;
    assert!(store.library.session().is_none());
    assert_eq!(store.library.workspace().unwrap().sessions.len(), 3);
    assert_eq!(store.library.workspace().unwrap().open_tabs().count(), 0);
    store.select_session(&middle)?;
    assert_eq!(store.library.session().unwrap().acp.as_ref(), Some(&saved));
    assert_eq!(store.library.workspace().unwrap().open_tabs().count(), 1);
    Ok(())
}

#[test]
fn removing_conversations_preserves_the_workspace_directory() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().to_owned();
    let folder = root.join("project");
    fs::create_dir(&folder)?;
    let mut store = Store::open(root.join("data"))?;
    store.add_with_name(&folder, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "临时工作区".into(), Checkout::Project)?;
    let slug = new_named_session(&mut store, p, 0, "临时会话")?;
    store.delete_session(&slug)?;
    drop(store);
    let reopened = Store::open(root.join("data"))?;
    assert!(reopened.library.session().is_none());
    assert_eq!(
        reopened.library.directory().unwrap().canonicalize()?,
        folder.canonicalize()?
    );
    Ok(())
}

#[test]
fn terminal_renders_split_vt_messages_after_resize() -> Result<()> {
    use crate::terminal::{Emulator, TerminalTheme};
    let theme = TerminalTheme {
        dark: true,
        foreground: 0xe6e7ee,
        background: 0x171a22,
        cursor: 0x78c8b7,
    };
    let mut emu = Emulator::new(25, 5, theme)?;
    emu.feed("启动\r\n".as_bytes());
    emu.resize(30, 6)?;
    let bytes = "\x1b[38;2;255;0;0m中文\x1b[0m\x1b[48;2;16;22;27mX\x1b[0m";
    for chunk in bytes.as_bytes().chunks(3) {
        emu.feed(chunk);
    }
    let frame = emu.screen()?;
    assert_eq!(frame.lines.len(), 6);
    assert!(frame.text.contains("启动\n中文"), "{}", frame.text);
    assert!(
        frame
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.fg == 0xff0000
                && span.bg.is_none()
                && span.text == "中文"
                && span.width == 4)
    );
    assert!(
        frame
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text == "X" && span.bg == Some(0x10161b))
    );
    Ok(())
}

#[test]
fn terminal_recolors_existing_output_when_theme_changes() -> Result<()> {
    use crate::terminal::{Emulator, TerminalTheme};
    let light = TerminalTheme {
        dark: false,
        foreground: 0x24242b,
        background: 0xf5f7fb,
        cursor: 0x216c62,
    };
    let dark = TerminalTheme {
        dark: true,
        foreground: 0xe6e7ee,
        background: 0x171a22,
        cursor: 0x78c8b7,
    };
    let mut emu = Emulator::new(25, 5, light)?;
    emu.feed(b"plain\x1b[32mANSI\x1b[38;2;12;34;56;48;2;78;90;12mRGB\x1b[0m");
    let before = emu.screen()?;
    emu.set_theme(dark)?;
    let after = emu.screen()?;

    assert_eq!(before.text, after.text);
    assert_eq!(before.background, light.background);
    assert_eq!(after.background, dark.background);
    assert_eq!(before.lines[0].spans[0].fg, light.foreground);
    assert_eq!(after.lines[0].spans[0].fg, dark.foreground);
    assert_eq!(after.lines[0].spans[0].bg, None);
    assert_ne!(before.lines[0].spans[1].fg, after.lines[0].spans[1].fg);
    assert_eq!(before.lines[0].spans[2].fg, 0x0c2238);
    assert_eq!(after.lines[0].spans[2].fg, 0x0c2238);
    assert_eq!(after.lines[0].spans[2].bg, Some(0x4e5a0c));
    assert_eq!(before.lines[0].spans[3].bg, Some(light.cursor));
    assert_eq!(after.lines[0].spans[3].bg, Some(dark.cursor));
    Ok(())
}

#[test]
fn closing_active_tab_skips_unread_sessions_and_preserves_workspace_last_session() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project_dir = temp.path().join("demo");
    fs::create_dir(&project_dir)?;
    let mut store = Store::open(temp.path().join("data"))?;
    store.add_with_name(&project_dir, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "界面优化".into(), Checkout::Project)?;
    let read_a = new_named_session(&mut store, p, 0, "会话间通信")?;
    let unread_b = new_named_session(&mut store, p, 0, "侧栏交互")?;
    let read_c = new_named_session(&mut store, p, 0, "文件预览")?;

    store.select_session(&read_a)?;
    let unread = std::collections::HashSet::from([unread_b.clone()]);
    store.close_session_avoid(&read_a, &unread)?;
    // Must skip unread_b and pick read_c instead of accidentally viewing unread_b.
    assert_eq!(store.library.session().unwrap().slug, read_c);

    // When only unread tabs remain, closing the active tab must leave selection empty rather than auto-opening unread_b.
    store.close_session_avoid(&read_c, &unread)?;
    assert!(store.library.session().is_none());

    // Selecting another workspace and returning restores the last active session.
    store.select_session(&unread_b)?;
    store.create_workspace(p, "会话恢复".into(), Checkout::Project)?;
    let other_ws = new_named_session(&mut store, p, 1, "首屏性能")?;
    assert_eq!(store.library.session().unwrap().slug, other_ws);
    store.select_workspace(p, 0)?;
    assert_eq!(store.library.session().unwrap().slug, unread_b);
    Ok(())
}

#[test]
fn batch_closing_tabs_supports_close_others_and_close_all() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project_dir = temp.path().join("demo");
    fs::create_dir(&project_dir)?;
    let mut store = Store::open(temp.path().join("data"))?;
    store.add_with_name(&project_dir, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "批量关闭".into(), Checkout::Project)?;
    let a = new_named_session(&mut store, p, 0, "会话 A")?;
    let b = new_named_session(&mut store, p, 0, "会话 B")?;
    let c = new_named_session(&mut store, p, 0, "会话 C")?;

    // Close others keeping B while C is currently active -> B remains open and becomes selected.
    store.select_session(&c)?;
    store.close_sessions_avoid(&[a.clone(), c.clone()], &std::collections::HashSet::new())?;
    let open: Vec<&str> = store
        .library
        .workspace()
        .unwrap()
        .sessions
        .iter()
        .filter(|s| s.is_open())
        .map(|s| s.slug.as_str())
        .collect();
    assert_eq!(open, vec![b.as_str()]);
    assert_eq!(store.library.session().unwrap().slug, b);

    // Close all -> no open tabs, selection becomes None, but all sessions stay persisted.
    store.close_sessions_avoid(&[b], &std::collections::HashSet::new())?;
    assert!(store.library.session().is_none());
    assert_eq!(store.library.workspace().unwrap().sessions.len(), 3);
    Ok(())
}

#[test]
fn git_change_stats_reports_staged_working_and_untracked_line_counts() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir(&repo)?;
    git_cmd(&repo, &["init", "-b", "main"])?;
    fs::write(repo.join("a.rs"), "line1\nline2\n")?;
    git_cmd(&repo, &["add", "--", "."])?;
    git_cmd(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "init",
        ],
    )?;
    fs::write(repo.join("a.rs"), "line1\nchanged\nadded\n")?;
    git_cmd(&repo, &["add", "a.rs"])?;
    fs::write(repo.join("a.rs"), "line1\nchanged\nadded\nworking\n")?;
    fs::write(repo.join("new.md"), "# title\nbody\n")?;

    let files = git::changes(&repo)?;
    let stats = git::change_stats(&repo, &files);
    let staged = files.iter().find(|f| f.area == git::Area::Staged).unwrap();
    let working = files.iter().find(|f| f.area == git::Area::Working).unwrap();
    let untracked = files
        .iter()
        .find(|f| f.area == git::Area::Untracked)
        .unwrap();
    assert_eq!(stats.get(staged), Some(&(2, 1)));
    assert_eq!(stats.get(working), Some(&(1, 0)));
    assert_eq!(stats.get(untracked), Some(&(2, 0)));
    Ok(())
}

#[test]
fn git_bulk_stage_discard_branch_and_history_work() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir(&repo)?;
    git_cmd(&repo, &["init", "-b", "main"])?;
    fs::write(repo.join("a.txt"), "hello\n")?;
    git_cmd(&repo, &["add", "--", "."])?;
    git_cmd(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "initial commit",
        ],
    )?;

    // Bulk stage & unstage
    fs::write(repo.join("a.txt"), "changed\n")?;
    fs::write(repo.join("extra.txt"), "temp\n")?;
    git::stage_all(&repo)?;
    assert!(
        git::changes(&repo)?
            .iter()
            .all(|c| c.area == git::Area::Staged)
    );
    git::unstage_all(&repo)?;
    assert!(
        git::changes(&repo)?
            .iter()
            .all(|c| c.area != git::Area::Staged)
    );

    // Discard working and untracked changes
    let files = git::changes(&repo)?;
    let working = files
        .iter()
        .find(|c| c.path == "a.txt" && c.area == git::Area::Working)
        .unwrap()
        .clone();
    let untracked = files
        .iter()
        .find(|c| c.path == "extra.txt" && c.area == git::Area::Untracked)
        .unwrap()
        .clone();
    git::discard(&repo, &working)?;
    git::discard(&repo, &untracked)?;
    assert!(git::changes(&repo)?.is_empty());
    assert!(!repo.join("extra.txt").exists());
    assert_eq!(fs::read_to_string(repo.join("a.txt"))?.trim(), "hello");

    // Branch creation, listing & switching + commit history
    git::checkout_branch(&repo, "feature/test", true)?;
    assert_eq!(git::branch(&repo)?, "feature/test");
    let branches = git::branches(&repo)?;
    assert!(branches.contains(&"main".to_owned()));
    assert!(branches.contains(&"feature/test".to_owned()));
    git::checkout_branch(&repo, "main", false)?;
    assert_eq!(git::branch(&repo)?, "main");
    let commits = git::recent_commits(&repo, 5)?;
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].subject, "initial commit");

    // Selective batch stage, unstage, and discard
    fs::write(repo.join("a.txt"), "v2\n")?;
    fs::write(repo.join("b.txt"), "new-b\n")?;
    fs::write(repo.join("c.txt"), "new-c\n")?;
    git::stage_files(&repo, &["a.txt".into(), "b.txt".into()])?;
    let after_stage = git::changes(&repo)?;
    assert!(
        after_stage
            .iter()
            .any(|c| c.path == "a.txt" && c.area == git::Area::Staged)
    );
    assert!(
        after_stage
            .iter()
            .any(|c| c.path == "b.txt" && c.area == git::Area::Staged)
    );
    assert!(
        after_stage
            .iter()
            .any(|c| c.path == "c.txt" && c.area == git::Area::Untracked)
    );
    git::unstage_files(&repo, &["a.txt".into(), "b.txt".into()])?;
    let after_unstage = git::changes(&repo)?;
    assert!(after_unstage.iter().all(|c| c.area != git::Area::Staged));
    let to_discard: Vec<_> = after_unstage
        .into_iter()
        .filter(|c| c.path == "a.txt" || c.path == "b.txt")
        .collect();
    git::discard_files(&repo, &to_discard)?;
    let remaining = git::changes(&repo)?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].path, "c.txt");

    // Commit context prefers staged changes when present, otherwise working/untracked changes.
    let ctx_working = git::commit_context(&repo)?;
    assert_eq!(ctx_working.scope_label, "Working tree changes");
    assert!(ctx_working.status.contains("c.txt"));
    assert!(ctx_working.diff.contains("new-c"));
    assert_eq!(
        ctx_working.recent_subjects,
        vec!["initial commit".to_owned()]
    );

    git::stage_files(&repo, &["c.txt".into()])?;
    let ctx_staged = git::commit_context(&repo)?;
    assert_eq!(ctx_staged.scope_label, "Staged changes");
    assert!(ctx_staged.diff.contains("new-c"));
    Ok(())
}

#[test]
fn renames_sessions_and_persists_name() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let project = temp.path().join("proj");
    fs::create_dir(&project)?;
    let mut store = Store::open(data.clone())?;
    store.add_with_name(&project, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "默认".into(), Checkout::Project)?;
    let slug = new_named_session(&mut store, p, 0, "旧标题")?;
    assert!(store.rename_session(&slug, "   ".into()).is_err());
    store.rename_session(&slug, "  重构讨论  ".into())?;
    assert_eq!(store.library.session().unwrap().name, "重构讨论");
    drop(store);
    let reloaded = Store::open(data)?;
    assert_eq!(reloaded.library.session().unwrap().name, "重构讨论");
    Ok(())
}

#[test]
fn git_sync_status_tracks_ahead_behind_and_fetch() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let remote = temp.path().join("remote.git");
    let local = temp.path().join("local");
    let peer = temp.path().join("peer");
    fs::create_dir(&remote)?;
    fs::create_dir(&local)?;
    git_cmd(&remote, &["init", "--bare", "-b", "main"])?;
    git_cmd(&local, &["init", "-b", "main"])?;
    git_cmd(&local, &["config", "user.name", "Test"])?;
    git_cmd(&local, &["config", "user.email", "test@example.invalid"])?;
    fs::write(local.join("a.txt"), "v1\n")?;
    git_cmd(&local, &["add", "."])?;
    git_cmd(&local, &["commit", "-m", "initial"])?;

    // No upstream yet.
    assert_eq!(git::sync_status(&local), git::SyncStatus::default());

    let remote_str = remote.to_str().unwrap();
    git_cmd(&local, &["remote", "add", "origin", remote_str])?;
    git_cmd(&local, &["push", "-u", "origin", "main"])?;
    let synced = git::sync_status(&local);
    assert_eq!(synced.upstream.as_deref(), Some("origin/main"));
    assert_eq!((synced.ahead, synced.behind), (0, 0));

    // Create 2 local commits -> ahead = 2, behind = 0.
    fs::write(local.join("a.txt"), "v2\n")?;
    git_cmd(&local, &["commit", "-am", "local 1"])?;
    fs::write(local.join("a.txt"), "v3\n")?;
    git_cmd(&local, &["commit", "-am", "local 2"])?;
    let ahead_status = git::sync_status(&local);
    assert_eq!((ahead_status.ahead, ahead_status.behind), (2, 0));

    // Push -> ahead = 0, behind = 0.
    git::push(&local)?;
    let after_push = git::sync_status(&local);
    assert_eq!((after_push.ahead, after_push.behind), (0, 0));

    // Push 1 commit from a peer clone -> fetch updates behind = 1, pull resets to 0.
    git_cmd(temp.path(), &["clone", remote_str, peer.to_str().unwrap()])?;
    git_cmd(&peer, &["config", "user.name", "Peer"])?;
    git_cmd(&peer, &["config", "user.email", "peer@example.invalid"])?;
    fs::write(peer.join("b.txt"), "from peer\n")?;
    git_cmd(&peer, &["add", "."])?;
    git_cmd(&peer, &["commit", "-m", "peer commit"])?;
    git_cmd(&peer, &["push"])?;

    git::fetch(&local)?;
    let behind_status = git::sync_status(&local);
    assert_eq!((behind_status.ahead, behind_status.behind), (0, 1));

    git::pull(&local)?;
    let final_status = git::sync_status(&local);
    assert_eq!((final_status.ahead, final_status.behind), (0, 0));

    // A new local branch without an upstream still counts commits not pushed to any remote.
    git::checkout_branch(&local, "feature/untracked-upstream", true)?;
    fs::write(local.join("c.txt"), "feature\n")?;
    git_cmd(&local, &["add", "."])?;
    git_cmd(&local, &["commit", "-m", "feature commit"])?;
    let branch_status = git::sync_status(&local);
    assert_eq!(branch_status.upstream, None);
    assert_eq!((branch_status.ahead, branch_status.behind), (1, 0));
    Ok(())
}

#[test]
fn batch_archive_and_delete_sessions_preserve_open_selection() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let project = temp.path().join("proj");
    fs::create_dir(&project)?;
    let mut store = Store::open(data)?;
    store.add_with_name(&project, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "默认".into(), Checkout::Project)?;

    let s1 = new_named_session(&mut store, p, 0, "会话一")?;
    let s2 = new_named_session(&mut store, p, 0, "会话二")?;
    let s3 = new_named_session(&mut store, p, 0, "会话三")?;
    store.close_session(&s1)?;
    store.close_session(&s2)?;
    assert_eq!(
        store.library.session().map(|s| s.slug.as_str()),
        Some(s3.as_str())
    );

    let archived = store.archive_sessions(&[s1.clone(), s2.clone()], true, &[])?;
    assert_eq!(archived, 2);
    assert_eq!(
        store.library.session().map(|s| s.slug.as_str()),
        Some(s3.as_str())
    );
    let ws = store.library.workspace().unwrap();
    assert_eq!(ws.sessions.iter().filter(|s| s.archived).count(), 2);

    let deleted = store.delete_sessions(&[s1, s2])?;
    assert_eq!(deleted, 2);
    let ws = store.library.workspace().unwrap();
    assert_eq!(ws.sessions.len(), 1);
    assert_eq!(ws.sessions[0].slug, s3);
    assert_eq!(ws.session().map(|s| s.slug.as_str()), Some(s3.as_str()));
    Ok(())
}

#[test]
fn project_custom_name_and_rename_persist() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let project_a = temp.path().join("repo-alpha");
    let project_b = temp.path().join("repo-beta");
    fs::create_dir(&project_a)?;
    fs::create_dir(&project_b)?;

    let mut store = Store::open(data.clone())?;
    store.add_with_name(&project_a, Some("  核心服务  ".into()))?;
    let a_idx = store.library.selected.unwrap();
    assert_eq!(store.library.projects[a_idx].name(), "核心服务");

    // Re-adding without a name keeps the existing custom name.
    store.add_with_name(&project_a, None)?;
    assert_eq!(store.library.projects[a_idx].name(), "核心服务");

    // Adding with blank name falls back to the directory name.
    store.add_with_name(&project_b, Some("   ".into()))?;
    let b_idx = store.library.selected.unwrap();
    assert_eq!(store.library.projects[b_idx].name(), "repo-beta");

    // Rename validates input and rejects scratch project.
    assert!(store.rename_project(a_idx, "   ".into()).is_err());
    assert!(store.rename_project(a_idx, "a".repeat(81)).is_err());
    assert!(store.rename_project(0, "非法重命名".into()).is_err());

    store.rename_project(b_idx, "前端控制台".into())?;
    assert_eq!(store.library.projects[b_idx].name(), "前端控制台");

    drop(store);
    let reopened = Store::open(data)?;
    assert_eq!(reopened.library.projects[a_idx].name(), "核心服务");
    assert_eq!(reopened.library.projects[b_idx].name(), "前端控制台");
    Ok(())
}

#[test]
fn reorder_projects_workspaces_sessions_and_bots_persist() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let p1 = temp.path().join("proj-one");
    let p2 = temp.path().join("proj-two");
    let p3 = temp.path().join("proj-three");
    fs::create_dir(&p1)?;
    fs::create_dir(&p2)?;
    fs::create_dir(&p3)?;

    let mut store = Store::open(data.clone())?;
    store.add_with_name(&p1, None)?;
    store.add_with_name(&p2, None)?;
    store.add_with_name(&p3, None)?;
    // projects[0] is scratch; selected is 3 (proj-three)
    assert_eq!(store.library.selected, Some(3));
    assert!(store.reorder_project(0, 1).is_err());
    assert!(store.reorder_project(1, 0).is_err());

    // Move proj-three (3) to index 1 -> [scratch, proj-three, proj-one, proj-two]
    store.reorder_project(3, 1)?;
    assert_eq!(store.library.selected, Some(1));
    assert_eq!(store.library.projects[1].name(), "proj-three");
    assert_eq!(store.library.projects[2].name(), "proj-one");
    assert_eq!(store.library.projects[3].name(), "proj-two");

    // Move proj-three (1) to index 2 -> [scratch, proj-one, proj-three, proj-two]
    store.reorder_project(1, 2)?;
    assert_eq!(store.library.selected, Some(2));
    assert_eq!(store.library.projects[2].name(), "proj-three");

    // Create 3 workspaces in project 2 (proj-three)
    store.create_workspace(2, "ws-a".into(), Checkout::Project)?;
    store.create_workspace(2, "ws-b".into(), Checkout::Project)?;
    store.create_workspace(2, "ws-c".into(), Checkout::Project)?;
    assert_eq!(store.library.projects[2].selected, Some(2));

    // Move ws-c (2) to 0 -> [ws-c, ws-a, ws-b], selected remaps to 0
    store.reorder_workspace(2, 2, 0)?;
    assert_eq!(store.library.projects[2].selected, Some(0));
    let ws_names: Vec<&str> = store.library.projects[2]
        .workspaces
        .iter()
        .map(|w| w.name.as_str())
        .collect();
    assert_eq!(ws_names, vec!["ws-c", "ws-a", "ws-b"]);

    // Create 3 sessions in active workspace ws-c
    let ws_id = store.library.workspace().unwrap().id.clone();
    store.create_session(
        &ws_id,
        "s1".into(),
        "会话一".into(),
        Agent::CodexChat,
        SessionLaunch::Active,
    )?;
    store.create_session(
        &ws_id,
        "s2".into(),
        "会话二".into(),
        Agent::CodexChat,
        SessionLaunch::Active,
    )?;
    store.create_session(
        &ws_id,
        "s3".into(),
        "会话三".into(),
        Agent::CodexChat,
        SessionLaunch::Active,
    )?;
    assert_eq!(store.library.session().unwrap().slug, "s3");

    // Move s1 to s3 -> [s2, s3, s1], active remains s3
    store.reorder_session(&ws_id, "s1", "s3")?;
    assert_eq!(store.library.session().unwrap().slug, "s3");
    let tab_slugs: Vec<&str> = store
        .library
        .workspace()
        .unwrap()
        .open_tabs()
        .map(|s| s.slug.as_str())
        .collect();
    assert_eq!(tab_slugs, vec!["s2", "s3", "s1"]);

    // Bots reorder
    let b1 = uuid::Uuid::new_v4();
    let b2 = uuid::Uuid::new_v4();
    let b3 = uuid::Uuid::new_v4();
    for (id, name) in [(b1, "一号"), (b2, "二号"), (b3, "三号")] {
        store.save_global_bot(crate::store::Bot {
            id,
            name: name.into(),
            agent: Agent::CodexChat,
            prompt: "测试".into(),
            defaults: Default::default(),
            avatar: None,
        })?;
    }
    store.reorder_global_bot(b3, b1)?;
    let bot_ids: Vec<uuid::Uuid> = store.library.global_bots.iter().map(|b| b.id).collect();
    assert_eq!(bot_ids, vec![b3, b1, b2]);

    // Verify full persistence after reopen
    drop(store);
    let reopened = Store::open(data)?;
    assert_eq!(reopened.library.projects[1].name(), "proj-one");
    assert_eq!(reopened.library.projects[2].name(), "proj-three");
    assert_eq!(reopened.library.selected, Some(2));
    assert_eq!(reopened.library.projects[2].selected, Some(0));
    assert_eq!(reopened.library.session().unwrap().slug, "s3");
    let reopened_tabs: Vec<&str> = reopened
        .library
        .workspace()
        .unwrap()
        .open_tabs()
        .map(|s| s.slug.as_str())
        .collect();
    assert_eq!(reopened_tabs, vec!["s2", "s3", "s1"]);
    let reopened_bots: Vec<uuid::Uuid> =
        reopened.library.global_bots.iter().map(|b| b.id).collect();
    assert_eq!(reopened_bots, vec![b3, b1, b2]);
    Ok(())
}

#[test]
fn backend_lists_and_checks_out_remote_branch() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let remote = temp.path().join("remote.git");
    let local = temp.path().join("local");
    let peer = temp.path().join("peer");
    fs::create_dir(&remote)?;
    fs::create_dir(&local)?;

    git_cmd(&remote, &["init", "--bare", "-b", "main"])?;
    git_cmd(&local, &["init", "-b", "main"])?;
    git_cmd(&local, &["config", "user.name", "Test"])?;
    git_cmd(&local, &["config", "user.email", "test@example.invalid"])?;
    fs::write(local.join("app.txt"), "main\n")?;
    git_cmd(&local, &["add", "."])?;
    git_cmd(&local, &["commit", "-m", "initial"])?;

    let remote_str = remote.to_str().unwrap();
    git_cmd(&local, &["remote", "add", "origin", remote_str])?;
    git_cmd(&local, &["push", "-u", "origin", "main"])?;

    git_cmd(temp.path(), &["clone", remote_str, peer.to_str().unwrap()])?;
    git_cmd(&peer, &["config", "user.name", "Peer"])?;
    git_cmd(&peer, &["config", "user.email", "peer@example.invalid"])?;
    git_cmd(&peer, &["checkout", "-b", "fyjl-scene4.6"])?;
    fs::write(peer.join("app.txt"), "scene4.6\n")?;
    git_cmd(&peer, &["commit", "-am", "scene4.6"])?;
    git_cmd(&peer, &["push", "-u", "origin", "fyjl-scene4.6"])?;

    git::fetch(&local)?;
    git_cmd(&local, &["remote", "set-head", "origin", "-a"])?;

    let mut store = Store::open(data)?;
    store.add_with_name(&local, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "默认".into(), Checkout::Project)?;
    let wid = store.library.workspace().unwrap().id.clone();
    let mut backend = Backend::new(store);
    let (_, err) = backend.execute(Command::Refresh);
    assert!(err.is_none(), "{err:?}");
    let (view, err) = backend.execute(Command::RefreshGit);
    assert!(err.is_none(), "{err:?}");
    assert_eq!(view.branch, "main");
    assert_eq!(view.branches, vec!["main".to_owned()]);
    assert!(
        view.remote_branches
            .iter()
            .any(|b| b.full_name == "origin/fyjl-scene4.6")
    );
    assert!(
        view.remote_branches
            .iter()
            .all(|b| b.full_name != "origin/HEAD")
    );

    // Dirty conflict fails cleanly and preserves local change.
    fs::write(local.join("app.txt"), "local-dirty\n")?;
    let (view, err) = backend.execute(Command::CheckoutRemoteBranch(
        wid.clone(),
        "origin/fyjl-scene4.6".into(),
    ));
    let err = err.expect("conflict checkout should fail");
    assert!(
        err.contains("uncommitted local changes or conflicting files"),
        "{err}"
    );
    assert_eq!(view.branch, "main");
    assert_eq!(fs::read_to_string(local.join("app.txt"))?, "local-dirty\n");

    // Clean checkout succeeds and refreshes View branch/sync/branches.
    fs::write(local.join("app.txt"), "main\n")?;
    let (view, err) = backend.execute(Command::CheckoutRemoteBranch(
        wid,
        "origin/fyjl-scene4.6".into(),
    ));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(view.branch, "fyjl-scene4.6");
    assert!(view.branches.contains(&"fyjl-scene4.6".to_owned()));
    assert_eq!(view.sync.upstream.as_deref(), Some("origin/fyjl-scene4.6"));
    assert!(view.notice.contains("origin/fyjl-scene4.6"));
    Ok(())
}

#[test]
fn backend_cleans_merged_worktree_and_skips_dirty_or_primary() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let repo = temp.path().join("repo");
    fs::create_dir(&repo)?;

    git_cmd(&repo, &["init", "-b", "main"])?;
    git_cmd(&repo, &["config", "user.name", "Test"])?;
    git_cmd(&repo, &["config", "user.email", "test@example.invalid"])?;
    fs::write(repo.join("base.txt"), "v1\n")?;
    git_cmd(&repo, &["add", "."])?;
    git_cmd(&repo, &["commit", "-m", "initial"])?;

    let mut store = Store::open(data)?;
    store.add_with_name(&repo, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "主目录".into(), Checkout::Project)?;
    store.create_workspace(p, "特性树".into(), Checkout::NewWorktree)?;
    let primary_id = store.library.projects[p].workspaces[0].id.clone();
    let wt_id = store.library.projects[p].workspaces[1].id.clone();
    let wt_dir = store.library.projects[p].workspaces[1]
        .worktree
        .clone()
        .unwrap();
    let wt_branch = git::branch(&wt_dir)?;

    let mut backend = Backend::new(store);
    let _ = backend.execute(Command::Refresh);

    // Unmerged worktree must NOT be cleaned.
    let (view, err) = backend.execute(Command::CleanMergedWorkspace {
        id: wt_id.clone(),
        branch: wt_branch.clone(),
        base_branch: "main".into(),
    });
    assert!(err.is_none(), "{err:?}");
    assert!(view.library.workspace_index(&wt_id).is_some());
    assert!(wt_dir.is_dir());

    // Commit on worktree and merge into main.
    fs::write(wt_dir.join("feat.txt"), "hello\n")?;
    git_cmd(&wt_dir, &["add", "."])?;
    git_cmd(&wt_dir, &["commit", "-m", "feat commit"])?;
    git_cmd(&repo, &["merge", "--no-ff", &wt_branch, "-m", "merge feat"])?;

    // Dirty worktree must NOT be cleaned.
    fs::write(wt_dir.join("untracked.txt"), "draft\n")?;
    let (view, err) = backend.execute(Command::CleanMergedWorkspace {
        id: wt_id.clone(),
        branch: wt_branch.clone(),
        base_branch: "main".into(),
    });
    assert!(err.is_none(), "{err:?}");
    assert!(view.library.workspace_index(&wt_id).is_some());
    assert!(wt_dir.join("untracked.txt").is_file());

    // Clean worktree IS cleaned: workspace removed, managed worktree dir & branch removed.
    fs::remove_file(wt_dir.join("untracked.txt"))?;
    let (view, err) = backend.execute(Command::CleanMergedWorkspace {
        id: wt_id.clone(),
        branch: wt_branch.clone(),
        base_branch: "main".into(),
    });
    assert!(err.is_none(), "{err:?}");
    assert!(view.library.workspace_index(&wt_id).is_none());
    assert!(!wt_dir.exists());
    assert!(!git::branches(&repo)?.contains(&wt_branch));
    assert_eq!(
        view.library.workspace().map(|w| w.id.as_str()),
        Some(primary_id.as_str())
    );

    // Primary Checkout::Project workspace is never auto-cleaned even when on a merged branch.
    git_cmd(&repo, &["checkout", "-b", "feat/local"])?;
    fs::write(repo.join("local.txt"), "local\n")?;
    git_cmd(&repo, &["add", "."])?;
    git_cmd(&repo, &["commit", "-m", "local feat"])?;
    git_cmd(&repo, &["checkout", "main"])?;
    git_cmd(
        &repo,
        &["merge", "--no-ff", "feat/local", "-m", "merge local"],
    )?;
    git_cmd(&repo, &["checkout", "feat/local"])?;
    assert!(git::merged_branch_info(&repo).is_some());

    let (view, err) = backend.execute(Command::CleanMergedWorkspace {
        id: primary_id.clone(),
        branch: "feat/local".into(),
        base_branch: "main".into(),
    });
    assert!(err.is_none(), "{err:?}");
    assert!(view.library.workspace_index(&primary_id).is_some());
    Ok(())
}

#[test]
fn backend_undo_commit_restores_message_and_blocks_after_push() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let bare = temp.path().join("remote.git");
    let local = temp.path().join("local");
    fs::create_dir(&bare)?;
    fs::create_dir(&local)?;

    git_cmd(&bare, &["init", "--bare", "-b", "main"])?;
    git_cmd(&local, &["init", "-b", "main"])?;
    git_cmd(&local, &["config", "user.name", "Test"])?;
    git_cmd(&local, &["config", "user.email", "test@example.invalid"])?;
    git_cmd(&local, &["config", "commit.gpgsign", "false"])?;
    fs::write(local.join("app.txt"), "v1\n")?;
    git_cmd(&local, &["add", "."])?;
    git_cmd(&local, &["commit", "-m", "initial"])?;
    git_cmd(&local, &["remote", "add", "origin", bare.to_str().unwrap()])?;
    git_cmd(&local, &["push", "-u", "origin", "main"])?;

    let mut store = Store::open(data)?;
    store.add_with_name(&local, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "主目录".into(), Checkout::Project)?;
    let wid = store.library.projects[p].workspaces[0].id.clone();

    let mut backend = Backend::new(store);
    let (_, err) = backend.execute(Command::Refresh);
    assert!(err.is_none(), "{err:?}");
    let (view, err) = backend.execute(Command::RefreshGit);
    assert!(err.is_none(), "{err:?}");
    assert!(!view.can_undo_commit);
    assert!(view.undone_commit_message.is_none());

    // Stage and commit a local change.
    fs::write(local.join("app.txt"), "v2\n")?;
    let (_, err) = backend.execute(Command::StageAll(wid.clone()));
    assert!(err.is_none(), "{err:?}");
    let msg = "feat: 新增撤销提交\n\n支持回填提交说明";
    let (view, err) = backend.execute(Command::QuickCommit(wid.clone(), msg.into()));
    assert!(err.is_none(), "{err:?}");
    assert!(view.can_undo_commit);
    assert!(view.head.contains("feat: 新增撤销提交"));
    assert!(view.files.is_empty());

    // Undo the unpushed commit: message is returned and change stays staged.
    let (view, err) = backend.execute(Command::UndoCommit(wid.clone()));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(view.undone_commit_message.as_deref(), Some(msg));
    assert!(view.notice.contains("Undid commit"));
    assert!(!view.can_undo_commit);
    assert!(view.head.contains("initial"));
    assert!(
        view.files
            .iter()
            .any(|f| f.path == "app.txt" && f.area == git::Area::Staged)
    );

    // Subsequent commands clear the one-shot undone_commit_message.
    let (view, err) = backend.execute(Command::RefreshGit);
    assert!(err.is_none(), "{err:?}");
    assert!(view.undone_commit_message.is_none());

    // Re-commit and push -> undo is blocked.
    let (view, err) = backend.execute(Command::QuickCommit(wid.clone(), msg.into()));
    assert!(err.is_none(), "{err:?}");
    assert!(view.can_undo_commit);
    let (view, err) = backend.execute(Command::GitPush(wid.clone()));
    assert!(err.is_none(), "{err:?}");
    assert!(!view.can_undo_commit);
    let (_, err) = backend.execute(Command::UndoCommit(wid));
    assert!(err.is_some());
    assert!(err.unwrap().contains("already been pushed"));
    Ok(())
}

#[test]
fn switching_workspaces_in_same_directory_preserves_git_state_and_persists_selection() -> Result<()>
{
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    let data = temp.path().join("data");
    fs::create_dir(&repo)?;
    git_cmd(&repo, &["init", "-q", "-b", "main"])?;
    git_cmd(&repo, &["config", "user.name", "Test"])?;
    git_cmd(&repo, &["config", "user.email", "test@example.invalid"])?;
    fs::write(repo.join("app.txt"), "v1\n")?;
    git_cmd(&repo, &["add", "."])?;
    git_cmd(&repo, &["commit", "-q", "-m", "initial"])?;

    let mut store = Store::open(data.clone())?;
    store.add_with_name(&repo, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "111".into(), Checkout::Project)?;
    store.create_workspace(p, "开发".into(), Checkout::Project)?;
    store.select_workspace(p, 0)?;

    fs::write(repo.join("app.txt"), "v2\n")?;
    let mut backend = Backend::new(store);
    let (_, err) = backend.execute(Command::Refresh);
    assert!(err.is_none(), "{err:?}");
    let (before, err) = backend.execute(Command::RefreshGit);
    assert!(err.is_none(), "{err:?}");
    assert_eq!(before.branch, "main");
    assert_eq!(before.files.len(), 1);
    assert!(!before.patch.is_empty());

    // Stage and open a review on workspace 0, then switch to workspace 1 (same dir).
    let ws0 = before.library.workspace().unwrap().id.clone();
    let (_, err) = backend.execute(Command::StageAll(ws0.clone()));
    assert!(err.is_none(), "{err:?}");
    let (reviewed, err) = backend.execute(Command::Review(ws0));
    assert!(err.is_none() && reviewed.review.is_some());

    let (after, err) = backend.execute(Command::SelectWorkspace(p, 1));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(after.library.workspace().unwrap().name, "开发");
    assert_eq!(after.work_dir, reviewed.work_dir);
    assert_eq!(after.branch, "main");
    assert_eq!(after.files, reviewed.files);
    assert_eq!(after.patch, reviewed.patch);
    assert!(
        after.review.is_none(),
        "staged review snapshot should reset across workspaces"
    );

    // Selection persisted via fast atomic write.
    drop(backend);
    let reopened = Store::open(data)?;
    assert_eq!(reopened.library.workspace().unwrap().name, "开发");
    Ok(())
}

#[test]
fn load_git_snapshot_and_file_diff_validate_worktrees_and_populate_state() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    let data = temp.path().join("data");
    fs::create_dir(&repo)?;
    git_cmd(&repo, &["init", "-q", "-b", "main"])?;
    git_cmd(&repo, &["config", "user.name", "Test"])?;
    git_cmd(&repo, &["config", "user.email", "test@example.invalid"])?;
    fs::write(repo.join("app.txt"), "v1\n")?;
    git_cmd(&repo, &["add", "."])?;
    git_cmd(&repo, &["commit", "-q", "-m", "initial"])?;

    let mut store = Store::open(data)?;
    store.add_with_name(&repo, None)?;
    let p = store.library.selected.unwrap();
    store.create_workspace(p, "主目录".into(), Checkout::Project)?;
    store.create_workspace(p, "隔离".into(), Checkout::NewWorktree)?;
    let worktree_dir = store.library.projects[p].workspaces[1]
        .worktree
        .clone()
        .unwrap();
    fs::write(worktree_dir.join("app.txt"), "worktree v2\n")?;

    let mut backend = Backend::new(store);
    let (_, err) = backend.execute(Command::Refresh);
    assert!(err.is_none(), "{err:?}");
    let (main_view, err) = backend.execute(Command::SelectWorkspace(p, 0));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(main_view.work_dir, Some(repo.canonicalize()?));

    // Switching to a different worktree resolves canonical work_dir and clears stale git state.
    let (wt_view, err) = backend.execute(Command::SelectWorkspace(p, 1));
    assert!(err.is_none(), "{err:?}");
    assert_eq!(wt_view.work_dir, Some(worktree_dir.canonicalize()?));
    assert!(wt_view.files.is_empty());

    let snapshot = crate::workspace::load_git_snapshot(
        Some(&repo),
        Some(&worktree_dir),
        wt_view.work_dir.as_deref().unwrap(),
        None,
    );
    assert!(snapshot.workspace_error.is_none());
    assert!(snapshot.git_error.is_empty());
    assert_eq!(snapshot.files.len(), 1);
    let change = snapshot.files[0].clone();
    let diff = crate::workspace::load_file_diff(
        &repo,
        Some(&worktree_dir),
        wt_view.work_dir.as_deref().unwrap(),
        &change,
    )?;
    assert!(diff.contains("worktree v2"));

    // Detached/non-member worktree directory is caught asynchronously by load_git_snapshot.
    let outside = temp.path().join("outside");
    fs::create_dir(&outside)?;
    let invalid = crate::workspace::load_git_snapshot(Some(&repo), Some(&outside), &outside, None);
    assert!(invalid.workspace_error.is_some());
    Ok(())
}
