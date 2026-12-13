use super::*;
use crate::{
    codex_chat,
    store::{Bot, Project, WorkArea},
};
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use std::{collections::VecDeque, path::Path};
use yi_code::cli::{self, Command as Request, ConfigPair};

mod workspace_ops;
type Reply = tokio::sync::oneshot::Sender<Result<Value>>;

pub(super) struct CliSessionSetup {
    pub(super) slug: String,
    pub(super) workspace_id: String,
    pub(super) sender: Option<String>,
    pub(super) configs: Vec<ConfigPair>,
    pub(super) first_message_id: Option<Uuid>,
}

pub(super) struct Pending {
    reply: Reply,
    value: Value,
    setup: Option<Box<CliSessionSetup>>,
}

impl Pending {
    pub(super) fn defers_open(&self) -> bool {
        self.setup.is_some()
    }
}

enum Outcome {
    Now(Value),
    Backend(Command, Value, Option<Box<CliSessionSetup>>),
    Background(Task<Result<Value>>),
    Deferred(tokio::sync::oneshot::Receiver<Result<Value>>),
}

impl Workspace {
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
        self.cli_dir = Some(dir);
        cx.spawn_in(w, async move |this, cx| {
            while let Ok(request) = rx.recv().await {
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
                    Command::RunBot(_, _, id, _)
                    | Command::CreateSession(_, id, ..)
                    | Command::CommitCliDraft(id) => Some(id.clone()),
                    _ => None,
                };
                self.run(command, cx);
                if self.pending_command.is_some() {
                    self.pending_cli = Some(Pending {
                        reply,
                        value,
                        setup,
                    });
                } else {
                    if let Some(id) = launch_id {
                        self.discard_first_prompt(&id);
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
        if let Some(error) = error {
            let _ = pending.reply.send(Err(anyhow::Error::msg(error)));
            return;
        }
        if let Some(setup) = pending.setup {
            let slug = setup.slug.clone();
            self.chats.start_cli_config_job(
                &slug,
                acp_chat::cli::CliConfigJob {
                    workspace_id: setup.workspace_id,
                    sender: setup.sender,
                    pending: VecDeque::from(setup.configs),
                    reply: pending.reply,
                    first_message_id: setup.first_message_id,
                    from_new: true,
                },
            );
            self.open_chat(&slug, w, cx);
            if self.chats.session_offline(&slug) {
                self.chats.fail_cli_job(&slug, "无法启动会话连接");
            } else {
                self.chats.drive_cli_job(&slug);
            }
            return;
        }
        let value = match command {
            Command::Add(_) => self
                .view
                .library
                .project()
                .map_or(pending.value, project_value),
            Command::NewWorkspace(..) => self
                .view
                .library
                .project()
                .zip(self.view.library.workspace())
                .map_or(pending.value, |(p, w)| workspace_value(p, w)),
            _ => pending.value,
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
            Request::Status => Outcome::Now(json!({
                "project": library.project().map(project_value),
                "workspace_id": library.workspace().map(|workspace| &workspace.id),
                "session_id": library.session().map(|session| &session.slug),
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
            Request::Session { action } => return self.handle_cli_session(action, sender, w, cx),
            Request::Bot { action } => return self.handle_cli_bot(action, sender),
            Request::Git { action } => return self.handle_cli_git(action, sender, cx),
            Request::File { action } => return self.handle_cli_file(action, sender, w, cx),
            Request::Editor { action } => return self.handle_cli_editor(action, sender, cx),
            other => {
                self.cli_available()?;
                match other {
                    Request::Refresh => backend(Command::Refresh),
                    Request::Project {
                        action: Project::Add { path },
                    } => backend(Command::Add(path)),
                    Request::Workspace { action } => self.handle_cli_workspace(action, sender)?,
                    Request::Terminal { action } => {
                        Outcome::Now(self.cli_terminal(action, sender, cx)?)
                    }
                    Request::Settings { action } => Outcome::Now(self.cli_settings(action, w, cx)?),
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
            S::List {
                workspace,
                archived,
            } => {
                if let Some(id) = &workspace {
                    self.cli_workspace(id)?;
                }
                let sessions = library
                    .workspaces()
                    .filter(|(_, w)| workspace.as_ref().is_none_or(|id| &w.id == id))
                    .flat_map(|(_, workspace)| {
                        workspace
                            .sessions
                            .iter()
                            .filter(move |task| archived || !task.archived)
                            .map(|task| self.chats.cli_session(task, &workspace.id))
                    })
                    .collect::<Vec<_>>();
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
                let slug = format!("chat-{}", Uuid::new_v4().simple());
                let first_message_id = if let Some(text) = text {
                    ensure!(!text.trim().is_empty(), "消息内容为空");
                    Some(self.chats.queue_first_prompt(&slug, text)?)
                } else {
                    None
                };
                let value = json!({"session_id": slug, "workspace_id": workspace});
                let setup = (!pairs.is_empty() || wait).then(|| {
                    Box::new(CliSessionSetup {
                        slug: slug.clone(),
                        workspace_id: workspace.clone(),
                        sender: sender.map(str::to_owned),
                        configs: pairs,
                        first_message_id,
                    })
                });
                return Ok(Outcome::Backend(
                    Command::CreateSession(workspace, slug, name, agent, activate),
                    value,
                    setup,
                ));
            }
            S::Show { ref id }
            | S::Read { ref id, .. }
            | S::Wait { ref id, .. }
            | S::Connect { ref id }
            | S::Open { ref id }
            | S::Close { ref id }
            | S::Archive { ref id }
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
        let (_, workspace, session) = library.session_workspace(&id).context("找不到指定会话")?;
        match &action {
            S::Show { .. } => {
                return Ok(Outcome::Now(
                    self.chats.cli_session_details(session, &workspace.id),
                ));
            }
            S::Read { limit, .. } => return Ok(Outcome::Now(self.chats.cli_read(&id, *limit)?)),
            S::Wait { message, .. } => {
                ensure!(!session.archived, "会话已归档");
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
            S::Archive { .. } => backend(Command::Archive(id, true)),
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
            S::Send { text, .. } => {
                ensure_ready()?;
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
                if session.draft {
                    let message = self.chats.queue_first_prompt(&id, text)?;
                    let value = json!({"session_id": id, "message_id": message, "state": "queued"});
                    Outcome::Backend(Command::CommitCliDraft(id), value, None)
                } else {
                    Outcome::Now(self.cli_send(&id, text, window, cx)?)
                }
            }
            S::Dequeue { message, .. } => Outcome::Now(self.chats.cli_dequeue(&id, message)?),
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
            S::Config {
                args,
                model,
                effort,
                speed,
                permission,
                configs,
                ..
            } => {
                ensure_ready()?;
                let pairs =
                    cli::resolve_config_args(args, model, effort, speed, permission, configs)?;
                if pairs
                    .iter()
                    .any(|pair| acp_chat::cli::is_permission_key(&pair.key))
                {
                    require_terminal_user(sender, "切换权限模式")?;
                }
                Outcome::Deferred(
                    self.chats
                        .cli_config_batch(&id, &workspace.id, pairs, sender)?,
                )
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

    fn handle_cli_bot(&mut self, action: cli::Bot, sender: Option<&str>) -> Result<Outcome> {
        use cli::Bot as B;
        Ok(match action {
            B::List { workspace } => Outcome::Now(json!(self.cli_workspace(&workspace)?.1.bots)),
            B::Show { workspace, id } => Outcome::Now(json!(
                self.cli_workspace(&workspace)?
                    .1
                    .bot(id)
                    .context("找不到指定 Bot")?
            )),
            B::Save {
                workspace,
                id,
                name,
                agent,
                text,
                ..
            } => {
                self.cli_available()?;
                self.view
                    .library
                    .project_workspace(&workspace)
                    .context("找不到项目工作区")?;
                let id = id.unwrap_or_else(Uuid::new_v4);
                let bot = Bot {
                    id,
                    name,
                    agent: agent.into(),
                    prompt: text.context("任务内容为空")?,
                };
                Outcome::Backend(
                    Command::SaveBot(workspace, bot),
                    json!({"bot_id": id}),
                    None,
                )
            }
            B::Delete {
                workspace,
                id,
                confirm,
            } => {
                self.cli_available()?;
                require_terminal_user(sender, "删除 Bot")?;
                ensure!(confirm, "请使用 --confirm 确认删除 Bot");
                backend(Command::DeleteBot(workspace, id))
            }
            B::Run {
                workspace,
                id,
                activate,
            } => {
                self.cli_available()?;
                let bot = self
                    .cli_workspace(&workspace)?
                    .1
                    .bot(id)
                    .context("找不到指定 Bot")?;
                ensure!(
                    self.settings.can_use_provider(bot.agent),
                    "供应商当前不可用"
                );
                let slug = format!("bot-{}", Uuid::new_v4().simple());
                self.chats.queue_first_prompt(&slug, bot.prompt.clone())?;
                let value = json!({"session_id": slug, "workspace_id": workspace});
                Outcome::Backend(Command::RunBot(workspace, id, slug, activate), value, None)
            }
        })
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
        let current = json!({
            "workspace_id": library.workspace().map(|w| &w.id),
            "session_id": library.session().map(|s| &s.slug),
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
        let agy_cached = self
            .chats
            .cached_provider_config(library, Agent::AntigravityChat);
        let should_probe_codex = codex_cached.is_none() && self.can_probe_codex_models();
        if !should_probe_codex {
            let providers = vec![
                self.provider_model_entry(Agent::CodexChat, codex_cached, None),
                self.provider_model_entry(Agent::AntigravityChat, agy_cached, None),
            ];
            return Outcome::Now(json!({
                "current": current,
                "workspaces": workspaces,
                "providers": providers,
            }));
        }
        let agy_entry = self.provider_model_entry(Agent::AntigravityChat, agy_cached, None);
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
            Ok(json!({
                "current": current,
                "workspaces": workspaces,
                "providers": [codex_entry, agy_entry],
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
            None => vec![Agent::CodexChat, Agent::AntigravityChat],
        };
        let library = &self.view.library;
        let single = agent.is_some();
        let codex_requested = agents.contains(&Agent::CodexChat);
        let codex_cached = if refresh {
            None
        } else {
            self.chats.cached_provider_config(library, Agent::CodexChat)
        };
        let agy_cached = self
            .chats
            .cached_provider_config(library, Agent::AntigravityChat);
        if !(codex_requested && codex_cached.is_none() && self.can_probe_codex_models()) {
            let entries: Vec<Value> = agents
                .into_iter()
                .map(|a| {
                    let cached = match a {
                        Agent::CodexChat => codex_cached.clone(),
                        Agent::AntigravityChat => agy_cached.clone(),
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
        let agy_entry = self.provider_model_entry(Agent::AntigravityChat, agy_cached, None);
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
                Ok(json!([codex_entry, agy_entry]))
            }
        }))
    }
}

fn backend(command: Command) -> Outcome {
    Outcome::Backend(command, json!({"applied": true}), None)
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
        "scratch": project.scratch, "bots": workspace.bots.len(), "sessions": workspace.sessions.len()})
}

impl From<cli::ProviderName> for Agent {
    fn from(value: cli::ProviderName) -> Self {
        match value {
            cli::ProviderName::Antigravity => Self::AntigravityChat,
            cli::ProviderName::Codex => Self::CodexChat,
        }
    }
}
