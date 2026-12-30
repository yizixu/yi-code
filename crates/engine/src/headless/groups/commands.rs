use super::*;
use crate::store::{Library, WorkArea};
use anyhow::bail;
use cli::{Group as G, GroupMember as M};
use std::fs;

fn summary(area: &WorkArea, group: &Group) -> Value {
    json!({
        "group_id": group.id, "workspace_id": area.id, "name": group.name,
        "host": group.host, "member_count": group.members.len(),
    })
}

fn member_index(group: &Group, slug: &str) -> Result<usize> {
    group.members.iter().position(|m| m.slug == slug).context(t(
        "The specified session is not a group member",
        "指定会话不是群成员",
    ))
}

fn group_sender<'a>(
    library: &'a Library,
    sender: Option<&str>,
) -> Result<Option<&'a Conversation>> {
    let Some(slug) = sender else { return Ok(None) };
    let (_, _, task) = library
        .session_workspace(slug)
        .context(t("Initiating session not found", "找不到发起会话"))?;
    ensure!(
        !task.archived,
        t("Initiating session is archived", "发起会话已归档")
    );
    Ok(Some(task))
}

impl Host {
    pub fn group(&mut self, action: G, sender: Option<&str>) -> Result<Value> {
        let library = &self.store.library;
        let source = group_sender(library, sender)?;
        let own_group = sender.and_then(|slug| library.member_group(slug));
        let member = own_group.is_some() || source.is_some_and(Conversation::is_group_member);
        if matches!(action, G::Create { .. } | G::Add { .. }) {
            ensure!(
                !member,
                t(
                    "Group member sessions cannot create group chats or add group members",
                    "群成员会话不能创建群聊或添加群成员"
                )
            );
            ensure!(
                source.is_none_or(|s| s.helper_for.is_none() || s.allow_delegation),
                t(
                    "Current collaboration session is not authorized to delegate further",
                    "当前协作会话未获准继续分派"
                )
            );
            ensure!(
                !self.in_notification_turn(sender),
                t(
                    "Cannot create group chats or add group members during an async result summary turn",
                    "异步结果汇总轮次不能创建群聊或添加群成员"
                )
            );
        }
        if member {
            ensure!(
                matches!(
                    action,
                    G::List { .. }
                        | G::Read { .. }
                        | G::Status { .. }
                        | G::Wait { .. }
                        | G::Show { .. }
                        | G::Send { .. }
                ),
                t(
                    "This action must be performed by the user in the app or a regular terminal",
                    "此操作由用户在应用或普通终端中执行"
                )
            );
        }
        if matches!(
            action,
            G::Delete { .. } | G::Draft { .. } | G::Mentions { .. }
        ) {
            ensure!(
                sender.is_none(),
                t(
                    "This action must be performed by the user in the app or a regular terminal",
                    "此操作由用户在应用或普通终端中执行"
                )
            );
        }
        let id = match action {
            G::List { workspace } => {
                if let Some(id) = &workspace
                    && !member
                {
                    library
                        .workspace_by_id(id)
                        .context(t("Workspace not found", "找不到指定工作区"))?;
                }
                return Ok(Value::Array(
                    library
                        .groups()
                        .filter(|(_, area, group)| {
                            workspace.as_ref().is_none_or(|id| *id == area.id)
                                && (!member || own_group.is_some_and(|own| own.id == group.id))
                        })
                        .map(|(_, area, group)| summary(area, group))
                        .collect(),
                ));
            }
            G::Create {
                workspace,
                name,
                agent,
                bot,
                member,
                host,
            } => {
                library
                    .workspace_by_id(&workspace)
                    .context(t("Workspace not found", "找不到指定工作区"))?;
                let group = Group {
                    id: Uuid::new_v4(),
                    name,
                    members: Vec::new(),
                    host: None,
                };
                return self.add_group_member(workspace, group, agent, bot, member, host);
            }
            G::Member { action } => return self.group_member(action),
            G::Mentions { group_id, clear } => return self.group_mentions(group_id, clear),
            G::Open { .. } | G::Close { .. } => bail!(t(
                "This action requires opening the yi-code window",
                "此操作需要打开 yi-code 窗口"
            )),
            G::Show { group_id }
            | G::Host { group_id, .. }
            | G::Draft { group_id, .. }
            | G::Wait { group_id, .. }
            | G::Add { group_id, .. }
            | G::Remove { group_id, .. }
            | G::Rename { group_id, .. }
            | G::Delete { group_id, .. }
            | G::Send { group_id, .. }
            | G::Read { group_id, .. }
            | G::Status { group_id }
            | G::Stop { group_id, .. } => group_id,
        };
        ensure!(
            !member || own_group.is_some_and(|g| g.id == id),
            t(
                "Managed sessions can only access their own group chat",
                "托管会话只能访问自己所在的群聊"
            )
        );
        let (area, group) = library
            .group(id)
            .context(t("Group chat not found", "找不到指定群聊"))?;
        let log = &self.groups.logs[&id];
        match action {
            G::Show { .. } => {
                let mut value = summary(area, group);
                value["members"] = Value::Array(
                    group
                        .members
                        .iter()
                        .map(|m| {
                            let task = area.sessions.iter().find(|s| s.slug == m.slug);
                            json!({
                                "slug": m.slug,
                                "name": m.name,
                                "agent": task.map(|s| s.agent.name()),
                                "bot_id": task.and_then(|s| s.bot_id),
                            })
                        })
                        .collect(),
                );
                Ok(value)
            }
            G::Draft { text, clear, .. } => self.group_draft(id, text, clear),
            G::Wait { round_id, .. } => log.round_status(
                id,
                round_id,
                |slug| self.chats.get(slug).map(|chat| &chat.core),
                |slug| self.group_stream(slug),
            ),
            G::Read { limit, .. } => log.read(limit, |slug| self.group_stream(slug)),
            G::Status { .. } => Ok(log.status(group, |slug| {
                self.chats
                    .get(slug)
                    .map(|chat| chat.core.status(false, false, false))
            })),
            G::Send { text, to, all, .. } => {
                ensure!(
                    !all || to.is_none(),
                    t(
                        "--all and --to cannot be used together",
                        "--all 和 --to 不能同时使用"
                    )
                );
                ensure!(
                    !text.trim().is_empty(),
                    t("Message content is empty", "消息内容为空")
                );
                let target = if let Some(slug) = &to {
                    member_index(group, slug)?;
                    Target::Member(slug)
                } else if all {
                    Target::All
                } else {
                    Target::Auto
                };
                let round = log.sent_round(library, group, sender, &text, target, |slug| {
                    self.chats.get(slug).and_then(|chat| chat.group_round)
                })?;
                self.enqueue_group(id, round)
            }
            G::Stop { member, .. } => {
                if let Some(slug) = &member {
                    member_index(group, slug)?;
                }
                self.stop_group(id, member.as_deref())
            }
            G::Add {
                agent,
                bot,
                member,
                host,
                ..
            } => self.add_group_member(area.id.clone(), group.clone(), agent, bot, member, host),
            G::Host {
                member_slug, clear, ..
            } => {
                ensure!(
                    clear == member_slug.is_none(),
                    t(
                        "Please specify a member or use --clear",
                        "请指定成员或使用 --clear"
                    )
                );
                if let Some(slug) = &member_slug {
                    member_index(group, slug)?;
                }
                let mut next = group.clone();
                next.host = member_slug;
                self.save_group(area.id.clone(), next, None)
            }
            G::Rename { name, .. } => {
                let mut next = group.clone();
                next.name = name;
                self.save_group(area.id.clone(), next, None)
            }
            G::Remove { member_slug, .. } => {
                let mut next = group.clone();
                next.members.remove(member_index(group, &member_slug)?);
                if next.host.as_deref() == Some(&member_slug) {
                    next.host = None;
                }
                let receipt = self.save_group(area.id.clone(), next, None)?;
                self.remove_session_data(&[&member_slug])
                    .and(save_json(&self.dir, STATE_FILE, &self.handoff))
                    .context(t(
                        "Group member removed, but some data cleanup failed",
                        "群成员已移除，部分数据清理失败",
                    ))?;
                Ok(receipt)
            }
            G::Delete { confirm, .. } => {
                ensure!(
                    confirm,
                    t(
                        "Please pass --confirm to confirm deleting the group chat",
                        "请使用 --confirm 确认删除群聊"
                    )
                );
                self.ensure_group_editable(id, None)?;
                let members = group.members.clone();
                let workspace = area.id.clone();
                self.store.delete_group(&workspace, id)?;
                let slugs = members.iter().map(|m| m.slug.as_str()).collect::<Vec<_>>();
                self.remove_session_data(&slugs)
                    .and(self.remove_group_data(id))
                    .and(save_json(&self.dir, STATE_FILE, &self.handoff))
                    .context(t(
                        "Group chat deleted, but some data cleanup failed",
                        "群聊已删除，部分数据清理失败",
                    ))?;
                Ok(json!({"applied":true}))
            }
            _ => unreachable!("{}", t("handled group command", "已处理的群聊命令")),
        }
    }

