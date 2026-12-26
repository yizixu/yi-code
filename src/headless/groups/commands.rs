use super::*;
use crate::{
    agent::Agent,
    store::{Library, ReplyTimings, WorkArea, session_file_name},
};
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
    group
        .members
        .iter()
        .position(|m| m.slug == slug)
        .context("指定会话不是群成员")
}

fn group_sender<'a>(
    library: &'a Library,
    sender: Option<&str>,
) -> Result<Option<&'a Conversation>> {
    let Some(slug) = sender else { return Ok(None) };
    let (_, _, task) = library.session_workspace(slug).context("找不到发起会话")?;
    ensure!(!task.archived, "发起会话已归档");
    Ok(Some(task))
}

impl Host {
    pub fn group(&mut self, action: G, sender: Option<&str>) -> Result<Value> {
        let library = &self.store.library;
        let source = group_sender(library, sender)?;
        let own_group = sender.and_then(|slug| library.member_group(slug));
        let member = own_group.is_some() || source.is_some_and(Conversation::is_group_member);
        if matches!(action, G::Create { .. } | G::Add { .. }) {
            ensure!(!member, "群成员会话不能创建群聊或添加群成员");
            ensure!(
                source.is_none_or(|s| s.helper_for.is_none() || s.allow_delegation),
                "当前协作会话未获准继续分派"
            );
            ensure!(
                !sender
                    .and_then(|slug| self.chats.get(slug))
                    .is_some_and(|c| c.notification_turn),
                "异步结果汇总轮次不能创建群聊或添加群成员"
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
                "此操作由用户在应用或普通终端中执行"
            );
        }
        if matches!(
            action,
            G::Delete { .. } | G::Draft { .. } | G::Mentions { .. }
        ) {
            ensure!(sender.is_none(), "此操作由用户在应用或普通终端中执行");
        }
        let id = match action {
            G::List { workspace } => {
                if let Some(id) = &workspace
                    && !member
                {
                    library.workspace_by_id(id).context("找不到指定工作区")?;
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
                    .context("找不到指定工作区")?;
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
            G::Open { .. } | G::Close { .. } => bail!("此操作需要打开 yi-code 窗口"),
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
            "托管会话只能访问自己所在的群聊"
        );
        let (area, group) = library.group(id).context("找不到指定群聊")?;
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
                ensure!(!all || to.is_none(), "--all 和 --to 不能同时使用");
                ensure!(!text.trim().is_empty(), "消息内容为空");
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
                ensure!(clear == member_slug.is_none(), "请指定成员或使用 --clear");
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
                self.remove_group_sessions(&[&member_slug])?;
                Ok(receipt)
            }
            G::Delete { confirm, .. } => {
                ensure!(confirm, "请使用 --confirm 确认删除群聊");
                self.ensure_group_editable(id, None)?;
                let members = group.members.clone();
                let workspace = area.id.clone();
                self.store.delete_group(&workspace, id)?;
                self.groups.logs.remove(&id);
                self.groups.active.remove(&id);
                let slugs = members.iter().map(|m| m.slug.as_str()).collect::<Vec<_>>();
                let cleanup = self
                    .remove_group_sessions(&slugs)
                    .and(remove_file(self.groups.dir.join(format!("{id}.json"))));
                self.handoff.group_drafts.remove(&id);
                self.handoff.unread_group_mentions.remove(&id);
                cleanup
                    .and(save_json(&self.dir, STATE_FILE, &self.handoff))
                    .context("群聊已删除，部分数据清理失败")?;
                Ok(json!({"applied":true}))
            }
            _ => unreachable!("已处理的群聊命令"),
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
            M::Approve { .. } | M::Open { .. } => bail!("此操作需要打开 yi-code 窗口"),
            M::Config { .. } => unreachable!("配置命令通过异步回执处理"),
        };
        let (area, group) = self.store.library.group(id).context("找不到指定群聊")?;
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
            .context("成员会话已移除")?;
        let config = self.chats.get(slug).map(|chat| chat.config.snapshot());
        let mut value = self.info(task).value(task, &area.id, config);
        value["group_id"] = json!(id);
        value["nickname"] = json!(group.members[index].name);
        value["bot_id"] = json!(task.bot_id);
        value["host"] = json!(group.host.as_ref() == Some(slug));
        Ok(value)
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
                "操作群成员会话由用户在应用或普通终端中执行"
            );
        }
        let (_, group) = library.group(id).context("找不到指定群聊")?;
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
        let (agent, base) = match (agent, bot) {
            (Some(agent), None) => {
                let agent = Agent::from(agent);
                (agent, agent.name())
            }
            (None, Some(id)) => {
                let bot = self
                    .store
                    .library
                    .global_bot(id)
                    .context("找不到指定 Bot")?;
                (bot.agent, bot.name.as_str())
            }
            _ => bail!("请指定 --agent 或 --bot，且只能选择其一"),
        };
        let name = match name {
            Some(name) => GroupMember::validate_name(&name)?.to_owned(),
            None => GroupMember::default_name(
                base,
                agent,
                group
                    .members
                    .iter()
                    .map(|m| m.name.to_lowercase())
                    .collect(),
            ),
        };
        let slug = GroupMember::new_slug();
        let task = Conversation::group_member(
            slug.clone(),
            format!("{} · {name}", group.name),
            agent,
            bot,
        );
        if host {
            group.host = Some(slug.clone());
        }
        group.members.push(GroupMember { slug, name });
        self.save_group(workspace, group, Some(task))
    }

    fn ensure_group_editable(&self, id: Uuid, next: Option<&Group>) -> Result<()> {
        if let Some((_, group)) = self.store.library.group(id) {
            for member in &group.members {
                let retained =
                    next.is_some_and(|g| g.members.iter().any(|m| m.slug == member.slug));
                let busy = self
                    .chats
                    .get(&member.slug)
                    .is_some_and(|c| !matches!(c.core.phase, Phase::Idle | Phase::Offline));
                ensure!(
                    !self.groups.pending(id, &member.slug) && (retained || !busy),
                    "群成员「{}」正在运行，请先停止或等待任务完成",
                    member.name
                );
            }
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

    fn remove_group_sessions(&mut self, slugs: &[&str]) -> Result<()> {
        let mut cleanup = self.queues.remove_sessions(slugs);
        for &slug in slugs {
            self.chats.remove(slug);
            self.handoff.background_sessions.remove(slug);
            if let Some(drafts) = self
                .handoff
                .desktop
                .get_mut("drafts")
                .and_then(Value::as_object_mut)
            {
                drafts.remove(slug);
            }
            cleanup = cleanup.and(ReplyTimings::remove(&self.store.reply_timing_dir(), slug));
            let path = self.store.session_cache_dir().join(session_file_name(slug));
            cleanup = cleanup.and(remove_file(path));
        }
        cleanup.context("群成员已移除，部分会话数据清理失败")
    }

    fn group_draft(&mut self, id: Uuid, text: Option<String>, clear: bool) -> Result<Value> {
        if clear || text.is_some() {
            ensure!(!clear || text.is_none(), "--text 和 --clear 不能同时使用");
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
            self.store.library.group(id).context("找不到指定群聊")?;
        }
        if clear {
            let id = group_id.context("请指定要标记已读的群聊")?;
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
