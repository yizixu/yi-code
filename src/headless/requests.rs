use super::{session::ConfigJob, *};
use crate::{agent::Agent, session_messages, store::HelperResult};
use anyhow::bail;
use cli::{Command, Session as Action};
use serde_json::json;
use yi_session::ReplyOutcome;

impl Host {
    pub fn dispatch(&mut self, request: cli::Invocation) {
        let cli::Invocation {
            command,
            sender,
            reply,
            watch,
        } = request;
        if cli::background::is_host() && !command.background_capable() {
            let _ = reply.send(Err(anyhow::anyhow!("此命令需要打开 yi-code 窗口")));
            return;
        }
        let result = match command {
            Command::Bot { action } => self.bot(action, sender.as_deref()),
            Command::Memory { action } => self.memory(action, sender.as_deref()),
            Command::Schedule { action } => self.schedule(action, sender.as_deref()),
            Command::Group {
                action:
                    cli::Group::Member {
                        action:
                            cli::GroupMember::Config {
                                group_id,
                                member_slug,
                                options,
                            },
                    },
            } => {
                let target =
                    self.group_config_target(group_id, member_slug, options, sender.as_deref());
                return self.configure_request(target, sender, reply);
            }
            Command::Session {
                action: Action::Config { id, options },
            } => {
                let target = self.config_target(&id, options, sender.as_deref());
                return self.configure_request(target, sender, reply);
            }
            Command::Session {
                action: action @ Action::New { .. },
            } => match self.create(action, sender.as_deref()) {
                Ok((receipt, Some(chat))) => {
                    chat.config_job = Some(ConfigJob {
                        new_session: true,
                        receipt,
                        reply,
                        sender,
                    });
                    return;
                }
                Ok((receipt, None)) => Ok(receipt),
                Err(error) => Err(error),
            },
            Command::Group { action } => self.group(action, sender.as_deref()),
            Command::Session {
                action: Action::Archive { ids },
            } => self.archive(ids),
            Command::Session {
                action: Action::Watch { id },
            } => commands::watch_target(&self.store.library, &id, |task| self.provider_id(task))
                .and_then(|task| {
                    let client = watch.context("缺少会话订阅通道")?;
                    let initial = session::snapshot(task, self.chats.get(&task.slug), &self.queues);
                    Ok(self.watches.subscribe(&task.slug, client, initial))
                }),
            Command::Session { action } => self.session(action, sender.as_deref()),
            Command::Status => Ok(commands::status(&self.store.library, true, false)),
            Command::Catalog { refresh: false } => {
                let mut catalog = commands::catalog(&self.store.library);
                catalog["providers"] = self.providers(None);
                Ok(catalog)
            }
            Command::Provider {
                action:
                    cli::Provider::Models {
                        agent,
                        refresh: false,
                    },
            } => Ok(self.providers(agent)),
            Command::Project { action } => self.project(action),
            Command::Workspace { action } => self.workspace(action, sender.as_deref()),
            _ => Err(anyhow::anyhow!("此操作需要工作台窗口")),
        };
        let _ = reply.send(result);
    }

    fn providers(&self, agent: Option<cli::ProviderName>) -> Value {
        let entry = |agent| {
            let enabled = self.settings.providers.enabled(agent);
            let config =
                crate::session_config::provider_config(&self.store.library, agent, None, |slug| {
                    self.chats
                        .get(slug)
                        .filter(|chat| chat.core.phase != Phase::Offline)
                        .map(|chat| chat.config.snapshot())
                });
            commands::provider_entry(agent, enabled, enabled, config, None)
        };
        match agent {
            Some(name) => entry(name.into()),
            None => Value::Array(Agent::ALL.into_iter().map(entry).collect()),
        }
    }

    fn project(&mut self, action: cli::Project) -> Result<Value> {
        match action {
            cli::Project::List => Ok(Value::Array(
                self.store
                    .library
                    .projects
                    .iter()
                    .filter(|p| !p.scratch)
                    .map(commands::project_value)
                    .collect(),
            )),
            cli::Project::Add { path, name } => {
                self.store.add_with_name(&path, name)?;
                Ok(commands::project_value(
                    self.store.library.project().context("找不到项目")?,
                ))
            }
        }
    }