    fn group_member(&mut self, action: M) -> Result<Value> {
        let (id, slug) = match &action {
            M::Show {
                group_id,
                member_slug,
            }
            | M::Rename {
                group_id,
                member_slug,
                ..
            } => (*group_id, member_slug),
            M::Open { .. } => bail!(t(
                "This action requires opening the yi-code window",
                "此操作需要打开 yi-code 窗口"
            )),
            M::Config { .. } | M::Approve { .. } => unreachable!(
                "{}",
                t(
                    "config and approval are dispatched at request entry",
                    "配置与审批由请求入口分发"
                )
            ),
        };
        let (area, group) = self
            .store
            .library
            .group(id)
            .context(t("Group chat not found", "找不到指定群聊"))?;
        let index = member_index(group, slug)?;
        if let M::Rename { name, .. } = &action {
            let mut next = group.clone();
            next.members[index].name = GroupMember::validate_name(name)?.to_owned();
            return self.save_group(area.id.clone(), next, None);
        }
        let task = area
            .sessions
            .iter()
            .find(|s| s.slug == *slug)
            .context(t("Member session has been removed", "成员会话已移除"))?;
        let config = self.chats.get(slug).map(|chat| chat.config.snapshot());
        let mut value = self.info(task).value(task, &area.id, config);
        value["group_id"] = json!(id);
        value["nickname"] = json!(group.members[index].name);
        value["bot_id"] = json!(task.bot_id);
        value["host"] = json!(group.host.as_ref() == Some(slug));
        Ok(value)
    }

