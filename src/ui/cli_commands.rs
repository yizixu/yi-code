use super::*;
use crate::{
    codex_chat,
    store::{Bot, CallbackRequest, Project, WorkArea},
};
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use std::{collections::VecDeque, path::Path};
use yi_code::cli::{self, Command as Request, ConfigPair};

mod groups;
mod workspace_ops;
type Reply = tokio::sync::oneshot::Sender<Result<Value>>;

pub(super) struct CliSessionSetup {
    pub(super) slug: String,
    pub(super) sender: Option<String>,
    pub(super) configs: Vec<ConfigPair>,
    pub(super) first_message_id: Option<Uuid>,
}

pub(super) struct Pending {
    reply: Reply,
    result: Result<Value>,
    setup: Option<Box<CliSessionSetup>>,
}

impl Pending {
    pub(super) fn defers_open(&self) -> bool {
        self.setup.is_some()
    }

    pub(super) fn failed_creation(reply: Reply, error: anyhow::Error) -> Self {
        Self {
            reply,
            result: Err(error),
            setup: None,
        }
    }
}

enum Outcome {
    Now(Value),
    Backend(Command, Value, Option<Box<CliSessionSetup>>),
    Background(Task<Result<Value>>),
    Deferred(tokio::sync::oneshot::Receiver<Result<Value>>),
}

impl Workspace {
    fn session_launch(
        &self,
        sender: Option<&str>,
        target_workspace: &str,
        activate: bool,
        allow_delegation: bool,
        standalone: bool,
        has_callback: bool,
    ) -> Result<SessionLaunch> {
        if standalone {
            ensure!(
                !allow_delegation,
                "独立会话本身具备完整权限，不需要 allow_delegation"
            );
            ensure!(
                !has_callback,
                "独立会话不参与协助回传，请去掉 notify 或 batch"
            );
        }
        let Some(parent) = sender else {
            ensure!(!allow_delegation, "多层协作需要托管会话发起");
            if standalone {
                return Ok(SessionLaunch::Regular { activate });
            }
            return Ok(if activate {
                SessionLaunch::CliActive
            } else {
                SessionLaunch::Background
            });
        };
        let (_, sender_workspace, source) = self
            .view
            .library
            .session_workspace(parent)
            .context("找不到发起会话")?;
        ensure!(!source.archived, "发起会话已归档");
        ensure!(
            source.helper_for.is_none() || source.allow_delegation,
            "当前协作会话未获准继续创建会话，请由发起会话统一分派"
        );
        ensure!(
            !self.chats.notification_turn(parent),
            "异步结果汇总轮次不能再次创建协作会话"
        );
        if standalone {
            return Ok(SessionLaunch::Regular { activate });
        }
        if activate {
            return Ok(SessionLaunch::CliActive);
        }
        let same_workspace = sender_workspace.id == target_workspace;
        if !same_workspace && !has_callback && !allow_delegation {
            return Ok(SessionLaunch::Regular { activate: false });
        }
        Ok(SessionLaunch::Helper {
            parent: parent.to_owned(),
            allow_delegation,
            side_chat: same_workspace,
        })
    }

