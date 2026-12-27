use super::*;
use crate::store::{Conversation, Group, GroupMember};
use crate::ui::acp_chat::groups::Target;
use yi_session::{i18n::t, tf};

impl Workspace {
    fn is_group_member_sender(&self, sender: Option<&str>) -> bool {
        let Some(slug) = sender else {
            return false;
        };
        let library = &self.view.library;
        library.member_group(slug).is_some()
            || library
                .session_workspace(slug)
                .is_some_and(|(_, _, session)| session.is_group_member())
    }

    fn require_non_group_member(&self, sender: Option<&str>, action: &str) -> Result<()> {
        ensure!(
            !self.is_group_member_sender(sender),
            tf!(
                "{action} must be performed by the user in the app or a regular terminal",
                "{action}由用户在应用或普通终端中执行"
            )
        );
        Ok(())
    }

    fn ensure_can_create_group_member(&self, sender: Option<&str>, action: &str) -> Result<()> {
        let Some(slug) = sender else {
            return Ok(());
        };
        let (_, _, source) = self
            .view
            .library
            .session_workspace(slug)
            .context(t("Originating session not found", "找不到发起会话"))?;
        ensure!(
            !source.archived,
            t("Originating session is archived", "发起会话已归档")
        );
        ensure!(
            !source.is_group_member() && self.view.library.member_group(slug).is_none(),
            tf!(
                "Group member sessions cannot {action}; run from a regular session, the app, or a regular terminal",
                "{action}不能由群成员会话执行，请由普通会话或用户在应用、普通终端中执行"
            )
        );
        ensure!(
            source.helper_for.is_none() || source.allow_delegation,
            tf!(
                "This collaboration session is not authorized to {action}; let the originating session dispatch it",
                "当前协作会话未获准继续{action}，请由发起会话统一分派"
            )
        );
        ensure!(
            !self.chats.notification_turn(slug),
            tf!(
                "Async result summary turns cannot {action}",
                "异步结果汇总轮次不能{action}"
            )
        );
        Ok(())
    }