    fn workspace(&mut self, action: cli::Workspace, sender: Option<&str>) -> Result<Value> {
        let library = &self.store.library;
        let (project, area) = match action {
            cli::Workspace::List => {
                return Ok(Value::Array(
                    library
                        .workspaces()
                        .map(|(project, area)| commands::workspace_value(project, area))
                        .collect(),
                ));
            }
            cli::Workspace::Show { id } => library
                .workspaces()
                .find(|(_, area)| area.id == id)
                .context("找不到指定工作区")?,
            cli::Workspace::Create {
                project,
                name,
                new_worktree,
                worktree,
            } => {
                ensure!(
                    !new_worktree || sender.is_none(),
                    "创建 Git 工作树由用户在应用或普通终端中执行"
                );
                let (index, checkout) =
                    commands::workspace_target(library, &project, new_worktree, worktree)?;
                self.store.create_workspace(index, name, checkout)?;
                let library = &self.store.library;
                library
                    .project()
                    .zip(library.workspace())
                    .context("找不到新工作区")?
            }
            _ => bail!("此操作需要工作台窗口"),
        };
        Ok(commands::workspace_value(project, area))
    }

    pub(super) fn provider_id(&self, task: &Conversation) -> Option<String> {
        self.chats
            .get(&task.slug)
            .and_then(|chat| chat.provider_id.clone())
            .or_else(|| task.acp.as_ref().map(|session| session.id.0.to_string()))
    }