    pub(crate) fn watch_cli_host(
        &self,
        lease: std::sync::Arc<cli::background::Lease>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cli_dir.is_none() {
            std::process::exit(1);
        }
        cx.spawn_in(w, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let requested = lease.handoff_requested();
                let closed = this.update_in(cx, |s, w, _| {
                    if !s.projects_hydrated || s.pending_command.is_some() || s.chats.handoff_busy()
                    {
                        return false;
                    }
                    if !requested
                        && (s.last_cli_call.elapsed() < Duration::from_secs(60)
                            || s.chats.has_active_turns())
                    {
                        return false;
                    }
                    s.ui_state_save_task = None;
                    let (keep_terminals, previous_terminals) = s.prepare_terminal_shutdown();
                    if let Err(error) = s.detach_chats() {
                        s.ui_state.background_terminals = previous_terminals;
                        eprintln!("后台会话交接失败：{error:#}");
                        return false;
                    }
                    s.finish_terminal_shutdown(keep_terminals);
                    w.remove_window();
                    true
                });
                if closed.unwrap_or(true) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn start_cli(&mut self, dir: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::bounded(16);
        let result = dir
            .canonicalize()
            .map_err(anyhow::Error::from)
            .and_then(|dir| {
                cli::serve(&dir, tx)?;
                Ok(dir)
            });
        let dir = match result {
            Ok(dir) => dir,
            Err(error) => {
                eprintln!("无法启动 yi CLI。{error:#}");
                return;
            }
        };
        if !self.cli_host {
            crate::mobile_gateway::start(&dir, cx);
        }
        self.cli_dir = Some(dir);
        cx.spawn_in(w, async move |this, cx| {
            while let Ok(request) = rx.recv().await {
                let dispatching = matches!(
                    &request.command,
                    cli::Command::Session {
                        action: cli::Session::New { .. }
                            | cli::Session::Send { .. }
                            | cli::Session::BatchClose { .. }
                    } | cli::Command::Bot {
                        action: cli::Bot::Run { .. }
                    } | cli::Command::Group {
                        action: cli::Group::Create { .. }
                            | cli::Group::Add { .. }
                            | cli::Group::Remove { .. }
                            | cli::Group::Rename { .. }
                            | cli::Group::Host { .. }
                            | cli::Group::Send { .. }
                    } | cli::Command::Schedule {
                        action: cli::Schedule::Run { .. }
                    }
                );
                while this
                    .update(cx, |s, _| {
                        !s.projects_hydrated
                            || (dispatching && s.pending_command.is_some())
                            || s.ui_state
                                .background_sessions
                                .keys()
                                .any(|slug| !s.chats.session_offline(slug))
                    })
                    .unwrap_or(false)
                {
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                }
                if this
                    .update_in(cx, |s, w, cx| s.dispatch_cli(request, w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn dispatch_cli(
        &mut self,
        invocation: cli::Invocation,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cli::Invocation {
            command,
            sender,
            reply,
        } = invocation;
        match self.handle_cli(command, sender.as_deref(), w, cx) {
            Ok(Outcome::Now(value)) => {
                let _ = reply.send(Ok(value));
            }
            Ok(Outcome::Backend(command, value, setup)) => {
                let launch_id = match &command {
                    Command::RunGlobalBot(_, _, id, _)
                    | Command::CreateSession(_, id, ..)
                    | Command::CommitCliDraft(id) => Some(id.clone()),
                    _ => None,
                };
                self.run(command, cx);
                if self.pending_command.is_some() {
                    self.pending_cli = Some(Pending {
                        reply,
                        result: Ok(value),
                        setup,
                    });
                } else {
                    if let Some(id) = launch_id {
                        self.discard_first_prompt(&id, cx);
                    }
                    let _ = reply.send(Err(anyhow::anyhow!("后台工作线程已关闭")));
                }
            }
            Ok(Outcome::Background(task)) => {
                cx.spawn(async move |_, _| {
                    let _ = reply.send(task.await);
                })
                .detach();
            }
            Ok(Outcome::Deferred(rx)) => {
                cx.spawn(async move |_, _| {
                    let result = rx
                        .await
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("会话已关闭")));
                    let _ = reply.send(result);
                })
                .detach();
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    pub(super) fn finish_cli(
        &mut self,
        pending: Pending,
        command: &Command,
        error: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = match (pending.result, error) {
            (Err(creation), Some(cleanup)) => {
                Err(creation.context(format!("清理新会话失败：{cleanup}")))
            }
            (Ok(_), Some(error)) => Err(anyhow::Error::msg(error)),
            (result, None) => result,
        };
        let mut value = match result {
            Ok(value) => value,
            Err(error) => {
                let _ = pending.reply.send(Err(error));
                return;
            }
        };
        if let Command::CreateSession(_, slug, ..) | Command::RunGlobalBot(_, _, slug, _) = command
        {
            let Some((_, _, session)) = self.view.library.session_workspace(slug) else {
                let _ = pending.reply.send(Err(anyhow::anyhow!("找不到新建的会话")));
                return;
            };
            value["helper_for"] = json!(session.helper_for);
            value["side_chat"] = json!(session.side_chat);
            value["allow_delegation"] = json!(session.allow_delegation);
        }
        if let Some(setup) = pending.setup {
            let CliSessionSetup {
                slug,
                sender,
                configs,
                first_message_id,
            } = *setup;
            let cli_reply = pending.reply;
            let (reply, result) = tokio::sync::oneshot::channel();
            self.chats.start_cli_config_job(
                &slug,
                acp_chat::cli::CliConfigJob {
                    creation: Some(value),
                    sender,
                    pending: VecDeque::from(configs),
                    reply,
                    first_message_id,
                },
            );
            self.open_chat(&slug, w, cx);
            if self.chats.session_offline(&slug) {
                self.chats.fail_cli_job(&slug, "无法启动会话连接");
            } else {
                self.chats.drive_cli_job(&slug);
            }
            cx.spawn(async move |this, cx| {
                match result
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("会话已关闭")))
                {
                    Ok(value) => {
                        let _ = cli_reply.send(Ok(value));
                    }
                    Err(error) => {
                        let _ = this.update(cx, |s, cx| {
                            s.rollback_cli_creation(slug, first_message_id, cli_reply, error, cx);
                        });
                    }
                }
            })
            .detach();
            return;
        }
        let value = match command {
            Command::Add(..) => self.view.library.project().map_or(value, project_value),
            Command::NewWorkspace(..) => self
                .view
                .library
                .project()
                .zip(self.view.library.workspace())
                .map_or(value, |(p, w)| workspace_value(p, w)),
            _ => value,
        };
        let _ = pending.reply.send(Ok(value));
    }

    fn handle_cli(
        &mut self,
        command: Request,
        sender: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        use cli::{Project, Workspace as Work};
        self.last_cli_call = std::time::Instant::now();
        ensure!(
            !self.cli_host || command.background_capable(),
            "此操作需要打开 yi-code 窗口"
        );
        let library = &self.view.library;
        let result = match command {
            Request::Status => Outcome::Now(json!({
                "project": library.project().map(project_value),
                "workspace_id": library.workspace().map(|workspace| &workspace.id),
                "session_id": library.session().map(|session| &session.slug),
                "group_id": library.active_group(),
                "background": self.cli_host,
                "busy": self.pending_command.is_some(),
            })),
            Request::Catalog { refresh } => return Ok(self.handle_cli_catalog(refresh, cx)),
            Request::Provider {
                action: cli::Provider::Models { agent, refresh },
            } => return Ok(self.handle_cli_provider_models(agent, refresh, cx)),
            Request::Project {
                action: Project::List,
            } => Outcome::Now(json!(
                library
                    .projects
                    .iter()
                    .filter(|p| !p.scratch)
                    .map(project_value)
                    .collect::<Vec<_>>()
            )),
            Request::Workspace { action: Work::List } => Outcome::Now(json!(
                library
                    .workspaces()
                    .map(|(p, w)| workspace_value(p, w))
                    .collect::<Vec<_>>()
            )),
            Request::Workspace {
                action: Work::Show { id },
            } => {
                let (p, workspace) = self.cli_workspace(&id)?;
                Outcome::Now(workspace_value(p, workspace))
            }
            Request::Whoami => Outcome::Now(cli::identity()),
            Request::Mcp | Request::Skill { .. } => anyhow::bail!("请在本地 yi 进程中执行此操作"),
            Request::Session { action } => return self.handle_cli_session(action, sender, w, cx),
            Request::Group { action } => return self.handle_cli_group(action, sender, w, cx),
            Request::Bot { action } => return self.handle_cli_bot(action, sender),
            Request::Schedule { action } => {
                return Ok(Outcome::Now(
                    self.handle_cli_schedule_action(action, sender, w, cx)?,
                ));
            }
            Request::Memory { action } => return self.handle_cli_memory(action, sender, cx),
            Request::Script { action } => return self.handle_cli_script(action, sender, w, cx),
            Request::Git { action } => return self.handle_cli_git(action, sender, cx),
            Request::File { action } => return self.handle_cli_file(action, sender, w, cx),
            Request::Editor { action } => return self.handle_cli_editor(action, sender, cx),
            other => {
                self.cli_available()?;
                match other {
                    Request::Refresh => backend(Command::Refresh),
                    Request::Project {
                        action: Project::Add { path, name },
                    } => backend(Command::Add(path, name)),
                    Request::Workspace { action } => self.handle_cli_workspace(action, sender)?,
                    Request::Terminal { action } => {
                        Outcome::Now(self.cli_terminal(action, sender, cx)?)
                    }
                    Request::Settings { action } => {
                        Outcome::Now(self.cli_settings(action, sender, w, cx)?)
                    }
                    Request::Provider { action } => {
                        Outcome::Now(self.cli_provider(action, sender, w, cx)?)
                    }
                    Request::Panel { action } => Outcome::Now(self.cli_panel(action, w, cx)?),
                    _ => unreachable!("已处理的 CLI 命令"),
                }
            }
        };
        cx.notify();
        Ok(result)
    }

    fn cli_available(&self) -> Result<()> {
        ensure!(
            self.tx.is_some() && self.pending_command.is_none(),
            "工作台正在处理另一项操作，请稍后查询状态"
        );
        Ok(())
    }

    fn cli_workspace(&self, id: &str) -> Result<(&Project, &WorkArea)> {
        self.view
            .library
            .workspaces()
            .find(|(_, w)| w.id == id)
            .context("找不到指定工作区")
    }

    fn handle_cli_workspace(
        &self,
        action: cli::Workspace,
        sender: Option<&str>,
    ) -> Result<Outcome> {
        use cli::Workspace as Work;
        let library = &self.view.library;
        Ok(match action {
            Work::Select { id } => {
                let (p, w) = library.workspace_index(&id).context("找不到项目工作区")?;
                backend(Command::SelectWorkspace(p, w))
            }
            Work::Create {
                project,
                name,
                new_worktree,
                worktree,
            } => {
                if new_worktree {
                    require_terminal_user(sender, "创建 Git 工作树")?;
                }
                let path = project.canonicalize()?;
                let index = library
                    .projects
                    .iter()
                    .position(|p| !p.scratch && p.dir.canonicalize().is_ok_and(|dir| dir == path))
                    .context("请先添加此项目目录")?;
                let checkout = if new_worktree {
                    Checkout::NewWorktree
                } else {
                    worktree.map_or(Checkout::Project, Checkout::ExistingWorktree)
                };
                backend(Command::NewWorkspace(index, name, checkout))
            }
            Work::Edit {
                id,
                name,
                new_worktree,
                worktree,
                project_dir,
            } => {
                if new_worktree {
                    require_terminal_user(sender, "创建 Git 工作树")?;
                }
                let (_, workspace) = self.cli_workspace(&id)?;
                let checkout = if new_worktree {
                    Checkout::NewWorktree
                } else if project_dir {
                    Checkout::Project
                } else {
                    worktree.map_or_else(|| workspace.checkout(), Checkout::ExistingWorktree)
                };
                backend(Command::EditWorkspace(
                    id,
                    name.unwrap_or_else(|| workspace.name.clone()),
                    checkout,
                ))
            }
            Work::Delete { id, confirm } => {
                require_terminal_user(sender, "删除工作区")?;
                ensure!(confirm, "请使用 --confirm 确认删除工作区");
                backend(Command::DeleteWorkspace(id))
            }
            _ => unreachable!("已处理的工作区查询"),
        })
    }

    fn resolve_cli_session(&self, id: &str) -> Result<String> {
        let library = &self.view.library;
        if library.session_workspace(id).is_some() {
            return Ok(id.to_owned());
        }
        let matches: Vec<&str> = library
            .sessions()
            .filter(|task| self.chats.session_id(task).as_deref() == Some(id))
            .map(|task| task.slug.as_str())
            .collect();
        match matches.as_slice() {
            [slug] => Ok((*slug).to_owned()),
            [] => anyhow::bail!(
                "找不到指定会话 \"{id}\"（支持 chat-/bot- 会话 ID 或 provider_session_id，可用 `session list --json` 查询）"
            ),
            _ => anyhow::bail!(
                "provider_session_id \"{id}\" 匹配到多个会话：{}，请改用具体会话 ID",
                matches.join(", ")
            ),
        }
    }

    fn cli_archive_sessions(&self, ids: Vec<String>, cx: &App) -> Result<Outcome> {
        self.cli_available()?;
        let mut seen = HashSet::new();
        let mut archived = Vec::new();
        let mut skipped = Vec::new();
        for id in ids {
            let slug = match self.resolve_cli_session(&id) {
                Ok(slug) => slug,
                Err(error) => {
                    skipped.push(json!({"id": id, "reason": error.to_string()}));
                    continue;
                }
            };
            let (_, _, session) = self
                .view
                .library
                .session_workspace(&slug)
                .context("找不到指定会话")?;
            let reason = if !seen.insert(slug.clone()) {
                Some("重复的会话 ID")
            } else if session.is_group_member() {
                Some("群成员会话请通过 group 命令管理")
            } else if session.archived {
                Some("会话已归档")
            } else if session.draft {
                Some("尚未发送消息的临时会话")
            } else {
                self.session_archive_blocker(&slug, cx)
            };
            if let Some(reason) = reason {
                skipped.push(json!({"id": id, "reason": reason}));
            } else {
                archived.push(slug);
            }
        }
        let receipt = json!({"archived": archived, "skipped": skipped});
        if archived.is_empty() {
            return Ok(Outcome::Now(receipt));
        }
        Ok(Outcome::Backend(
            Command::ArchiveSessions(archived, true),
            receipt,
            None,
        ))
    }

    fn callback_request(
        &self,
        sender: Option<&str>,
        notify: bool,
        batch: Option<String>,
    ) -> Result<Option<CallbackRequest>> {
        if !notify && batch.is_none() {
            return Ok(None);
        }
        let source = sender.context("异步回传需要 yi-code 托管会话身份")?;
        let (_, _, task) = self
            .view
            .library
            .session_workspace(source)
            .context("找不到发起会话")?;
        ensure!(
            !task.archived && !task.draft && !task.is_group_member(),
            "异步回传需要有效的独立发起会话"
        );
        ensure!(
            !self.chats.notification_turn(source),
            "异步结果汇总轮次不能再次登记回传"
        );
        if let Some(name) = &batch {
            ensure!(
                !name.is_empty()
                    && name.trim() == name
                    && name.chars().count() <= 80
                    && !name.contains(char::is_control),
                "批次名需为 1 至 80 个字符，首尾不能有空白"
            );
        }
        Ok(Some(CallbackRequest {
            source: source.to_owned(),
            batch,
            resume: true,
        }))
    }

    fn handle_cli_session(
        &mut self,
        action: cli::Session,
        sender: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        use cli::Session as S;
        let library = &self.view.library;
        let id = match action {
            S::BatchClose { batch } => {
                self.cli_available()?;
                let source = sender.context("收批需要 yi-code 托管会话身份")?;
                let receipt = self.chats.message_queues()?.close_batch(source, &batch)?;
                self.drive_notifications(window, cx);
                cx.notify();
                return Ok(Outcome::Now(receipt));
            }
            S::List {
                workspace,
                archived,
                side_chat,
                parent,
                since,
            } => {
                if let Some(id) = &workspace {
                    self.cli_workspace(id)?;
                }
                let cutoff = since
                    .as_deref()
                    .map(|raw| cli::parse_since_cutoff(raw, chrono::Local::now()))
                    .transpose()?;
                let parent = parent.as_deref();
                let mut rows = library
                    .workspaces()
                    .filter(|(_, w)| workspace.as_ref().is_none_or(|id| &w.id == id))
                    .flat_map(|(_, workspace)| {
                        workspace
                            .sessions
                            .iter()
                            .filter(|task| !task.is_group_member())
                            .filter(move |task| archived || !task.archived)
                            .filter(move |task| !side_chat || task.side_chat)
                            .filter(move |task| {
                                parent.is_none_or(|id| task.helper_for.as_deref() == Some(id))
                            })
                            .filter_map(|task| {
                                let updated_at = self.session_updated_at(task);
                                if let Some(cutoff) = cutoff
                                    && !updated_at.is_some_and(|time| time >= cutoff)
                                {
                                    return None;
                                }
                                Some((updated_at, self.cli_session(task, &workspace.id, cx)))
                            })
                    })
                    .collect::<Vec<_>>();
                if cutoff.is_some() {
                    rows.sort_by(|(a, _), (b, _)| b.cmp(a));
                }
                let sessions = rows.into_iter().map(|(_, value)| value).collect::<Vec<_>>();
                return Ok(Outcome::Now(json!(sessions)));
            }
            S::New {
                workspace,
                agent,
                name,
                model,
                effort,
                speed,
                permission,
                configs,
                wait,
                text,
                standalone,
                notify,
                batch,
                allow_delegation,
                activate,
                ..
            } => {
                self.cli_available()?;
                self.cli_workspace(&workspace)?;
                let agent = Agent::from(agent);
                ensure!(self.settings.can_use_provider(agent), "供应商当前不可用");
                let pairs = cli::collect_configs(model, effort, speed, permission, configs);
                if pairs
                    .iter()
                    .any(|pair| acp_chat::cli::is_permission_key(&pair.key))
                {
                    require_terminal_user(sender, "切换权限模式")?;
                }
                let has_callback = notify || batch.is_some();
                let launch = self.session_launch(
                    sender,
                    &workspace,
                    activate,
                    allow_delegation,
                    standalone,
                    has_callback,
                )?;
                let slug = format!("chat-{}", Uuid::new_v4().simple());
                let callback = self.callback_request(sender, notify, batch)?;
                let (first_message_id, mut value) = if let Some(text) = text {
                    ensure!(!text.trim().is_empty(), "消息内容为空");
                    let (id, receipt) = self
                        .chats
                        .message_queues()?
                        .dispatch(&slug, text, callback)?;
                    (Some(id), receipt)
                } else {
                    ensure!(callback.is_none(), "登记回传需要首条任务 text 或 file");
                    (None, json!({"session_id": slug, "notify_registered":false}))
                };
                value["workspace_id"] = json!(workspace);
                let setup = (!pairs.is_empty() || wait).then(|| {
                    Box::new(CliSessionSetup {
                        slug: slug.clone(),
                        sender: sender.map(str::to_owned),
                        configs: pairs,
                        first_message_id,
                    })
                });
                return Ok(Outcome::Backend(
                    Command::CreateSession(workspace, slug, name, agent, launch),
                    value,
                    setup,
                ));
            }
            S::Archive { ids } => return self.cli_archive_sessions(ids, cx),
            S::Show { ref id }
            | S::Read { ref id, .. }
            | S::Wait { ref id, .. }
            | S::Connect { ref id }
            | S::Open { ref id }
            | S::Close { ref id }
            | S::Restore { ref id }
            | S::Delete { ref id, .. }
            | S::Send { ref id, .. }
            | S::Queue { ref id }
            | S::Dequeue { ref id, .. }
            | S::MoveToFront { ref id, .. }
            | S::Steer { ref id, .. }
            | S::Resume { ref id }
            | S::Cancel { ref id }
            | S::Config { ref id, .. }
            | S::Approve { ref id, .. } => id.clone(),
        };
        let id = self.resolve_cli_session(&id)?;
        let library = &self.view.library;
        ensure!(
            library.member_group(&id).is_none(),
            "群成员会话请通过 group 命令访问"
        );
        let (_, workspace, session) = library.session_workspace(&id).context("找不到指定会话")?;
        if session.archived && matches!(action, S::Read { .. } | S::Wait { .. }) {
            match action {
                S::Wait { message, .. } => {
                    ensure!(session.helper_for.is_some(), "会话已归档");
                    let root = self.ui_state_dir.clone();
                    return Ok(Outcome::Background(cx.background_executor().spawn(
                        async move {
                            let mut saved = HelperResult::load(&root, &id)?;
                            saved
                                .replies
                                .remove(&message)
                                .with_context(|| format!("此会话中找不到消息 {message}"))
                        },
                    )));
                }
                S::Read { limit, since, .. } => {
                    let cutoff = since
                        .as_deref()
                        .map(|raw| cli::parse_since_cutoff(raw, chrono::Local::now()))
                        .transpose()?;
                    if session.helper_for.is_some() {
                        let root = self.ui_state_dir.clone();
                        return Ok(Outcome::Background(cx.background_executor().spawn(
                            async move {
                                let saved = HelperResult::load(&root, &id)?;
                                Ok(Value::Array(acp_chat::cli::filter_saved_messages(
                                    saved.messages,
                                    limit,
                                    cutoff,
                                )))
                            },
                        )));
                    }
                    let cache_dir = self.chats.session_cache_dir();
                    let flush_rx = self.chats.session_cache_flush_handle();
                    let expected_session = session.acp.as_ref().map(|saved| saved.id.clone());
                    return Ok(Outcome::Background(cx.background_executor().spawn(
                        async move {
                            if let Some(rx) = flush_rx {
                                let _ = rx.recv_timeout(Duration::from_secs(2));
                            }
                            if let Some(dir) = cache_dir
                                && let Some(messages) = Chats::read_cached_messages(
                                    &dir,
                                    &id,
                                    expected_session.as_ref(),
                                    limit,
                                    cutoff,
                                )
                            {
                                return Ok(messages);
                            }
                            anyhow::bail!("会话已归档")
                        },
                    )));
                }
                _ => unreachable!(),
            }
        }
        match &action {
            S::Show { .. } => {
                return Ok(Outcome::Now(self.cli_session_details(
                    session,
                    &workspace.id,
                    cx,
                )));
            }
            S::Read { limit, since, .. } => {
                let cutoff = since
                    .as_deref()
                    .map(|raw| cli::parse_since_cutoff(raw, chrono::Local::now()))
                    .transpose()?;
                if let Some(messages) = self.chats.cli_read_loaded(&id, *limit, cutoff)? {
                    return Ok(Outcome::Now(messages));
                }
                let limit = *limit;
                let cache_dir = self.chats.session_cache_dir();
                let flush_rx = self.chats.session_cache_flush_handle();
                let expected_session = session.acp.as_ref().map(|saved| saved.id.clone());
                return Ok(Outcome::Background(cx.background_executor().spawn(
                    async move {
                        if let Some(rx) = flush_rx {
                            let _ = rx.recv_timeout(Duration::from_secs(2));
                        }
                        if let Some(dir) = cache_dir
                            && let Some(messages) = Chats::read_cached_messages(
                                &dir,
                                &id,
                                expected_session.as_ref(),
                                limit,
                                cutoff,
                            )
                        {
                            return Ok(messages);
                        }
                        anyhow::bail!("会话历史尚未加载且无本地缓存，请先执行 session connect")
                    },
                )));
            }
            S::Wait { message, .. } => {
                return Ok(Outcome::Now(self.chats.cli_reply_status(&id, *message)?));
            }
            S::Queue { .. } => return Ok(Outcome::Now(self.chats.cli_queue(&id)?)),
            _ => {}
        }
        self.cli_available()?;
        let ensure_ready = || -> Result<()> {
            ensure!(!session.archived, "请先恢复已归档的会话");
            ensure!(
                self.settings.can_use_provider(session.agent),
                "供应商当前不可用"
            );
            Ok(())
        };
        let result = match action {
            S::Open { .. } => backend(Command::SelectSession(id)),
            S::Close { .. } => backend(Command::CloseSession(id)),
            S::Restore { .. } => backend(Command::Archive(id, false)),
            S::Delete { confirm, .. } => {
                require_terminal_user(sender, "删除会话")?;
                ensure!(confirm, "请使用 --confirm 确认删除会话");
                backend(Command::Delete(id))
            }
            S::Connect { .. } => {
                ensure_ready()?;
                self.open_chat(&id, window, cx);
                Outcome::Now(json!({"accepted": true}))
            }
            S::Send {
                text,
                notify,
                batch,
                ..
            } => {
                ensure_ready()?;
                let callback = self.callback_request(sender, notify, batch)?;
                let mut text = text
                    .filter(|text| !text.trim().is_empty())
                    .context("消息内容为空")?;
                if let Some(sender) = sender {
                    ensure!(sender != id, "请指定另一个会话作为接收方");
                    let (_, _, source) = library
                        .session_workspace(sender)
                        .context("来源会话已关闭或移除")?;
                    text = format!(
                        "来自 yi-code 会话「{}」({sender}) 的消息\n\n{text}",
                        source.name
                    );
                }
                if session.can_configure() {
                    ensure!(
                        self.chats.message_queues()?.get(&id).is_none(),
                        "该临时会话已有待发任务"
                    );
                    let (_, value) = self.chats.message_queues()?.dispatch(&id, text, callback)?;
                    Outcome::Backend(Command::CommitCliDraft(id), value, None)
                } else {
                    Outcome::Now(self.cli_send(&id, text, callback, window, cx)?)
                }
            }
            S::Dequeue { message, .. } => {
                let value = self.chats.cli_dequeue(&id, message)?;
                self.drive_notifications(window, cx);
                self.archive_finished_helpers(cx);
                Outcome::Now(value)
            }
            S::MoveToFront { message, .. } => {
                Outcome::Now(self.chats.cli_move_message(&id, message)?)
            }
            S::Steer { message, .. } => {
                ensure_ready()?;
                Outcome::Now(self.chats.cli_steer(&id, message)?)
            }
            S::Resume { .. } => {
                ensure_ready()?;
                self.resume_cli_queue(&id, window, cx);
                Outcome::Now(json!({"accepted": true}))
            }
            S::Cancel { .. } => Outcome::Now(self.chats.cli_cancel(&id)?),
            S::Config { options, .. } => {
                ensure_ready()?;
                let pairs = options.resolve()?;
                if pairs
                    .iter()
                    .any(|pair| acp_chat::cli::is_permission_key(&pair.key))
                {
                    require_terminal_user(sender, "切换权限模式")?;
                }
                Outcome::Deferred(self.chats.cli_config_batch(&id, pairs, sender)?)
            }
            S::Approve {
                request, option, ..
            } => {
                require_terminal_user(sender, "会话审批")?;
                Outcome::Now(self.request_cli_approval(&id, request, &option, window, cx)?)
            }
            _ => unreachable!("已处理的会话查询"),
        };
        cx.notify();
        Ok(result)
    }

    fn resolve_cli_script_project(
        &self,
        workspace: Option<&str>,
        sender: Option<&str>,
    ) -> Result<(usize, String, PathBuf)> {
        let library = &self.view.library;
        let pair = if let Some(id) = workspace {
            library
                .workspace_index(id)
                .context("找不到指定项目工作区（脚本仅支持项目工作区）")?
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
            anyhow::bail!("请先选中项目工作区或通过 --workspace 指定项目工作区 ID");
        };
        let project = &library.projects[pair.0];
        let ws = &project.workspaces[pair.1];
        Ok((pair.0, ws.id.clone(), ws.directory(project).to_path_buf()))
    }

    fn handle_cli_script(
        &mut self,
        action: cli::Script,
        sender: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        use crate::store::ProjectScript;
        use cli::Script as S;

        let script_json = |script: &ProjectScript| {
            json!({
                "id": script.id,
                "name": script.name,
                "command": script.command,
                "description": script.description,
            })
        };

        match action {
            S::List { workspace } => {
                let (project_idx, workspace_id, _) =
                    self.resolve_cli_script_project(workspace.as_deref(), sender)?;
                let project = &self.view.library.projects[project_idx];
                Ok(Outcome::Now(json!({
                    "project": project.name(),
                    "workspace_id": workspace_id,
                    "scripts": project.scripts.iter().map(script_json).collect::<Vec<_>>(),
                })))
            }
            S::Show { script, workspace } => {
                let (project_idx, workspace_id, _) =
                    self.resolve_cli_script_project(workspace.as_deref(), sender)?;
                let project = &self.view.library.projects[project_idx];
                let found = project
                    .find_script(&script)
                    .with_context(|| format!("找不到脚本「{script}」"))?;
                Ok(Outcome::Now(json!({
                    "project": project.name(),
                    "workspace_id": workspace_id,
                    "script": script_json(found),
                })))
            }
            S::Add {
                name,
                command,
                description,
                workspace,
            } => {
                self.cli_available()?;
                let (project_idx, workspace_id, _) =
                    self.resolve_cli_script_project(workspace.as_deref(), sender)?;
                let name = name.trim().to_owned();
                let command = command.trim().to_owned();
                let description = description.trim().to_owned();
                ensure!(
                    !name.is_empty() && name.chars().count() <= 60,
                    "脚本名称需要 1 至 60 个字符"
                );
                ensure!(
                    !command.is_empty() && command.chars().count() <= 4000,
                    "脚本命令不能为空且不超过 4000 个字符"
                );
                ensure!(
                    description.chars().count() <= 200,
                    "脚本说明不能超过 200 个字符"
                );
                let project = &self.view.library.projects[project_idx];
                ensure!(
                    !project
                        .scripts
                        .iter()
                        .any(|s| s.name.eq_ignore_ascii_case(&name)),
                    "该项目下已存在同名脚本「{name}」"
                );
                let item = ProjectScript {
                    id: Uuid::new_v4(),
                    name,
                    command,
                    description,
                };
                let value = json!({
                    "project": project.name(),
                    "workspace_id": workspace_id,
                    "script": script_json(&item),
                });
                Ok(Outcome::Backend(
                    Command::SaveProjectScript(project_idx, item),
                    value,
                    None,
                ))
            }
            S::Update {
                script,
                name,
                command,
                description,
                workspace,
            } => {
                self.cli_available()?;
                let (project_idx, workspace_id, _) =
                    self.resolve_cli_script_project(workspace.as_deref(), sender)?;
                let project = &self.view.library.projects[project_idx];
                let existing = project
                    .find_script(&script)
                    .with_context(|| format!("找不到脚本「{script}」"))?
                    .clone();
                let updated = ProjectScript {
                    id: existing.id,
                    name: name.map(|s| s.trim().to_owned()).unwrap_or(existing.name),
                    command: command
                        .map(|s| s.trim().to_owned())
                        .unwrap_or(existing.command),
                    description: description
                        .map(|s| s.trim().to_owned())
                        .unwrap_or(existing.description),
                };
                ensure!(
                    !updated.name.is_empty() && updated.name.chars().count() <= 60,
                    "脚本名称需要 1 至 60 个字符"
                );
                ensure!(
                    !updated.command.is_empty() && updated.command.chars().count() <= 4000,
                    "脚本命令不能为空且不超过 4000 个字符"
                );
                ensure!(
                    updated.description.chars().count() <= 200,
                    "脚本说明不能超过 200 个字符"
                );
                ensure!(
                    !project
                        .scripts
                        .iter()
                        .any(|s| s.id != updated.id && s.name.eq_ignore_ascii_case(&updated.name)),
                    "该项目下已存在同名脚本「{}」",
                    updated.name
                );
                let value = json!({
                    "project": project.name(),
                    "workspace_id": workspace_id,
                    "script": script_json(&updated),
                });
                Ok(Outcome::Backend(
                    Command::SaveProjectScript(project_idx, updated),
                    value,
                    None,
                ))
            }
            S::Delete { script, workspace } => {
                self.cli_available()?;
                let (project_idx, workspace_id, _) =
                    self.resolve_cli_script_project(workspace.as_deref(), sender)?;
                let project = &self.view.library.projects[project_idx];
                let existing = project
                    .find_script(&script)
                    .with_context(|| format!("找不到脚本「{script}」"))?;
                let id = existing.id;
                let name = existing.name.clone();
                Ok(Outcome::Backend(
                    Command::DeleteProjectScript(project_idx, id),
                    json!({
                        "project": project.name(),
                        "workspace_id": workspace_id,
                        "deleted_id": id,
                        "name": name,
                    }),
                    None,
                ))
            }
            S::Run {
                script,
                workspace,
                activate,
            } => {
                self.cli_available()?;
                let (project_idx, workspace_id, dir) =
                    self.resolve_cli_script_project(workspace.as_deref(), sender)?;
                let project = &self.view.library.projects[project_idx];
                let project_name = project.name();
                let found = project
                    .find_script(&script)
                    .with_context(|| format!("找不到脚本「{script}」"))?
                    .clone();
                let canonical = dir.canonicalize().unwrap_or(dir);
                let should_activate = activate || sender.is_none();
                let tab_id = self.run_script_in_terminal(
                    canonical,
                    Some(found.id),
                    found.name.clone(),
                    found.command.clone(),
                    should_activate,
                    w,
                    cx,
                );
                Ok(Outcome::Now(json!({
                    "project": project_name,
                    "workspace_id": workspace_id,
                    "script": script_json(&found),
                    "terminal_tab_id": tab_id,
                    "started": true,
                })))
            }
        }
    }

    fn handle_cli_bot(&mut self, action: cli::Bot, sender: Option<&str>) -> Result<Outcome> {
        use cli::Bot as B;
        Ok(match action {
            B::List => Outcome::Now(json!(self.view.library.global_bots)),
            B::Show { id } => Outcome::Now(json!(
                self.view.library.global_bot(id).context("找不到指定 Bot")?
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
                self.cli_available()?;
                require_terminal_user(sender, "保存 Bot 配置")?;
                let id = id.unwrap_or_else(Uuid::new_v4);
                let agent = agent.into();
                let current = self.view.library.global_bot(id);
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
                    let available = yi_code::skills::list(&self.ui_state_dir)?;
                    defaults.skills =
                        bot_selection(&skills, |key| available.iter().any(|s| s.name == key))?;
                }
                if let Some(tools) = tools {
                    defaults.tools = bot_selection(&tools, |key| {
                        yi_code::skills::TOOL_GROUPS
                            .iter()
                            .any(|(id, _)| *id == key)
                    })?;
                }
                let bot = Bot {
                    id,
                    name,
                    agent,
                    prompt: text.context("任务内容为空")?,
                    defaults,
                };
                self.validate_bot_change(&bot)?;
                Outcome::Backend(
                    Command::SaveGlobalBot(bot),
                    json!({"bot_id": id, "scope": "global"}),
                    None,
                )
            }
            B::Delete { id, confirm } => {
                self.cli_available()?;
                require_terminal_user(sender, "删除 Bot")?;
                ensure!(confirm, "请使用 --confirm 确认删除 Bot");
                backend(Command::DeleteGlobalBot(id))
            }
            B::Run {
                workspace,
                id,
                activate,
                notify,
                batch,
                allow_delegation,
            } => {
                self.cli_available()?;
                let has_callback = notify || batch.is_some();
                let launch = self.session_launch(
                    sender,
                    &workspace,
                    activate,
                    allow_delegation,
                    false,
                    has_callback,
                )?;
                let callback = self.callback_request(sender, notify, batch)?;
                let bot = self.view.library.global_bot(id).context("找不到指定 Bot")?;
                ensure!(
                    self.settings.can_use_provider(bot.agent),
                    "供应商当前不可用"
                );
                self.cli_workspace(&workspace)?;
                let slug = format!("bot-{}", Uuid::new_v4().simple());
                let (_, mut value) =
                    self.chats
                        .message_queues()?
                        .dispatch(&slug, bot.prompt.clone(), callback)?;
                value["scope"] = json!("global");
                value["workspace_id"] = json!(workspace);
                Outcome::Backend(
                    Command::RunGlobalBot(workspace, id, slug, launch),
                    value,
                    None,
                )
            }
        })
    }

    fn resolve_cli_memory_scope(
        &self,
        target: &str,
        sender: Option<&str>,
    ) -> Result<crate::memory::MemoryScope> {
        let trimmed = target.trim();
        if trimmed.eq_ignore_ascii_case("global") {
            return Ok(crate::memory::MemoryScope::Global);
        }
        if trimmed.eq_ignore_ascii_case("self") {
            let slug = sender.context("当前调用未关联会话，无法使用 --target self")?;
            let (_, _, session) = self
                .view
                .library
                .session_workspace(slug)
                .context("找不到当前会话")?;
            let bot_id = session.bot_id.context(
                "当前会话不是 Bot 会话，请指定 --target global、project 或具体 Bot UUID",
            )?;
            ensure!(
                self.view.library.global_bot(bot_id).is_some(),
                "当前会话关联的 Bot 已移除"
            );
            return Ok(crate::memory::MemoryScope::Bot(bot_id));
        }
        if trimmed.eq_ignore_ascii_case("project") {
            let project = sender
                .and_then(|slug| self.view.library.session_workspace(slug))
                .map(|(project, _, _)| project)
                .or_else(|| self.view.library.project())
                .filter(|project| !project.scratch)
                .context("当前不在具体项目中，请改用 --target global 或 --target project:<KEY>")?;
            return Ok(crate::memory::MemoryScope::Project(project.memory_key()));
        }
        if let Some(key) = trimmed.strip_prefix("project:") {
            let key = key.trim();
            ensure!(
                self.view.library.project_by_memory_key(key).is_some(),
                "找不到指定项目（请先用 memory targets 查询可用 project:<KEY>）"
            );
            return Ok(crate::memory::MemoryScope::Project(key.to_owned()));
        }
        let id = Uuid::parse_str(trimmed).context(
            "target 必须是 global、self、project、project:<KEY> 或有效的 Bot UUID（可用 memory targets 查询）",
        )?;
        ensure!(
            self.view.library.global_bot(id).is_some(),
            "找不到指定 Bot（请先用 memory targets 查询可用 ID）"
        );
        Ok(crate::memory::MemoryScope::Bot(id))
    }

    fn memory_actor(&self, sender: Option<&str>) -> (crate::memory::HistorySource, String) {
        let Some(slug) = sender else {
            return (crate::memory::HistorySource::Manual, "CLI".into());
        };
        if let Some((_, _, session)) = self.view.library.session_workspace(slug) {
            if let Some(bot_id) = session.bot_id
                && let Some(bot) = self.view.library.global_bot(bot_id)
            {
                return (crate::memory::HistorySource::Agent, bot.name.clone());
            }
            return (crate::memory::HistorySource::Agent, session.name.clone());
        }
        (crate::memory::HistorySource::Agent, "智能体".into())
    }

    fn handle_cli_memory(
        &mut self,
        action: cli::Memory,
        sender: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        use crate::memory::{MemoryScope, MemoryStore};
        use cli::Memory as M;
        let store = MemoryStore::new(&self.ui_state_dir);
        let value = match action {
            M::Targets => {
                let global_doc = store.load(&MemoryScope::Global)?;
                let sender_ctx = sender.and_then(|slug| self.view.library.session_workspace(slug));
                let self_info = sender_ctx
                    .and_then(|(_, _, session)| session.bot_id)
                    .and_then(|bot_id| {
                        let bot = self.view.library.global_bot(bot_id)?;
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
                let current_project = sender_ctx
                    .map(|(project, _, _)| project)
                    .or_else(|| self.view.library.project())
                    .filter(|project| !project.scratch)
                    .map(|project| {
                        let key = project.memory_key();
                        let doc = store.load(&MemoryScope::Project(key.clone())).ok();
                        json!({
                            "target": "project",
                            "project_target": format!("project:{key}"),
                            "name": project.name(),
                            "dir": project.dir,
                            "count": doc.as_ref().map_or(0, |d| d.entries.len()),
                            "lines": doc.as_ref().map_or(0, |d| d.line_count),
                            "max_lines": crate::memory::MAX_MEMORY_LINES,
                        })
                    });
                let bots: Vec<Value> = self
                    .view
                    .library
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
                            "max_lines": crate::memory::MAX_MEMORY_LINES,
                        })
                    })
                    .collect();
                let projects: Vec<Value> = self
                    .view
                    .library
                    .projects
                    .iter()
                    .filter(|project| !project.scratch)
                    .map(|project| {
                        let key = project.memory_key();
                        let doc = store.load(&MemoryScope::Project(key.clone())).ok();
                        json!({
                            "target": format!("project:{key}"),
                            "name": project.name(),
                            "dir": project.dir,
                            "count": doc.as_ref().map_or(0, |d| d.entries.len()),
                            "lines": doc.as_ref().map_or(0, |d| d.line_count),
                            "max_lines": crate::memory::MAX_MEMORY_LINES,
                        })
                    })
                    .collect();
                json!({
                    "global": {
                        "target": "global",
                        "label": "全局记忆",
                        "count": global_doc.entries.len(),
                        "lines": global_doc.line_count,
                        "max_lines": global_doc.max_lines,
                    },
                    "self": self_info,
                    "current_project": current_project,
                    "bots": bots,
                    "projects": projects,
                })
            }
            M::List { target } => {
                let scope = self.resolve_cli_memory_scope(&target, sender)?;
                let doc = store.load(&scope)?;
                json!({
                    "target": target,
                    "file": doc.file_path,
                    "lines": doc.line_count,
                    "max_lines": doc.max_lines,
                    "entries": doc.entries,
                })
            }
            M::Add { target, text } => {
                let scope = self.resolve_cli_memory_scope(&target, sender)?;
                let (source, actor) = self.memory_actor(sender);
                let entry = store.add(&scope, &text, source, &actor)?;
                let doc = store.load(&scope)?;
                cx.notify();
                json!({
                    "target": target,
                    "entry": entry,
                    "lines": doc.line_count,
                    "max_lines": doc.max_lines,
                })
            }
            M::Update {
                target,
                index,
                text,
            } => {
                let scope = self.resolve_cli_memory_scope(&target, sender)?;
                let (source, actor) = self.memory_actor(sender);
                let entry = store.update(&scope, index, &text, source, &actor)?;
                let doc = store.load(&scope)?;
                cx.notify();
                json!({
                    "target": target,
                    "entry": entry,
                    "lines": doc.line_count,
                    "max_lines": doc.max_lines,
                })
            }
            M::Delete { target, index } => {
                let scope = self.resolve_cli_memory_scope(&target, sender)?;
                let (source, actor) = self.memory_actor(sender);
                let removed = store.delete(&scope, index, source, &actor)?;
                let doc = store.load(&scope)?;
                cx.notify();
                json!({
                    "target": target,
                    "removed": removed,
                    "lines": doc.line_count,
                    "max_lines": doc.max_lines,
                })
            }
        };
        Ok(Outcome::Now(value))
    }
    fn can_probe_codex_models(&self) -> bool {
        self.settings.can_probe_provider(Agent::CodexChat)
    }

    fn provider_model_entry(
        &self,
        agent: Agent,
        config: Option<Value>,
        error: Option<String>,
    ) -> Value {
        let cli_name = match agent {
            Agent::CodexChat => "codex",
            Agent::AntigravityChat => "antigravity",
            Agent::OpenCodeChat => "opencode",
            Agent::CodeBuddyChat => "codebuddy",
            Agent::PiChat => "pi",
        };
        let mut entry = json!({
            "agent": cli_name,
            "name": agent.name(),
            "enabled": self.settings.provider_enabled(agent),
            "available": self.settings.can_use_provider(agent),
            "cached": config.is_some(),
            "config": config,
        });
        if let Some(error) = error {
            entry["probe_error"] = json!(error);
        }
        entry
    }

    fn handle_cli_catalog(&self, refresh: bool, cx: &mut Context<Self>) -> Outcome {
        let library = &self.view.library;
        let global_bot_count = library.global_bots.len();
        let current = json!({
            "workspace_id": library.workspace().map(|w| &w.id),
            "session_id": library.session().map(|s| &s.slug),
            "group_id": library.active_group(),
        });
        let workspaces: Vec<Value> = library
            .workspaces()
            .map(|(p, w)| workspace_value(p, w))
            .collect();
        let codex_cached = if refresh {
            None
        } else {
            self.chats.cached_provider_config(library, Agent::CodexChat)
        };
        let other_entries: Vec<Value> = Agent::ALL
            .into_iter()
            .filter(|&a| a != Agent::CodexChat)
            .map(|a| {
                let cached = self.chats.cached_provider_config(library, a);
                self.provider_model_entry(a, cached, None)
            })
            .collect();
        let should_probe_codex = codex_cached.is_none() && self.can_probe_codex_models();
        if !should_probe_codex {
            let mut providers = Vec::with_capacity(Agent::ALL.len());
            providers.push(self.provider_model_entry(Agent::CodexChat, codex_cached, None));
            providers.extend(other_entries);
            return Outcome::Now(json!({
                "current": current,
                "global_bot_count": global_bot_count,
                "workspaces": workspaces,
                "providers": providers,
            }));
        }
        let codex_enabled = self.settings.provider_enabled(Agent::CodexChat);
        let codex_available = self.settings.can_use_provider(Agent::CodexChat);
        let probe = cx
            .background_executor()
            .spawn(async { codex_chat::probe_models() });
        Outcome::Background(cx.spawn(async move |this, cx| {
            let result = probe.await;
            let (config, probe_error) = match result {
                Ok(options) => {
                    let snapshot = acp_chat::cli::config_options_json(&options);
                    let _ = this.update(cx, |s, _| {
                        s.chats
                            .cache_provider_config(Agent::CodexChat, snapshot.clone());
                    });
                    (Some(snapshot), None)
                }
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            let mut codex_entry = json!({
                "agent": "codex",
                "name": Agent::CodexChat.name(),
                "enabled": codex_enabled,
                "available": codex_available,
                "cached": config.is_some(),
                "config": config,
            });
            if let Some(error) = probe_error {
                codex_entry["probe_error"] = json!(error);
            }
            let mut providers = Vec::with_capacity(other_entries.len() + 1);
            providers.push(codex_entry);
            providers.extend(other_entries);
            Ok(json!({
                "current": current,
                "global_bot_count": global_bot_count,
                "workspaces": workspaces,
                "providers": providers,
            }))
        }))
    }

    fn handle_cli_provider_models(
        &self,
        agent: Option<cli::ProviderName>,
        refresh: bool,
        cx: &mut Context<Self>,
    ) -> Outcome {
        let agents: Vec<Agent> = match agent {
            Some(provider) => vec![Agent::from(provider)],
            None => Agent::ALL.to_vec(),
        };
        let library = &self.view.library;
        let single = agent.is_some();
        let codex_requested = agents.contains(&Agent::CodexChat);
        let codex_cached = if refresh {
            None
        } else {
            self.chats.cached_provider_config(library, Agent::CodexChat)
        };
        if !(codex_requested && codex_cached.is_none() && self.can_probe_codex_models()) {
            let entries: Vec<Value> = agents
                .into_iter()
                .map(|a| {
                    let cached = if a == Agent::CodexChat {
                        codex_cached.clone()
                    } else {
                        self.chats.cached_provider_config(library, a)
                    };
                    self.provider_model_entry(a, cached, None)
                })
                .collect();
            return Outcome::Now(if single {
                entries.into_iter().next().unwrap_or(Value::Null)
            } else {
                json!(entries)
            });
        }
        let other_entries: Vec<Value> = agents
            .into_iter()
            .filter(|&a| a != Agent::CodexChat)
            .map(|a| {
                let cached = self.chats.cached_provider_config(library, a);
                self.provider_model_entry(a, cached, None)
            })
            .collect();
        let codex_enabled = self.settings.provider_enabled(Agent::CodexChat);
        let codex_available = self.settings.can_use_provider(Agent::CodexChat);
        let probe = cx
            .background_executor()
            .spawn(async { codex_chat::probe_models() });
        Outcome::Background(cx.spawn(async move |this, cx| {
            let result = probe.await;
            let (config, probe_error) = match result {
                Ok(options) => {
                    let snapshot = acp_chat::cli::config_options_json(&options);
                    let _ = this.update(cx, |s, _| {
                        s.chats
                            .cache_provider_config(Agent::CodexChat, snapshot.clone());
                    });
                    (Some(snapshot), None)
                }
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            let mut codex_entry = json!({
                "agent": "codex",
                "name": Agent::CodexChat.name(),
                "enabled": codex_enabled,
                "available": codex_available,
                "cached": config.is_some(),
                "config": config,
            });
            if let Some(error) = probe_error {
                codex_entry["probe_error"] = json!(error);
            }
            if single {
                Ok(codex_entry)
            } else {
                let mut all = Vec::with_capacity(other_entries.len() + 1);
                all.push(codex_entry);
                all.extend(other_entries);
                Ok(json!(all))
            }
        }))
    }
}

fn backend(command: Command) -> Outcome {
    Outcome::Backend(command, json!({"applied": true}), None)
}

fn bot_selection(value: &str, known: impl Fn(&str) -> bool) -> Result<Option<Vec<String>>> {
    match value.trim() {
        "all" => Ok(None),
        "none" => Ok(Some(Vec::new())),
        value => {
            let mut selected = Vec::new();
            for key in value.split(',').map(str::trim) {
                ensure!(known(key), "未知技能或工具组：{key}");
                if !selected.iter().any(|s| s == key) {
                    selected.push(key.to_owned());
                }
            }
            Ok(Some(selected))
        }
    }
}

pub(super) fn require_terminal_user(sender: Option<&str>, action: &str) -> Result<()> {
    ensure!(sender.is_none(), "{action}由用户在应用或普通终端中执行");
    Ok(())
}

fn project_value(project: &Project) -> Value {
    json!({"name": project.name(), "path": dunce::simplified(&project.dir), "git": project.is_git(),
        "workspace_ids": project.workspaces.iter().map(|w| &w.id).collect::<Vec<_>>()})
}

fn workspace_value(project: &Project, workspace: &WorkArea) -> Value {
    json!({"id": workspace.id, "name": workspace.name, "project": dunce::simplified(&project.dir),
        "directory": dunce::simplified(workspace.directory(project)), "worktree": workspace.worktree.as_deref().map(dunce::simplified),
        "scratch": project.scratch, "sessions": workspace.sessions.len().saturating_sub(workspace.groups.iter().map(|group|group.members.len()).sum()),"groups":workspace.groups.len()})
}

impl From<cli::ProviderName> for Agent {
    fn from(value: cli::ProviderName) -> Self {
        match value {
            cli::ProviderName::Antigravity => Self::AntigravityChat,
            cli::ProviderName::Codex => Self::CodexChat,
            cli::ProviderName::Opencode => Self::OpenCodeChat,
            cli::ProviderName::Codebuddy => Self::CodeBuddyChat,
            cli::ProviderName::Pi => Self::PiChat,
        }
    }
}