    pub(in crate::headless) fn approve_group_member(
        &mut self,
        group_id: Uuid,
        member_slug: String,
        request: Uuid,
        option: String,
        confirm: bool,
        sender: Option<&str>,
    ) -> Result<Value> {
        crate::bot_commands::require_terminal_user(
            sender,
            t("Group member approval", "群成员审批"),
        )?;
        ensure!(
            confirm,
            t(
                "Please review the approval details and options, then pass --confirm to confirm",
                "请核对审批内容和选项后使用 --confirm 确认"
            )
        );
        let (_, group) = self
            .store
            .library
            .group(group_id)
            .context(t("Group chat not found", "找不到指定群聊"))?;
        member_index(group, &member_slug)?;
        self.available(&member_slug)?;
        let chat = self
            .chats
            .get_mut(&member_slug)
            .context(t("Session is not connected yet", "会话尚未连接"))?;
        crate::session_commands::respond(
            &mut chat.core,
            sender,
            cli::Session::Approve {
                id: member_slug,
                request,
                option,
                confirm,
            },
        )
    }

    pub fn group_config_target(
        &mut self,
        id: Uuid,
        slug: String,
        options: cli::ConfigOptions,
        sender: Option<&str>,
    ) -> Result<String> {
        let library = &self.store.library;
        if let Some(task) = group_sender(library, sender)? {
            ensure!(
                !task.is_group_member() && library.member_group(&task.slug).is_none(),
                t(
                    "Managing group member sessions must be performed by the user in the app or a regular terminal",
                    "操作群成员会话由用户在应用或普通终端中执行"
                )
            );
        }
        let (_, group) = library
            .group(id)
            .context(t("Group chat not found", "找不到指定群聊"))?;
        member_index(group, &slug)?;
        self.connect(&slug)?.prepare_config(options, sender)?;
        Ok(slug)
    }