    pub(super) fn handle_cli_group(
        &mut self,
        action: cli::Group,
        sender: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        use cli::Group as G;
        let library = &self.view.library;
        let group_id = match action {
            G::Member { action } => {
                self.require_non_group_member(
                    sender,
                    t("Managing group member sessions", "操作群成员会话"),
                )?;
                return self.handle_group_member(action, sender, w, cx);
            }
            G::Close { group_id } => {
                self.require_non_group_member(sender, t("Closing a group chat", "关闭群聊"))?;
                self.cli_available()?;
                let current = library
                    .selected_group()
                    .context(t("No group chat is currently open", "当前没有打开群聊"))?;
                ensure!(
                    group_id.is_none_or(|id| id == current),
                    t(
                        "A different group chat is currently open",
                        "当前打开的是其他群聊"
                    )
                );
                return Ok(backend(Command::SelectGroup(None)));
            }
            G::Mentions { group_id, clear } => {
                require_terminal_user(
                    sender,
                    t("Viewing or clearing group mentions", "查看或清除群聊提醒"),
                )?;
                if let Some(id) = group_id {
                    library
                        .group(id)
                        .context(t("Group chat not found", "找不到指定群聊"))?;
                }
                if clear {
                    let id = group_id.context(t(
                        "Specify the group chat to mark as read",
                        "请指定要标记已读的群聊",
                    ))?;
                    let mut state = self.ui_state.clone();
                    state.unread_group_mentions.remove(&id);
                    state.save(&self.ui_state_dir)?;
                    self.ui_state = state;
                    cx.notify();
                }
                let mentions = library
                    .groups()
                    .filter(|(_, _, g)| {
                        group_id.map_or_else(
                            || self.ui_state.unread_group_mentions.contains(&g.id),
                            |id| id == g.id,
                        )
                    })
                    .map(|(_, area, g)| {
                        json!({
                            "group_id":g.id, "name":g.name, "workspace_id":area.id,
                            "unread":self.ui_state.unread_group_mentions.contains(&g.id)
                        })
                    })
                    .collect::<Vec<_>>();
                return Ok(Outcome::Now(json!(mentions)));
            }
            G::List { workspace } => {
                if let Some(sender) = sender
                    && self.is_group_member_sender(Some(sender))
                {
                    let visible = library
                        .member_group(sender)
                        .and_then(|group| library.group(group.id))
                        .filter(|(area, _)| workspace.as_ref().is_none_or(|id| id == &area.id))
                        .map(|(area, group)| group_summary(area, group));
                    return Ok(Outcome::Now(json!(visible.into_iter().collect::<Vec<_>>())));
                }
                if let Some(id) = &workspace {
                    self.cli_workspace(id)?;
                }
                let groups = library
                    .workspaces()
                    .filter(|(_, area)| workspace.as_ref().is_none_or(|id| id == &area.id))
                    .flat_map(|(_, area)| {
                        area.groups
                            .iter()
                            .map(move |group| group_summary(area, group))
                    })
                    .collect::<Vec<_>>();
                return Ok(Outcome::Now(json!(groups)));
            }
            G::Create {
                workspace,
                name,
                agent,
                bot,
                member,
                host,
            } => {
                self.ensure_can_create_group_member(sender, t("create a group chat", "创建群聊"))?;
                self.cli_available()?;
                self.cli_workspace(&workspace)?;
                let name = name.trim().to_owned();
                ensure!(
                    !name.is_empty(),
                    t("Group name cannot be empty", "群名不能为空")
                );
                let mut group = Group {
                    id: Uuid::new_v4(),
                    name,
                    host: None,
                    members: Vec::new(),
                };
                let (member, conversation) = crate::group_history::new_member(
                    &self.view.library,
                    &group,
                    agent,
                    bot,
                    member.as_deref(),
                )?;
                if host {
                    group.host = Some(member.slug.clone());
                }
                group.members.push(member);
                return self.save_cli_group(workspace, group, Some(conversation));
            }
            G::Show { group_id }
            | G::Open { group_id }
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
        if let Some(sender) = sender
            && self.is_group_member_sender(Some(sender))
        {
            ensure!(
                library
                    .member_group(sender)
                    .is_some_and(|group| group.id == group_id),
                t(
                    "Managed sessions can only access their own group chat",
                    "托管会话只能访问自己所在的群聊",
                )
            );
        }
        let (area, group) = library
            .group(group_id)
            .context(t("Group chat not found", "找不到指定群聊"))?;
        if matches!(
            action,
            G::Add { .. } | G::Remove { .. } | G::Rename { .. } | G::Delete { .. } | G::Host { .. }
        ) {
            self.ensure_group_editable(group_id)?;
        }
        let result = match action {
            G::Open { .. } => {
                self.require_non_group_member(sender, t("Opening a group chat", "打开群聊"))?;
                self.cli_available()?;
                return Ok(backend(Command::SelectGroup(Some(group_id))));
            }
            G::Host {
                member_slug, clear, ..
            } => {
                self.require_non_group_member(
                    sender,
                    t("Changing the group host", "修改群聊主持人"),
                )?;
                ensure!(
                    clear == member_slug.is_none(),
                    t(
                        "Specify a member or use --clear",
                        "请指定成员或使用 --clear"
                    )
                );
                validate_group_target(group, member_slug.as_deref())?;
                let mut next = group.clone();
                next.host = member_slug;
                return self.save_cli_group(area.id.clone(), next, None);
            }
            G::Draft { text, clear, .. } => {
                require_terminal_user(sender, t("Managing group drafts", "管理群聊草稿"))?;
                self.cli_available()?;
                self.cli_group_draft(group_id, text, clear, w, cx)?
            }
            G::Wait { round_id, .. } => self.group_round_status(group_id, round_id)?,
            G::Show { .. } => {
                let mut value = group_summary(area, group);
                value["members"] = json!(
                    group
                        .members
                        .iter()
                        .map(|member| {
                            let conversation = area
                                .sessions
                                .iter()
                                .find(|session| session.slug == member.slug);
                            json!({
                                "slug": member.slug,
                                "name": member.name,
                                "agent": conversation.map(|session| session.agent.name()),
                                "bot_id": conversation.and_then(|session| session.bot_id),
                            })
                        })
                        .collect::<Vec<_>>()
                );
                value
            }
            G::Add {
                agent,
                bot,
                member,
                host,
                ..
            } => {
                self.ensure_can_create_group_member(sender, t("add a group member", "添加群成员"))?;
                let (member, conversation) = crate::group_history::new_member(
                    &self.view.library,
                    group,
                    agent,
                    bot,
                    member.as_deref(),
                )?;
                let mut group = group.clone();
                if host {
                    group.host = Some(member.slug.clone());
                }
                group.members.push(member);
                return self.save_cli_group(area.id.clone(), group, Some(conversation));
            }
            G::Remove { member_slug, .. } => {
                self.require_non_group_member(sender, t("Removing a group member", "移除群成员"))?;
                let mut group = group.clone();
                let index = group
                    .members
                    .iter()
                    .position(|member| member.slug == member_slug)
                    .context(t(
                        "Specified session is not a member of this group",
                        "指定会话不是群成员",
                    ))?;
                group.members.remove(index);
                if group.host.as_deref() == Some(member_slug.as_str()) {
                    group.host = None;
                }
                return self.save_cli_group(area.id.clone(), group, None);
            }
            G::Rename { name, .. } => {
                self.require_non_group_member(sender, t("Renaming a group chat", "重命名群聊"))?;
                let mut group = group.clone();
                group.name = name.trim().to_owned();
                ensure!(
                    !group.name.is_empty(),
                    t("Group name cannot be empty", "群名不能为空")
                );
                return self.save_cli_group(area.id.clone(), group, None);
            }
            G::Delete { confirm, .. } => {
                require_terminal_user(sender, t("Deleting a group chat", "删除群聊"))?;
                ensure!(
                    confirm,
                    t(
                        "Use --confirm to confirm deleting the group chat",
                        "请使用 --confirm 确认删除群聊",
                    )
                );
                self.validate_group_change(group_id, None)?;
                return Ok(backend(Command::DeleteGroup(area.id.clone(), group_id)));
            }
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
                validate_group_target(group, to.as_deref())?;
                let target = if all {
                    Target::All
                } else {
                    to.as_deref().map_or(Target::Auto, Target::Member)
                };
                self.group_send(group_id, sender, text, target, w, cx)?
            }
            G::Read { limit, .. } => self.group_read(group_id, limit)?,
            G::Status { .. } => self.group_status(group_id)?,
            G::Stop { member, .. } => {
                self.require_non_group_member(sender, t("Stopping a group member", "停止群成员"))?;
                validate_group_target(group, member.as_deref())?;
                self.group_stop(group_id, member.as_deref(), w, cx)?;
                json!({"accepted": true})
            }
            G::List { .. }
            | G::Create { .. }
            | G::Close { .. }
            | G::Member { .. }
            | G::Mentions { .. } => unreachable!("已处理的群聊命令"),
        };
        Ok(Outcome::Now(result))
    }

