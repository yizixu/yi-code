use super::{session::ConfigJob, *};
use crate::{agent::Agent, session_messages, store::HelperResult};
use anyhow::bail;
use cli::{Command, Session as Action};
use serde_json::json;
use yi_session::ErrorCode;
use yi_session::ReplyOutcome;

fn provider_id(chats: &HashMap<String, Chat>, task: &Conversation) -> Option<String> {
    chats
        .get(&task.slug)
        .and_then(|chat| chat.provider_id.clone())
        .or_else(|| task.acp.as_ref().map(|session| session.id.0.to_string()))
}

impl Host {
    pub fn dispatch(&mut self, request: cli::Invocation) {
        let cli::Invocation {
            command,
            sender,
            reply,
            watch,
        } = request;
        if cli::background::is_host() && !command.background_capable() {
            let _ = reply.send(Err(anyhow::anyhow!(ErrorCode::Unsupported.message(t(
                "This command requires opening the yi-code window",
                "此命令需要打开 yi-code 窗口"
            )))));
            return;
        }
        let result = match command {
            Command::Bot { action } => self.bot(action, sender.as_deref()),
            Command::Memory { action } => self.memory(action, sender.as_deref()),
            Command::Schedule { action } => self.schedule(action, sender.as_deref()),
            Command::Flow { action } => self.flow(action, sender.as_deref()),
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
            Command::Group {
                action:
                    cli::Group::Member {
                        action:
                            cli::GroupMember::Approve {
                                group_id,
                                member_slug,
                                request,
                                option,
                                confirm,
                            },
                    },
            } => self.approve_group_member(
                group_id,
                member_slug,
                request,
                option,
                confirm,
                sender.as_deref(),
            ),
            Command::Group { action } => self.group(action, sender.as_deref()),
            Command::Session {
                action: Action::Archive { ids },
            } => self.archive(ids),
            Command::Session {
                action:
                    action @ (Action::Watch { .. }
                    | Action::WatchGroup { .. }
                    | Action::WatchList { .. }),
            } => {
                let library = &self.store.library;
                let chats = &self.chats;
                commands::subscribe(
                    &mut self.watches,
                    watch,
                    action,
                    library,
                    |task| provider_id(chats, task),
                    |topic| {
                        session::watch_snapshot(
                            topic,
                            library,
                            chats,
                            &self.queues,
                            self.settings.providers,
                        )
                    },
                )
            }
            Command::Session { action } => self.session(action, sender.as_deref()),
            Command::Status => Ok(commands::status(&self.store.library, true, false)),
            Command::Catalog { refresh } => return self.catalog(refresh, reply),
            Command::Provider { action } => return self.provider(action, sender.as_deref(), reply),
            Command::Settings { action } => {
                self.settings.command(&self.dir, action, sender.as_deref())
            }
            Command::Script { action } => self.script(action, sender.as_deref()),
            Command::Git { action } => match crate::workspace::git_operation(
                &self.store.library,
                action,
                sender.as_deref(),
            ) {
                Err(error) => Err(error),
                Ok(work) => {
                    tokio::task::spawn_blocking(move || {
                        let _ = reply.send(work());
                    });
                    return;
                }
            },
            Command::Project { action } => self.project(action),
            Command::Workspace { action } => self.workspace(action, sender.as_deref()),
            _ => Err(anyhow::anyhow!(ErrorCode::Unsupported.message(t(
                "This action requires the workbench window",
                "此操作需要工作台窗口"
            )))),
        };
        let _ = reply.send(result);
    }