    fn add_group_member(
        &mut self,
        workspace: String,
        mut group: Group,
        agent: Option<cli::ProviderName>,
        bot: Option<Uuid>,
        name: Option<String>,
        host: bool,
    ) -> Result<Value> {
        let (member, task) =
            history::new_member(&self.store.library, &group, agent, bot, name.as_deref())?;
        if host {
            group.host = Some(member.slug.clone());
        }
        group.members.push(member);
        self.save_group(workspace, group, Some(task))
    }

    fn ensure_group_editable(&self, id: Uuid, next: Option<&Group>) -> Result<()> {
        if let Some((_, group)) = self.store.library.group(id) {
            history::validate_change(
                group,
                next,
                |slug| self.groups.pending(id, slug),
                |slug| self.group_member_busy(slug),
            )?;
        }
        Ok(())
    }

    fn save_group(
        &mut self,
        workspace: String,
        group: Group,
        task: Option<Conversation>,
    ) -> Result<Value> {
        let id = group.id;
        self.ensure_group_editable(id, Some(&group))?;
        let receipt = match &task {
            Some(task) => json!({"group_id":id, "member_id":task.slug}),
            None => json!({"applied":true}),
        };
        self.store
            .save_group(&workspace, group, task.into_iter().collect())?;
        self.groups.logs.entry(id).or_default();
        Ok(receipt)
    }

    pub(in crate::headless) fn remove_group_data(&mut self, id: Uuid) -> Result<()> {
        self.groups.logs.remove(&id);
        self.groups.active.remove(&id);
        self.handoff.group_drafts.remove(&id);
        self.handoff.unread_group_mentions.remove(&id);
        remove_file(self.groups.dir.join(format!("{id}.json"))).context(t(
            "Failed to clean up group chat history",
            "清理群聊历史失败",
        ))
    }

    fn group_draft(&mut self, id: Uuid, text: Option<String>, clear: bool) -> Result<Value> {
        if clear || text.is_some() {
            ensure!(
                !clear || text.is_none(),
                t(
                    "--text and --clear cannot be used together",
                    "--text 和 --clear 不能同时使用"
                )
            );
            let old = if let Some(text) = text.filter(|s| !s.trim().is_empty()) {
                self.handoff.group_drafts.insert(id, text)
            } else {
                self.handoff.group_drafts.remove(&id)
            };
            if let Err(error) = save_json(&self.dir, STATE_FILE, &self.handoff) {
                if let Some(old) = old {
                    self.handoff.group_drafts.insert(id, old);
                } else {
                    self.handoff.group_drafts.remove(&id);
                }
                return Err(error);
            }
        }
        Ok(
            json!({"group_id": id, "text": self.handoff.group_drafts.get(&id).map_or("", String::as_str)}),
        )
    }

    fn group_mentions(&mut self, group_id: Option<Uuid>, clear: bool) -> Result<Value> {
        if let Some(id) = group_id {
            self.store
                .library
                .group(id)
                .context(t("Group chat not found", "找不到指定群聊"))?;
        }
        if clear {
            let id = group_id.context(t(
                "Please specify the group chat to mark as read",
                "请指定要标记已读的群聊",
            ))?;
            if self.handoff.unread_group_mentions.remove(&id)
                && let Err(error) = save_json(&self.dir, STATE_FILE, &self.handoff)
            {
                self.handoff.unread_group_mentions.insert(id);
                return Err(error);
            }
        }
        let unread = &self.handoff.unread_group_mentions;
        let mentions = self
            .store
            .library
            .groups()
            .filter(|(_, _, group)| {
                group_id.map_or_else(|| unread.contains(&group.id), |id| id == group.id)
            })
            .map(|(_, area, group)| {
                json!({
                    "group_id": group.id,
                    "workspace_id": area.id,
                    "name": group.name,
                    "unread": unread.contains(&group.id),
                })
            })
            .collect();
        Ok(Value::Array(mentions))
    }
}