    pub(super) fn info(&self, task: &Conversation) -> commands::SessionInfo<'_> {
        let chat = self.chats.get(&task.slug);
        let queue_count = self.queues.get(&task.slug).map_or(0, |q| q.len());
        let status = session::status(task, chat, queue_count > 0);
        let updated_at = chat
            .and_then(|c| c.updated_at)
            .or_else(|| {
                crate::store::session_cache_modified_at(&self.store.session_cache_dir(), &task.slug)
            })
            .or_else(|| {
                if task.archived && task.helper_for.is_some() {
                    crate::store::HelperResult::modified_at(&self.dir, &task.slug)
                } else {
                    None
                }
            });
        commands::SessionInfo {
            core: chat.map(|chat| &chat.core),
            provider_id: self.provider_id(task),
            queue_count,
            status,
            updated_at,
            has_draft: self
                .handoff
                .desktop
                .get("drafts")
                .and_then(|drafts| drafts[&task.slug].as_str())
                .is_some_and(|s| !s.trim().is_empty()),
            error: chat.and_then(|chat| chat.turn.last_error.as_ref()),
        }
    }

    fn create(
        &mut self,
        action: Action,
        sender: Option<&str>,
    ) -> Result<(Value, Option<&mut Chat>)> {
        let Action::New {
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
            activate,
            standalone,
            notify,
            batch,
            allow_delegation,
            ..
        } = action
        else {
            unreachable!()
        };
        ensure!(!activate, "此命令需要打开 yi-code 窗口");
        let agent = Agent::from(agent);
        ensure!(self.settings.providers.enabled(agent), "供应商当前不可用");
        let configs = cli::collect_configs(model, effort, speed, permission, configs);
        if sender.is_some() {
            ensure!(
                !configs
                    .iter()
                    .any(|p| crate::session_config::is_permission_key(&p.key)),
                "切换权限模式由用户在应用或普通终端中执行"
            );
        }
        let source = sender.map(|id| {
            (
                id,
                self.chats
                    .get(id)
                    .is_some_and(|chat| chat.notification_turn),
            )
        });
        let launch = commands::session_launch(
            &self.store.library,
            source,
            &workspace,
            activate,
            allow_delegation,
            standalone,
            notify || batch.is_some(),
        )?;
        let callback = self.callback_request(sender, notify, batch)?;
        let slug = format!("chat-{}", Uuid::new_v4().simple());
        let (first, mut receipt) =
            commands::creation_receipt(&mut self.queues, &workspace, &slug, *message, callback)?;
        if let Err(error) = self
            .store
            .create_session(&workspace, slug.clone(), name, agent, launch)
        {
            if let Some(id) = first {
                self.queues.rollback_dispatch(&slug, id)?;
            }
            return Err(error);
        }
        let task = self
            .store
            .library
            .session_workspace(&slug)
            .context("找不到新建的会话")?
            .2;
        commands::finish_creation(&mut receipt, task);
        if let Err(error) = self.connect(&slug) {
            self.rollback(&slug)?;
            return Err(error);
        }
        let chat = self.chats.get_mut(&slug).unwrap();
        chat.send_on_connect = first.is_some();
        let defer = wait || !configs.is_empty();
        chat.configs = configs.into();
        Ok((receipt, defer.then_some(chat)))
    }

    pub(super) fn rollback(&mut self, slug: &str) -> Result<()> {
        if let Some(message) = self.queues.get(slug).and_then(|q| q.front()) {
            self.queues.rollback_dispatch(slug, message.id)?;
        }
        self.chats.remove(slug);
        self.store.delete_session(slug)
    }

    pub fn fail(&mut self, slug: &str, error: anyhow::Error) {
        let chat = self.chats.get_mut(slug).unwrap();
        if let Some(job) = chat.config_job.take() {
            if !job.new_session {
                chat.reset_configuration();
                let _ = job.reply.send(Err(error));
                return;
            }
            let error = match self.rollback(slug) {
                Ok(()) => error,
                Err(cleanup) => error.context(format!("清理新会话失败：{cleanup:#}")),
            };
            let _ = job.reply.send(Err(error));
        } else if chat.core.phase != Phase::Offline {
            let message = format!("{error:#}");
            chat.rejoining = false;
            chat.turn.last_error = Some(message.clone());
            chat.core
                .finish(chat.turn.replies(), ReplyOutcome::Disconnected(message));
        }
    }

    fn configure_request(
        &mut self,
        target: Result<String>,
        sender: Option<String>,
        reply: tokio::sync::oneshot::Sender<Result<Value>>,
    ) {
        let slug = match target {
            Ok(slug) => slug,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };

        let chat = self.chats.get_mut(&slug).unwrap();
        chat.config_job = Some(ConfigJob {
            new_session: false,
            sender,
            reply,
            receipt: json!({"accepted":true,"session_id":slug}),
        });
        if !chat.starting() {
            match chat.configure() {
                Ok(true) => {}
                Ok(false) => chat.finish_configuration(self.queues.get(&slug).is_some()),
                Err(error) => self.fail(&slug, error),
            }
        }
    }

    fn config_target(
        &mut self,
        id: &str,
        options: cli::ConfigOptions,
        sender: Option<&str>,
    ) -> Result<String> {
        let slug =
            commands::resolve_session(&self.store.library, id, |task| self.provider_id(task))?;
        ensure!(
            !self.available(&slug)?.is_group_member(),
            "群成员会话请通过 group 命令访问"
        );
        let chat = self.chats.get_mut(&slug).context("请先连接会话")?;
        chat.prepare_config(options, sender)?;
        Ok(slug)
    }

    fn session(&mut self, action: Action, sender: Option<&str>) -> Result<Value> {
        let id = match &action {
            Action::BatchClose { batch } => {
                return self
                    .queues
                    .close_batch(sender.context("收批需要 yi-code 托管会话身份")?, batch);
            }
            Action::List { .. } => {
                return commands::list(&self.store.library, action, |task| self.info(task));
            }
            Action::Read { id, .. }
            | Action::Approve { id, .. }
            | Action::Answer { id, .. }
            | Action::Steer { id, .. }
            | Action::Restore { id }
            | Action::Delete { id, .. }
            | Action::MarkRead { id }
            | Action::Show { id }
            | Action::Send { id, .. }
            | Action::Wait { id, .. }
            | Action::Queue { id }
            | Action::Connect { id }
            | Action::Cancel { id, .. }
            | Action::Resume { id }
            | Action::Dequeue { id, .. }
            | Action::MoveToFront { id, .. } => id,
            _ => bail!("此命令需要打开 yi-code 窗口"),
        };
        let slug =
            commands::resolve_session(&self.store.library, id, |task| self.provider_id(task))?;
        let (_, area, task) = self
            .store
            .library
            .session_workspace(&slug)
            .context("找不到会话")?;
        ensure!(!task.is_group_member(), "群成员会话请通过 group 命令访问");
        match action {
            Action::Show { .. } => {
                let config = self.chats.get(&slug).map(|chat| chat.config.snapshot());
                return Ok(self.info(task).value(task, &area.id, config));
            }
            Action::Restore { .. } => return self.restore(&slug),
            Action::Delete { confirm, .. } => return self.delete(&slug, sender, confirm),
            Action::MarkRead { .. } => {
                ensure!(sender.is_none(), "标记会话已读由用户在应用或普通终端中执行");
                ensure!(!task.archived, "会话已归档");
                let cleared = self
                    .chats
                    .get_mut(&slug)
                    .is_some_and(|chat| std::mem::take(&mut chat.unread));
                return Ok(json!({"id":slug,"status":self.info(task).status,"cleared":cleared}));
            }
            Action::Wait { message, .. } if task.archived && task.helper_for.is_some() => {
                return HelperResult::load(&self.dir, &slug)?
                    .replies
                    .remove(&message)
                    .with_context(|| format!("此会话中找不到消息 {message}"));
            }
            Action::Read {
                limit,
                since,
                search,
                ..
            } => {
                let cutoff = since
                    .as_deref()
                    .map(|raw| cli::parse_since_cutoff(raw, chrono::Local::now()))
                    .transpose()?;
                if task.archived && task.helper_for.is_some() {
                    let saved = HelperResult::load(&self.dir, &slug)?;
                    return Ok(Value::Array(session_messages::filter_saved_messages(
                        saved.messages,
                        limit,
                        cutoff,
                        search.as_deref(),
                    )));
                }
                if let Some(chat) = self.chats.get(&slug) {
                    ensure!(!chat.core.phase.is_opening(), "会话正在连接或加载历史");
                    return Ok(Value::Array(chat.search_messages(
                        limit,
                        cutoff,
                        search.as_deref(),
                    )));
                }
                return session_messages::read_cached_messages(
                    &self.store.session_cache_dir(),
                    &slug,
                    task.acp.as_ref().map(|s| &s.id),
                    limit,
                    cutoff,
                    search.as_deref(),
                )
                .context(if task.archived {
                    "会话已归档"
                } else {
                    "请先连接会话"
                });
            }
            _ => {}
        }
        let draft = task.can_configure();
        self.available(&slug)?;
        let chat = self.chats.get(&slug);
        ensure!(
            !chat.is_some_and(|chat| chat.config_job.is_some()),
            "会话正在配置中"
        );
        match action {
            Action::Wait { message, .. } => {
                if let Some(status) = chat.and_then(|c| c.core.reply_status(&slug, message)) {
                    return Ok(status);
                }
                if let Some(chat) = chat {
                    chat.check_connection()?;
                }
                commands::queued_status(
                    &self.queues,
                    &slug,
                    message,
                    chat.map_or("queued", |c| c.status(true)),
                )
            }
            Action::Send {
                message,
                notify,
                batch,
                ..
            } => {
                let mut callback = self.callback_request(sender, notify, batch)?;
                let (text, attachments) =
                    commands::outgoing_message(&self.store.library, sender, &slug, *message)?;
                let chat = self.connect(&slug)?;
                if let Some(callback) = &mut callback {
                    callback.resume = !chat.core.phase.is_running();
                }
                let empty = self.queues.get(&slug).is_none();
                ensure!(!draft || empty, "该临时会话已有待发任务");
                let (message, mut receipt) =
                    self.queues.dispatch(&slug, text, attachments, callback)?;
                if draft && let Err(error) = self.store.commit_draft(&slug, None) {
                    self.queues.rollback_dispatch(&slug, message)?;
                    return Err(error);
                }
                let chat = self.chats.get_mut(&slug).unwrap();
                if empty && let Err(error) = chat.resume(&slug, &mut self.queues) {
                    self.queues.rollback_dispatch(&slug, message)?;
                    return Err(error);
                }
                if chat.core.replies.contains(message) {
                    receipt["state"] = json!("submitted");
                }
                receipt["status"] = json!(chat.status(self.queues.get(&slug).is_some()));
                receipt["config"] = chat.config.snapshot();
                Ok(receipt)
            }
            Action::Queue { .. } => Ok(self
                .queues
                .get(&slug)
                .map_or(json!([]), |queue| json!(queue))),
            Action::Dequeue { message, .. } => {
                self.queues.remove(&slug, message)?;
                Ok(json!({"message_id":message}))
            }
            Action::MoveToFront { message, .. } => {
                self.queues.move_message(&slug, message, 0)?;
                Ok(json!({"message_id":message}))
            }
            Action::Steer { message, .. } => {
                self.chats.get_mut(&slug).context("会话尚未连接")?.steer(
                    &slug,
                    &mut self.queues,
                    message,
                )?;
                Ok(json!({"message_id":message,"accepted":true}))
            }
            Action::Connect { .. } => {
                self.connect(&slug)?;
                Ok(json!({"accepted":true}))
            }
            Action::Cancel { message, .. } => {
                let chat = self.chats.get_mut(&slug).context("会话尚未连接")?;
                chat.core.check_cancel(message)?;
                chat.cancel()?;
                Ok(json!({"accepted":true}))
            }
            Action::Approve { .. } | Action::Answer { .. } => {
                let chat = self.chats.get_mut(&slug).context("会话尚未连接")?;
                commands::respond(&mut chat.core, sender, action)
            }
            Action::Resume { .. } => {
                if self.queues.get(&slug).is_some() {
                    self.connect(&slug)?;
                    self.chats
                        .get_mut(&slug)
                        .unwrap()
                        .resume(&slug, &mut self.queues)?;
                }
                Ok(json!({"accepted":true}))
            }
            _ => unreachable!(),
        }
    }
}