    fn flow(&self, action: cli::Flow, sender: Option<&str>) -> Result<Value> {
        use crate::flowchart;
        let workspace_filter = match &action {
            cli::Flow::Read { workspace, .. }
            | cli::Flow::Write { workspace, .. }
            | cli::Flow::Select { workspace, .. }
            | cli::Flow::Delete { workspace, .. }
            | cli::Flow::Baseline { workspace } => workspace.as_deref(),
        };
        let (workspace_id, dir) =
            flowchart::resolve_flow_workspace(&self.store.library, workspace_filter, sender)?;
        let dir_store = flowchart::flowcharts_dir(&self.dir);
        let filename = flowchart::flowchart_file_name(&dir);
        let path = dir_store.join(&filename);
        let mut value = match action {
            cli::Flow::Read {
                page, changes_only, ..
            } => {
                let doc = flowchart::Document::load(&path)?;
                flowchart::Document::snapshot_json(
                    doc.as_ref().map(|d| (d, false)),
                    &workspace_id,
                    page.as_deref(),
                    changes_only,
                )?
            }
            cli::Flow::Write {
                name,
                source,
                text,
                replace,
                ..
            } => {
                let raw = text.unwrap_or_default();
                let pages = flowchart::parse_flow_input(&raw, name.as_deref(), source.as_deref())?;
                let mut doc =
                    flowchart::Document::load(&path)?.unwrap_or_else(|| flowchart::Document {
                        pages: Vec::new(),
                        active: 0,
                        baseline_pages: Vec::new(),
                    });
                doc.apply_write(false, pages, replace);
                doc.save(&dir_store, &filename)?;
                flowchart::Document::snapshot_json(Some((&doc, false)), &workspace_id, None, false)?
            }
            cli::Flow::Select { page, .. } => {
                let mut doc = flowchart::Document::load(&path)?.context(t(
                    "No saved flowchart for this workspace",
                    "当前工作区暂无已保存的流程图",
                ))?;
                if let Some(target) = page.as_deref() {
                    doc.select_page(target)?;
                    doc.save(&dir_store, &filename)?;
                }
                flowchart::Document::snapshot_json(Some((&doc, false)), &workspace_id, None, false)?
            }
            cli::Flow::Delete { page, all, .. } => {
                let Some(mut doc) = flowchart::Document::load(&path)? else {
                    return Ok(json!({
                        "workspace_id": workspace_id,
                        "deleted": false,
                        "remaining": 0,
                        "panel_opened": false,
                    }));
                };
                let remaining = doc.delete_page(page.as_deref(), all)?;
                if remaining {
                    doc.save(&dir_store, &filename)?;
                    json!({
                        "workspace_id": workspace_id,
                        "deleted": true,
                        "remaining": doc.pages.len(),
                        "active_page": doc.page().name,
                        "panel_opened": false,
                    })
                } else {
                    let _ = std::fs::remove_file(&path);
                    json!({
                        "workspace_id": workspace_id,
                        "deleted": true,
                        "remaining": 0,
                        "panel_opened": false,
                    })
                }
            }
            cli::Flow::Baseline { .. } => {
                let mut doc = flowchart::Document::load(&path)?.context(t(
                    "No saved flowchart for this workspace",
                    "当前工作区暂无已保存的流程图",
                ))?;
                doc.accept_baseline();
                doc.save(&dir_store, &filename)?;
                flowchart::Document::snapshot_json(Some((&doc, false)), &workspace_id, None, false)?
            }
        };
        if let Some(obj) = value.as_object_mut() {
            obj.entry("panel_opened").or_insert(json!(false));
        }
        Ok(value)
    }

    fn script(&mut self, action: cli::Script, sender: Option<&str>) -> Result<Value> {
        use crate::workspace::{self, ScriptCommand};
        match workspace::script(&self.store.library, action, sender)? {
            ScriptCommand::Reply(value) => Ok(value),
            ScriptCommand::Save(index, script, value) => {
                self.store.save_project_script(index, script)?;
                Ok(value)
            }
            ScriptCommand::Delete(index, id, value) => {
                self.store.delete_project_script(index, id)?;
                Ok(value)
            }
            ScriptCommand::Run { .. } => {
                bail!(ErrorCode::Unsupported.message(t(
                    "Running scripts requires the workbench terminal",
                    "运行脚本需要工作台终端"
                )))
            }
        }
    }

    fn project(&mut self, action: cli::Project) -> Result<Value> {
        match action {
            cli::Project::List => Ok(commands::projects(&self.store.library)),
            cli::Project::Add { path, name } => {
                self.store.add_with_name(&path, name)?;
                Ok(commands::project_value(
                    self.store
                        .library
                        .project()
                        .context(t("Project not found", "找不到项目"))?,
                ))
            }
        }
    }