fn remove_file(path: PathBuf) -> Result<()> {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{
        PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionRequest,
        SessionId, ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
    };
    use yi_session::{Completion, Session, TaskState, worker::Request};

    fn host(dir: PathBuf) -> Result<Host> {
        let store = Store::open(dir.clone())?;
        Ok(Host {
            groups: Groups::new(history::directory(&dir), &store, &Default::default())?,
            schedules: crate::schedule::Runtime::load(&dir),
            configuring_schedule: None,
            settings: Default::default(),
            queues: store.open_message_queues()?,
            store,
            dir,
            handoff: Default::default(),
            watches: Default::default(),
            chats: Default::default(),
            events: Default::default(),
        })
    }

    fn create_group(host: &mut Host, name: &str) -> Result<(Uuid, String)> {
        let receipt = host.group(
            G::Create {
                workspace: "scratch".into(),
                name: name.into(),
                agent: Some(cli::ProviderName::Codex),
                bot: None,
                member: None,
                host: true,
            },
            None,
        )?;
        Ok((
            serde_json::from_value(receipt["group_id"].clone())?,
            serde_json::from_value(receipt["member_id"].clone())?,
        ))
    }

    #[test]
    fn group_approval_requires_the_user_confirmation_and_current_request() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = host(dir.path().to_owned())?;
        let (id, slug) = create_group(&mut host, "审批群")?;
        let (other, _) = create_group(&mut host, "另一群")?;
        let (_, _, task) = host.store.library.session_workspace(&slug).unwrap();
        let (mut core, worker, _ack) = Session::connected(Uuid::new_v4());
        core.phase = Phase::Prompting;
        let token = Uuid::new_v4();
        assert!(core.request_permission(
            token,
            Box::new(RequestPermissionRequest::new(
                SessionId::new("worker"),
                ToolCallUpdate::new(ToolCallId::new("read"), ToolCallUpdateFields::new()),
                vec![PermissionOption::new(
                    PermissionOptionId::new("once"),
                    "允许一次",
                    PermissionOptionKind::AllowOnce,
                )],
            )),
        ));
        host.chats.insert(
            slug.clone(),
            Chat::new(core, task, &host.settings.chat_defaults, None, false),
        );
        let mut approve = |group_id, request, option: &str, confirm, sender: Option<&str>| {
            let command = cli::Command::Group {
                action: G::Member {
                    action: M::Approve {
                        group_id,
                        member_slug: slug.clone(),
                        request,
                        option: option.into(),
                        confirm,
                    },
                },
            };
            assert_eq!(command.background_capable(), confirm);
            let (reply, mut result) = tokio::sync::oneshot::channel();
            host.dispatch(cli::Invocation {
                command,
                sender: sender.map(str::to_owned),
                reply,
                watch: None,
            });
            result.try_recv()?
        };
        assert!(approve(id, token, "once", true, Some(&slug)).is_err());
        assert!(approve(id, token, "once", false, None).is_err());
        assert!(approve(other, token, "once", true, None).is_err());
        assert!(approve(id, Uuid::new_v4(), "once", true, None).is_err());
        assert!(approve(id, token, "invalid", true, None).is_err());
        assert!(worker.is_empty());
        assert_eq!(
            approve(id, token, "once", true, None)?["request_id"],
            json!(token)
        );
        assert!(matches!(
            worker.try_recv()?,
            Request::Send(Input::Decide(id, option), None)
                if id == token && option == PermissionOptionId::new("once")
        ));
        assert!(approve(id, token, "once", true, None).is_err());
        assert!(worker.is_empty());
        Ok(())
    }

    #[test]
    fn deleting_a_group_removes_handoff_state_and_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = host(dir.path().to_owned())?;
        let (id, slug) = create_group(&mut host, "待删除的群")?;
        let file = host.groups.dir.join(format!("{id}.json"));
        fs::create_dir_all(&host.groups.dir)?;
        fs::write(&file, b"{}")?;
        host.groups.active.insert(id);
        host.handoff.unread_group_mentions.insert(id);
        host.group_draft(id, Some("草稿".into()), false)?;
        host.handoff
            .desktop
            .insert("drafts".into(), json!({(slug.as_str()): "成员草稿"}));
        let (message, _) = host
            .queues
            .dispatch(&slug, "待发".into(), Default::default(), None)?;

        let delete = G::Delete {
            group_id: id,
            confirm: true,
        };
        assert!(host.group(delete, None).is_err());
        assert!(file.is_file());
        host.queues.remove(&slug, message)?;
        host.group(
            G::Delete {
                group_id: id,
                confirm: true,
            },
            None,
        )?;

        assert!(!file.exists());
        assert!(!host.groups.logs.contains_key(&id));
        assert!(!host.groups.active.contains(&id));
        let state: crate::headless::Handoff = read_json(&dir.path().join(STATE_FILE))?;
        assert!(!state.group_drafts.contains_key(&id));
        assert!(!state.unread_group_mentions.contains(&id));
        assert!(state.desktop["drafts"].get(&slug).is_none());
        Ok(())
    }

    #[test]
    fn bot_update_waits_for_the_group_member_queue_to_clear() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = host(dir.path().to_owned())?;
        let save = |id, text: &str| cli::Bot::Save {
            id,
            name: "群助手".into(),
            agent: cli::ProviderName::Codex,
            model: None,
            effort: None,
            fast: None,
            skills: None,
            mcp_servers: None,
            tools: None,
            text: Some(text.into()),
            file: None,
        };
        let saved = host.bot(save(None, "原提示词"), None)?;
        let id = serde_json::from_value(saved["bot_id"].clone())?;
        let receipt = host.group(
            G::Create {
                workspace: "scratch".into(),
                name: "Bot 群".into(),
                agent: None,
                bot: Some(id),
                member: None,
                host: false,
            },
            None,
        )?;
        let slug = receipt["member_id"].as_str().context("缺少群成员 ID")?;
        let (message, _) = host
            .queues
            .dispatch(slug, "待发".into(), Default::default(), None)?;

        assert!(host.bot(save(Some(id), "新提示词"), None).is_err());
        assert_eq!(
            host.store.library.global_bot(id).unwrap().prompt,
            "原提示词"
        );
        host.queues.remove(slug, message)?;
        host.bot(save(Some(id), "新提示词"), None)?;
        assert_eq!(
            host.store.library.global_bot(id).unwrap().prompt,
            "新提示词"
        );
        Ok(())
    }

    #[test]
    fn failed_collaboration_delivery_keeps_the_notification_for_retry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = host(dir.path().to_owned())?;
        let slug = "caller";
        host.store.create_session(
            "scratch",
            slug.into(),
            "发起会话".into(),
            crate::agent::Agent::CodexChat,
            crate::store::SessionLaunch::Background,
        )?;
        let callback = host.callback_request(Some(slug), true, None)?;
        let (message, receipt) =
            host.queues
                .dispatch("helper", "任务".into(), Default::default(), callback)?;
        let notification: Uuid = serde_json::from_value(receipt["notification_id"].clone())?;
        host.queues.complete_callbacks(
            [(
                message,
                Completion {
                    state: TaskState::Completed,
                    summary: "结果".into(),
                    model: None,
                },
            )]
            .into(),
        )?;

        let (_, _, task) = host.store.library.session_workspace(slug).unwrap();
        let (mut core, broken, _ack) = Session::connected(Uuid::new_v4());
        core.phase = Phase::Idle;
        broken.close();
        let mut chat = Chat::new(core, task, &host.settings.chat_defaults, None, false);
        chat.defaults.clear();
        host.chats.insert(slug.into(), chat);

        assert!(host.drive_notifications().is_err());
        assert_eq!(host.queues.get(slug).unwrap()[0].id, notification);

        let (mut core, worker, _ack) = Session::connected(Uuid::new_v4());
        core.phase = Phase::Idle;
        host.chats.get_mut(slug).unwrap().core = core;
        host.drive_notifications()?;
        assert!(matches!(
            worker.try_recv()?,
            Request::Send(Input::Prompt(..), Some(post))
                if post.notification && post.message == Some(notification)
        ));
        assert!(host.queues.get(slug).is_none());
        host.drive_notifications()?;
        assert!(worker.is_empty());
        Ok(())
    }
}
