use super::*;
pub(super) use crate::bot_commands::require_terminal_user;
use crate::{
    bot_commands::{self, BotCommand},
    codex_chat,
    session_commands::{self, project_value, workspace_value},
    store::{CallbackRequest, Project, WorkArea},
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
    pub(super) fn reconnecting_sessions(&self) -> bool {
        self.ui_state
            .background_sessions
            .keys()
            .any(|slug| !self.chats.session_offline(slug))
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
        crate::mobile_gateway::start(&dir, cx);
        self.cli_dir = Some(dir);
        cx.observe_self(|s, cx| {
            if s.watch_update_pending || s.session_watches.is_empty() {
                return;
            }
            s.watch_update_pending = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(yi_session::watch::UPDATE_INTERVAL)
                    .await;
                let _ = this.update(cx, |s, _| {
                    s.watch_update_pending = false;
                    s.publish_sessions();
                });
            })
            .detach();
        })
        .detach();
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
                            || s.reconnecting_sessions()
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

    pub(super) fn publish_sessions(&mut self) {
        self.session_watches.publish(|slug| {
            let (_, _, task) = self.view.library.session_workspace(slug)?;
            if task.archived {
                return None;
            }
            self.chats.session_snapshot(task).ok()
        });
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
            watch,
        } = invocation;
        if let Request::Session {
            action: cli::Session::Watch { id },
        } = command
        {
            let result = session_commands::watch_target(&self.view.library, &id, |task| {
                self.chats.session_id(task)
            })
            .and_then(|task| {
                let client = watch.context("缺少会话订阅通道")?;
                let initial = self.chats.session_snapshot(task)?;
                Ok(self.session_watches.subscribe(&task.slug, client, initial))
            });
            let _ = reply.send(result);
            return;
        }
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
            session_commands::finish_creation(&mut value, session);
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
        let library = &self.view.library;
        let result = match command {
            Request::Status => Outcome::Now(session_commands::status(
                library,
                false,
                self.pending_command.is_some(),
            )),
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
                let (index, checkout) =
                    session_commands::workspace_target(library, &project, new_worktree, worktree)?;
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
        session_commands::resolve_session(&self.view.library, id, |task| {
            self.chats.session_id(task)
        })
    }

    fn cli_archive_sessions(&self, ids: Vec<String>, cx: &App) -> Result<Outcome> {
        self.cli_available()?;
        let (archived, receipt) = crate::session_archive::collect(
            &self.view.library,
            ids,
            |task| self.chats.session_id(task),
            |task| self.session_archive_blocker(&task.slug, cx),
        )?;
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
        session_commands::callback_request(
            &self.view.library,
            sender,
            notify,
            batch,
            sender.is_some_and(|source| self.chats.notification_turn(source)),
        )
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
            list @ S::List { .. } => {
                return Ok(Outcome::Now(session_commands::list(
                    library,
                    list,
                    |task| self.session_info(task, cx),
                )?));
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
                message,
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
                let launch = session_commands::session_launch(
                    &self.view.library,
                    sender.map(|id| (id, self.chats.notification_turn(id))),
                    &workspace,
                    activate,
                    allow_delegation,
                    standalone,
                    has_callback,
                )?;
                let slug = format!("chat-{}", Uuid::new_v4().simple());
                let callback = self.callback_request(sender, notify, batch)?;
                let (first_message_id, value) = session_commands::creation_receipt(
                    self.chats.message_queues()?,
                    &workspace,
                    &slug,
                    *message,
                    callback,
                )?;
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
            S::Watch { .. } => unreachable!("订阅已在命令入口处理"),
            S::Show { ref id }
            | S::Read { ref id, .. }
            | S::Wait { ref id, .. }
            | S::Connect { ref id }
            | S::MarkRead { ref id }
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
            | S::Cancel { ref id, .. }
            | S::Config { ref id, .. }
            | S::Answer { ref id, .. }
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
                S::Read {
                    limit,
                    since,
                    search,
                    ..
                } => {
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
                                    search.as_deref(),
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
                                    search.as_deref(),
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
            S::Read {
                limit,
                since,
                search,
                ..
            } => {
                let cutoff = since
                    .as_deref()
                    .map(|raw| cli::parse_since_cutoff(raw, chrono::Local::now()))
                    .transpose()?;
                if let Some(messages) =
                    self.chats
                        .cli_read_loaded(&id, *limit, cutoff, search.as_deref())?
                {
                    return Ok(Outcome::Now(messages));
                }
                let limit = *limit;
                let search = search.clone();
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
                                search.as_deref(),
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
            S::MarkRead { .. } => {
                require_terminal_user(sender, "标记会话已读")?;
                ensure!(!session.archived, "会话已归档");
                let cleared = self.chats.clear_unread(&id);
                self.notices.mark_read_for_session(&id);
                crate::notify::clear_session_toasts(&id);
                let status = self
                    .view
                    .library
                    .session_workspace(&id)
                    .map_or("offline", |(_, _, session)| {
                        self.chats.session_status_str(session)
                    });
                cx.notify();
                return Ok(Outcome::Now(json!({
                    "id": id,
                    "status": status,
                    "cleared": cleared,
                })));
            }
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
                message,
                notify,
                batch,
                ..
            } => {
                ensure_ready()?;
                let callback = self.callback_request(sender, notify, batch)?;
                let (text, attachments) =
                    session_commands::outgoing_message(library, sender, &id, *message)?;
                if sender.is_none() {
                    self.chats.clear_unread(&id);
                    self.notices.mark_read_for_session(&id);
                    crate::notify::clear_session_toasts(&id);
                }
                if session.can_configure() {
                    ensure!(
                        self.chats.message_queues()?.get(&id).is_none(),
                        "该临时会话已有待发任务"
                    );
                    let (_, value) =
                        self.chats
                            .message_queues()?
                            .dispatch(&id, text, attachments, callback)?;
                    Outcome::Backend(Command::CommitCliDraft(id), value, None)
                } else {
                    Outcome::Now(self.cli_send(&id, text, attachments, callback, window, cx)?)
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
                let agent = self
                    .view
                    .library
                    .sessions()
                    .find(|s| s.slug == id)
                    .map(|s| s.agent)
                    .context("找不到指定会话")?;
                let receipt = self.chats.cli_steer(&id, agent, message)?;
                self.sync_antigravity_subagents(&id, cx);
                Outcome::Now(receipt)
            }
            S::Resume { .. } => {
                ensure_ready()?;
                self.resume_cli_queue(&id, window, cx);
                Outcome::Now(json!({"accepted": true}))
            }
            S::Cancel { message, .. } => Outcome::Now(self.chats.cli_cancel(&id, message)?),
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
            S::Approve { .. } | S::Answer { .. } => {
                ensure!(!session.archived, "会话已归档");
                Outcome::Now(self.chats.cli_respond(&id, sender, action)?)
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
        if !matches!(action, cli::Bot::List | cli::Bot::Show { .. }) {
            self.cli_available()?;
        }
        let library = &self.view.library;
        let notification_turn = sender.is_some_and(|id| self.chats.notification_turn(id));
        let command = bot_commands::prepare_bot(
            library,
            &self.ui_state_dir,
            action,
            sender,
            notification_turn,
        )?;
        Ok(match command {
            BotCommand::Now(value) => Outcome::Now(value),
            BotCommand::Save(bot, value) => {
                self.validate_bot_change(&bot)?;
                Outcome::Backend(Command::SaveGlobalBot(bot), value, None)
            }
            BotCommand::Delete(id) => backend(Command::DeleteGlobalBot(id)),
            BotCommand::Run {
                workspace,
                id,
                launch,
                notify,
                batch,
            } => {
                let callback = self.callback_request(sender, notify, batch)?;
                let (slug, _, value) = bot_commands::dispatch_bot(
                    library,
                    self.chats.message_queues()?,
                    &workspace,
                    id,
                    callback,
                    |agent| self.settings.can_use_provider(agent),
                )?;
                Outcome::Backend(
                    Command::RunGlobalBot(workspace, id, slug, launch),
                    value,
                    None,
                )
            }
        })
    }

    fn handle_cli_memory(
        &mut self,
        action: cli::Memory,
        sender: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        let editing = !matches!(action, cli::Memory::Targets | cli::Memory::List { .. });
        let value = bot_commands::memory(&self.view.library, &self.ui_state_dir, action, sender)?;
        if editing {
            cx.notify();
        }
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
        session_commands::provider_entry(
            agent,
            self.settings.provider_enabled(agent),
            self.settings.can_use_provider(agent),
            config,
            error,
        )
    }

    fn handle_cli_catalog(&self, refresh: bool, cx: &mut Context<Self>) -> Outcome {
        let library = &self.view.library;
        let mut catalog = session_commands::catalog(library);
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
            catalog["providers"] = Value::Array(providers);
            return Outcome::Now(catalog);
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
            let codex_entry = session_commands::provider_entry(
                Agent::CodexChat,
                codex_enabled,
                codex_available,
                config,
                probe_error,
            );
            let mut providers = Vec::with_capacity(other_entries.len() + 1);
            providers.push(codex_entry);
            providers.extend(other_entries);
            catalog["providers"] = Value::Array(providers);
            Ok(catalog)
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
            let codex_entry = session_commands::provider_entry(
                Agent::CodexChat,
                codex_enabled,
                codex_available,
                config,
                probe_error,
            );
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