    fn workspace(&mut self, action: cli::Workspace, sender: Option<&str>) -> Result<Value> {
        let library = &self.store.library;
        use crate::workspace::{self, Command as Change};
        match action {
            cli::Workspace::List => return Ok(commands::workspaces(library)),
            cli::Workspace::Show { id } => return commands::workspace(library, &id),
            _ => {}
        }
        match workspace::mutation(library, action, sender)? {
            Change::NewWorkspace(index, name, checkout) => {
                self.store.create_workspace(index, name, checkout)?;
                let library = &self.store.library;
                let (project, area) = library
                    .project()
                    .zip(library.workspace())
                    .context(t("New workspace not found", "找不到新工作区"))?;
                return Ok(commands::workspace_value(project, area));
            }
            Change::SelectWorkspace(p, w) => self.store.select_workspace(p, w)?,
            Change::EditWorkspace(id, name, checkout) => {
                self.store.edit_workspace(&id, name, checkout)?
            }
            Change::DeleteWorkspace(id) => return self.delete_workspace(&id),
            _ => unreachable!(
                "{}",
                t("only workspace mutations are handled", "仅处理工作区变更")
            ),
        }
        Ok(json!({"applied":true}))
    }

    pub(super) fn provider_id(&self, task: &Conversation) -> Option<String> {
        provider_id(&self.chats, task)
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
            live: chat.map(Chat::watch_session),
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
            extensions,
            ..
        } = action
        else {
            unreachable!()
        };
        ensure!(
            !activate,
            ErrorCode::Unsupported.message(t(
                "This command requires opening the yi-code window",
                "此命令需要打开 yi-code 窗口"
            ))
        );
        let agent = Agent::from(agent);
        ensure!(
            self.settings.providers.enabled(agent),
            ErrorCode::ProviderUnavailable
                .message(t("Provider is currently unavailable", "供应商当前不可用"))
        );
        let configs = cli::collect_configs(model, effort, speed, permission, configs);
        if sender.is_some() {
            ensure!(
                !configs
                    .iter()
                    .any(|p| crate::session_config::is_permission_key(&p.key)),
                t(
                    "Switching permission mode must be performed by the user in the app or a regular terminal",
                    "切换权限模式由用户在应用或普通终端中执行"
                )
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
        commands::check_skill_mentions(
            &self.store.library,
            sender,
            message.text.as_deref().unwrap_or_default(),
        )?;
        let extensions =
            commands::new_session_extensions(&self.store.library, &self.dir, sender, &extensions)?;
        let callback = self.callback_request(sender, notify, batch)?;
        let slug = format!("chat-{}", Uuid::new_v4().simple());
        let (first, mut receipt) =
            commands::creation_receipt(&mut self.queues, &workspace, &slug, *message, callback)?;
        let (selection, linked) = extensions.unzip();
        if let Some(selection) = &selection {
            commands::add_extensions_receipt(&mut receipt, selection, &linked.unwrap_or_default());
        }
        // 建会话时一并写入所选扩展，首条消息发送前即可按此注入。
        if let Err(error) = self.store.create_session_with_extensions(
            &workspace,
            slug.clone(),
            name,
            agent,
            launch,
            selection,
        ) {
            if let Some(id) = first {
                self.queues.rollback_dispatch(&slug, id)?;
            }
            return Err(error);
        }
        let task = self
            .store
            .library
            .session_workspace(&slug)
            .context(t("Newly created session not found", "找不到新建的会话"))?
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
                Err(cleanup) => error.context(crate::tf!(
                    "Failed to clean up new session: {cleanup:#}",
                    "清理新会话失败：{cleanup:#}"
                )),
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
            t(
                "Please access group member sessions using the group command",
                "群成员会话请通过 group 命令访问"
            )
        );
        let chat = self.chats.get_mut(&slug).context(
            ErrorCode::Conflict.message(t("Please connect the session first", "请先连接会话")),
        )?;
        chat.prepare_config(options, sender)?;
        Ok(slug)
    }

    fn session_extensions(
        &mut self,
        action: cli::SessionExtensions,
        sender: Option<&str>,
    ) -> Result<Value> {
        let library = &self.store.library;
        let chats = &self.chats;
        let command = commands::prepare_extensions(library, &self.dir, sender, action, |id| {
            commands::resolve_session(library, id, |task| provider_id(chats, task))
        })?;
        match command {
            commands::ExtensionsCommand::Now(value) => Ok(value),
            commands::ExtensionsCommand::Save {
                slug,
                selection,
                receipt,
            } => {
                self.store.set_session_extensions(&slug, selection)?;
                if let Some(connection) = self
                    .chats
                    .get(&slug)
                    .and_then(|chat| chat.core.connection())
                {
                    connection.set_extensions(self.store.library.session_extensions(&slug));
                }
                Ok(receipt)
            }
        }
    }

