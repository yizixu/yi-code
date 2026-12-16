use super::*;
use crate::store::{Conversation, Group, GroupMember};
use crate::ui::acp_chat::groups::Target;

impl Workspace {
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
                require_terminal_user(sender, "操作群成员会话")?;
                return self.handle_group_member(action, w, cx);
            }
            G::Close { group_id } => {
                require_terminal_user(sender, "关闭群聊")?;
                self.cli_available()?;
                let current = library.selected_group().context("当前没有打开群聊")?;
                ensure!(
                    group_id.is_none_or(|id| id == current),
                    "当前打开的是其他群聊"
                );
                return Ok(backend(Command::SelectGroup(None)));
            }
            G::Mentions { group_id, clear } => {
                require_terminal_user(sender, "查看或清除群聊提醒")?;
                if let Some(id) = group_id {
                    library.group(id).context("找不到指定群聊")?;
                }
                if clear {
                    let id = group_id.context("请指定要标记已读的群聊")?;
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
                if let Some(sender) = sender {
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
            } => {
                require_terminal_user(sender, "创建群聊")?;
                self.cli_available()?;
                self.cli_workspace(&workspace)?;
                let name = name.trim().to_owned();
                ensure!(!name.is_empty(), "群名不能为空");
                let mut group = Group {
                    id: Uuid::new_v4(),
                    name,
                    host: None,
                    members: Vec::new(),
                };
                let (member, conversation) =
                    self.new_cli_group_member(&group, agent, bot, member)?;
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
        if let Some(sender) = sender {
            ensure!(
                library
                    .member_group(sender)
                    .is_some_and(|group| group.id == group_id),
                "托管会话只能访问自己所在的群聊"
            );
        }
        let (area, group) = library.group(group_id).context("找不到指定群聊")?;
        if matches!(
            action,
            G::Add { .. } | G::Remove { .. } | G::Rename { .. } | G::Delete { .. } | G::Host { .. }
        ) {
            self.ensure_group_editable(group_id)?;
        }
        let result = match action {
            G::Open { .. } => {
                require_terminal_user(sender, "打开群聊")?;
                self.cli_available()?;
                return Ok(backend(Command::SelectGroup(Some(group_id))));
            }
            G::Host {
                member_slug, clear, ..
            } => {
                require_terminal_user(sender, "修改群聊主持人")?;
                ensure!(clear == member_slug.is_none(), "请指定成员或使用 --clear");
                validate_group_target(group, member_slug.as_deref())?;
                let mut next = group.clone();
                next.host = member_slug;
                return self.save_cli_group(area.id.clone(), next, None);
            }
            G::Draft { text, clear, .. } => {
                require_terminal_user(sender, "管理群聊草稿")?;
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
                require_terminal_user(sender, "添加群成员")?;
                let (member, conversation) =
                    self.new_cli_group_member(group, agent, bot, member)?;
                let mut group = group.clone();
                if host {
                    group.host = Some(member.slug.clone());
                }
                group.members.push(member);
                return self.save_cli_group(area.id.clone(), group, Some(conversation));
            }
            G::Remove { member_slug, .. } => {
                require_terminal_user(sender, "移除群成员")?;
                let mut group = group.clone();
                let index = group
                    .members
                    .iter()
                    .position(|member| member.slug == member_slug)
                    .context("指定会话不是群成员")?;
                group.members.remove(index);
                if group.host.as_deref() == Some(member_slug.as_str()) {
                    group.host = None;
                }
                return self.save_cli_group(area.id.clone(), group, None);
            }
            G::Rename { name, .. } => {
                require_terminal_user(sender, "重命名群聊")?;
                let mut group = group.clone();
                group.name = name.trim().to_owned();
                ensure!(!group.name.is_empty(), "群名不能为空");
                return self.save_cli_group(area.id.clone(), group, None);
            }
            G::Delete { confirm, .. } => {
                require_terminal_user(sender, "删除群聊")?;
                ensure!(confirm, "请使用 --confirm 确认删除群聊");
                self.validate_group_change(group_id, None)?;
                return Ok(backend(Command::DeleteGroup(area.id.clone(), group_id)));
            }
            G::Send { text, to, all, .. } => {
                ensure!(!all || to.is_none(), "--all 和 --to 不能同时使用");
                ensure!(!text.trim().is_empty(), "消息内容为空");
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
                require_terminal_user(sender, "停止群成员")?;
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
            "该群聊正在窗口中编辑，请完成编辑后重试"
        );
        Ok(())
    }

    fn handle_group_member(
        &mut self,
        action: cli::GroupMember,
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
        let (area, group) = self.view.library.group(id).context("找不到指定群聊")?;
        let index = group
            .members
            .iter()
            .position(|m| m.slug == slug)
            .context("指定会话不是群成员")?;
        let task = area
            .sessions
            .iter()
            .find(|s| s.slug == slug)
            .context("成员会话已移除")?;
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
                ensure!(
                    self.settings.can_use_provider(task.agent),
                    "供应商当前不可用"
                );
                self.open_chat(&member_slug, w, cx);
                Ok(Outcome::Deferred(self.chats.cli_config_batch(
                    &member_slug,
                    pairs,
                    None,
                )?))
            }
            M::Approve {
                member_slug,
                request,
                option,
                ..
            } => Ok(Outcome::Now(self.request_cli_approval(
                &member_slug,
                request,
                &option,
                w,
                cx,
            )?)),
            M::Show { .. } => unreachable!(),
        }
    }

    fn new_cli_group_member(
        &self,
        group: &Group,
        agent: Option<cli::ProviderName>,
        bot: Option<Uuid>,
        name: Option<String>,
    ) -> Result<(GroupMember, Conversation)> {
        let (agent, default_name) = match (agent, bot) {
            (Some(agent), None) => {
                let agent = Agent::from(agent);
                (agent, agent.name())
            }
            (None, Some(id)) => {
                let bot = self.view.library.global_bot(id).context("找不到指定 Bot")?;
                (bot.agent, bot.name.as_str())
            }
            _ => anyhow::bail!("请指定 --agent 或 --bot，且只能选择其一"),
        };
        let name = match name {
            Some(name) => GroupMember::validate_name(&name)?.to_owned(),
            None => {
                let taken: HashSet<_> = group
                    .members
                    .iter()
                    .map(|member| member.name.to_lowercase())
                    .collect();
                GroupMember::default_name(default_name, agent, taken)
            }
        };
        let slug = GroupMember::new_slug();
        let conversation = Conversation::group_member(
            slug.clone(),
            format!("{} · {name}", group.name),
            agent,
            bot,
        );
        Ok((GroupMember { slug, name }, conversation))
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
        "指定会话不是群成员"
    );
    Ok(())
}