    fn ensure_group_editable(&self, id: Uuid) -> Result<()> {
        self.cli_available()?;
        ensure!(
            self.form != Some(Form::GroupEditor(Some(id)))
                && self.form != Some(Form::DeleteGroup(id)),
            t(
                "This group chat is being edited in the window; finish editing and try again",
                "该群聊正在窗口中编辑，请完成编辑后重试",
            )
        );
        Ok(())
    }

    fn handle_group_member(
        &mut self,
        action: cli::GroupMember,
        sender: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Outcome> {
        use cli::GroupMember as M;
        let (id, slug) = match &action {
            M::Show {
                group_id,
                member_slug,
            }
            | M::Open {
                group_id,
                member_slug,
            }
            | M::Rename {
                group_id,
                member_slug,
                ..
            }
            | M::Config {
                group_id,
                member_slug,
                ..
            }
            | M::Approve {
                group_id,
                member_slug,
                ..
            } => (*group_id, member_slug.as_str()),
        };
        let (area, group) = self
            .view
            .library
            .group(id)
            .context(t("Group chat not found", "找不到指定群聊"))?;
        let index = group
            .members
            .iter()
            .position(|m| m.slug == slug)
            .context(t(
                "Specified session is not a member of this group",
                "指定会话不是群成员",
            ))?;
        let task = area
            .sessions
            .iter()
            .find(|s| s.slug == slug)
            .context(t("Member session has been removed", "成员会话已移除"))?;
        if matches!(action, M::Show { .. }) {
            let mut value = self.cli_session_details(task, &area.id, cx);
            value["group_id"] = json!(id);
            value["nickname"] = json!(group.members[index].name);
            value["bot_id"] = json!(task.bot_id);
            value["host"] = json!(group.host.as_deref() == Some(slug));
            return Ok(Outcome::Now(value));
        }
        self.cli_available()?;
        match action {
            M::Open { .. } => Ok(backend(Command::SelectSession(slug.to_owned()))),
            M::Rename { name, .. } => {
                self.ensure_group_editable(id)?;
                let mut next = group.clone();
                next.members[index].name = GroupMember::validate_name(&name)?.to_owned();
                self.save_cli_group(area.id.clone(), next, None)
            }
            M::Config {
                member_slug,
                options,
                ..
            } => {
                let pairs = options.resolve()?;
                if pairs
                    .iter()
                    .any(|pair| acp_chat::cli::is_permission_key(&pair.key))
                {
                    require_terminal_user(sender, t("Switching permission mode", "切换权限模式"))?;
                }
                ensure!(
                    self.settings.can_use_provider(task.agent),
                    t("Provider is currently unavailable", "供应商当前不可用")
                );
                self.open_chat(&member_slug, w, cx);
                Ok(Outcome::Deferred(self.chats.cli_config_batch(
                    &member_slug,
                    pairs,
                    sender,
                )?))
            }
            M::Approve {
                member_slug,
                request,
                option,
                confirm,
                ..
            } => {
                require_terminal_user(sender, t("Approving group member actions", "群成员审批"))?;
                if confirm {
                    let action = cli::Session::Approve {
                        id: member_slug.clone(),
                        request,
                        option,
                        confirm,
                    };
                    let receipt = self.chats.cli_respond(&member_slug, sender, action)?;
                    self.drive_notifications(w, cx);
                    return Ok(Outcome::Now(receipt));
                }
                Ok(Outcome::Now(self.request_cli_approval(
                    &member_slug,
                    request,
                    &option,
                    w,
                    cx,
                )?))
            }
            M::Show { .. } => unreachable!(),
        }
    }

    fn save_cli_group(
        &self,
        workspace: String,
        group: Group,
        member: Option<Conversation>,
    ) -> Result<Outcome> {
        self.validate_group_change(group.id, Some(&group))?;
        let value = member.as_ref().map_or_else(
            || json!({"applied": true}),
            |member| json!({"group_id": group.id, "member_id": member.slug}),
        );
        Ok(Outcome::Backend(
            Command::SaveGroup(workspace, group, member.into_iter().collect()),
            value,
            None,
        ))
    }
}

fn group_summary(area: &WorkArea, group: &Group) -> Value {
    json!({
        "group_id": group.id,
        "workspace_id": area.id,
        "name": group.name,
        "host": group.host,
        "member_count": group.members.len(),
    })
}

fn validate_group_target(group: &Group, slug: Option<&str>) -> Result<()> {
    ensure!(
        slug.is_none_or(|slug| group.members.iter().any(|member| member.slug == slug)),
        t(
            "Specified session is not a member of this group",
            "指定会话不是群成员",
        )
    );
    Ok(())
}