    fn session(&mut self, action: Action, sender: Option<&str>) -> Result<Value> {
        let id = match &action {
            Action::BatchClose { batch } => {
                return self.queues.close_batch(
                    sender.context(t(
                        "Closing a batch requires a yi-code managed session identity",
                        "收批需要 yi-code 托管会话身份",
                    ))?,
                    batch,
                );
            }
            Action::List { .. } => {
                return commands::list(&self.store.library, action, |task| self.info(task));
            }
            Action::Extensions { .. } => {
                let Action::Extensions { action } = action else {
                    unreachable!()
                };
                return self.session_extensions(action, sender);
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
            _ => bail!(ErrorCode::Unsupported.message(t(
                "This command requires opening the yi-code window",
                "此命令需要打开 yi-code 窗口"
            ))),
        };
        let slug =
            commands::resolve_session(&self.store.library, id, |task| self.provider_id(task))?;
        let (_, area, task) = self
            .store
            .library
            .session_workspace(&slug)
            .context(t("Session not found", "找不到会话"))?;
        ensure!(
            !task.is_group_member(),
            t(
                "Please access group member sessions using the group command",
                "群成员会话请通过 group 命令访问"
            )
        );
        match action {
            Action::Show { .. } => {
                let config = self.chats.get(&slug).map(|chat| chat.config.snapshot());
                return Ok(self.info(task).value(task, &area.id, config));
            }
            Action::Restore { .. } => return self.restore(&slug),
            Action::Delete { confirm, .. } => return self.delete(&slug, sender, confirm),
            Action::MarkRead { .. } => {
                ensure!(
                    sender.is_none(),
                    t(
                        "Marking a session as read must be performed by the user in the app or a regular terminal",
                        "标记会话已读由用户在应用或普通终端中执行"
                    )
                );
                ensure!(
                    !task.archived,
                    ErrorCode::SessionNotFound.message(t("Session is archived", "会话已归档"))
                );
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
                    .with_context(|| {
                        crate::tf!(
                            "Message {message} not found in this session",
                            "此会话中找不到消息 {message}"
                        )
                    });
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
                    ensure!(
                        !chat.core.phase.is_opening(),
                        ErrorCode::HistoryLoading.message(t(
                            "Session is connecting or loading history",
                            "会话正在连接或加载历史"
                        ))
                    );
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
                    ErrorCode::SessionNotFound.message(t("Session is archived", "会话已归档"))
                } else {
                    ErrorCode::HistoryNotLoaded.message(t(
                        "Session history is not loaded yet and has no local cache; please run `session connect` first",
                        "会话历史尚未加载且无本地缓存，请先执行 session connect",
                    ))
                });
            }
            _ => {}
        }
        let draft = task.can_configure();
        self.available(&slug)?;
        let chat = self.chats.get(&slug);
        ensure!(
            !chat.is_some_and(|chat| chat.config_job.is_some()),
            ErrorCode::Conflict
                .message(t("Session is currently being configured", "会话正在配置中"))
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
                ensure!(
                    !draft || empty,
                    t(
                        "This draft session already has a pending task",
                        "该临时会话已有待发任务"
                    )
                );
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
            Action::Steer { message, turn, .. } => {
                self.chats
                    .get_mut(&slug)
                    .context(
                        ErrorCode::Conflict
                            .message(t("Session is not connected yet", "会话尚未连接")),
                    )?
                    .steer(&slug, &mut self.queues, message, turn)?;
                Ok(json!({"message_id":message,"accepted":true}))
            }
            Action::Connect { .. } => {
                self.connect(&slug)?;
                Ok(json!({"accepted":true}))
            }
            Action::Cancel { message, .. } => {
                let chat = self.chats.get_mut(&slug).context(
                    ErrorCode::Conflict.message(t("Session is not connected yet", "会话尚未连接")),
                )?;
                chat.core.check_cancel(message)?;
                chat.cancel()?;
                Ok(json!({"accepted":true}))
            }
            Action::Approve { .. } | Action::Answer { .. } => {
                let chat = self.chats.get_mut(&slug).context(
                    ErrorCode::Conflict.message(t("Session is not connected yet", "会话尚未连接")),
                )?;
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
