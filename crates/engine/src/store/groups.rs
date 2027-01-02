use super::{Conversation, DefaultThoughtLevel, Library, Project, Store, WorkArea};
use crate::{agent::Agent, i18n::t};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const MEMBER_SLUG_PREFIX: &str = "group-member-";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct GroupSelection {
    pub id: Uuid,
    pub member: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Group {
    pub id: Uuid,
    pub name: String,
    pub members: Vec<GroupMember>,
    pub host: Option<String>,
}

fn is_auto_thought(level: &DefaultThoughtLevel) -> bool {
    *level == DefaultThoughtLevel::Auto
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupMember {
    pub slug: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "is_auto_thought")]
    pub effort: DefaultThoughtLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

impl GroupMember {
    pub fn new(slug: String, name: String) -> Self {
        Self {
            slug,
            name,
            model: None,
            effort: DefaultThoughtLevel::Auto,
            fast: None,
        }
    }

    pub fn has_config_override(&self) -> bool {
        self.model.as_deref().is_some_and(|m| !m.trim().is_empty())
            || self.effort != DefaultThoughtLevel::Auto
            || self.fast.is_some()
    }

    pub fn config_tuple(&self) -> (Option<&str>, DefaultThoughtLevel, Option<bool>) {
        (
            self.model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty()),
            self.effort,
            self.fast,
        )
    }

    pub fn new_slug() -> String {
        format!("{MEMBER_SLUG_PREFIX}{}", Uuid::new_v4().simple())
    }

    pub fn validate_name(name: &str) -> Result<&str> {
        ensure!(
            !name
                .chars()
                .any(|c| c == '@' || c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
            "{}",
            t(
                "Group member name cannot contain @ or control characters such as newlines",
                "群成员名称不能包含 @ 或换行等控制字符"
            )
        );
        let name = name.trim();
        ensure!(
            !name.is_empty(),
            "{}",
            t("Please enter a group member name", "请输入群成员名称")
        );
        ensure!(
            !name.split_whitespace().next().is_some_and(|word| {
                matches!(word, "全体" | "所有人" | "讨论" | "我")
                    || word.eq_ignore_ascii_case("all")
                    || word.eq_ignore_ascii_case("everyone")
                    || word.eq_ignore_ascii_case("discuss")
                    || word.eq_ignore_ascii_case("me")
            }),
            "{}",
            t(
                "Group member name cannot start with a reserved group keyword (\"all\", \"everyone\", \"discuss\", \"me\", \"全体\", \"所有人\", \"讨论\", or \"我\")",
                "群成员名称不能以群聊保留词「全体」「所有人」「讨论」或「我」开头"
            )
        );
        Ok(name)
    }

    pub fn default_name(base: &str, agent: Agent, taken: HashSet<String>) -> String {
        let base = Self::validate_name(base).unwrap_or_else(|_| agent.name());
        let mut name = base.to_owned();
        let mut number = 2;
        while taken.contains(&name.to_lowercase()) {
            name = format!("{base} {number}");
            number += 1;
        }
        name
    }
}

impl Group {
    fn has_member(&self, slug: &str) -> bool {
        self.members.iter().any(|member| member.slug == slug)
    }

    fn validate_member_names(&mut self) -> Result<()> {
        ensure!(
            !self.members.is_empty(),
            "{}",
            t(
                "A group chat requires at least one member",
                "群聊至少需要一名成员"
            )
        );
        let mut names = HashSet::new();
        for member in &mut self.members {
            let name = GroupMember::validate_name(&member.name)?;
            ensure!(
                names.insert(name.to_lowercase()),
                "{}",
                crate::tf!(
                    "Duplicate group member name: {name}",
                    "群成员名称重复：{name}"
                )
            );
            member.name = name.to_owned();
            member.model = member
                .model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_owned);
        }
        Ok(())
    }
}

impl Conversation {
    pub fn is_group_member(&self) -> bool {
        self.slug.starts_with(MEMBER_SLUG_PREFIX)
    }

    pub fn group_member(slug: String, name: String, agent: Agent, bot_id: Option<Uuid>) -> Self {
        let mut session = Self::new(slug, name, agent, false);
        session.closed = true;
        session.bot_id = bot_id;
        session
    }
}

impl Library {
    pub fn selected_group(&self) -> Option<Uuid> {
        self.group_selection.as_ref().map(|selection| selection.id)
    }

    pub fn active_group(&self) -> Option<Uuid> {
        self.group_selection
            .as_ref()
            .filter(|selection| selection.member.is_none())
            .map(|selection| selection.id)
    }

    pub fn groups(&self) -> impl Iterator<Item = (&Project, &WorkArea, &Group)> {
        self.workspaces().flat_map(|(project, workspace)| {
            workspace
                .groups
                .iter()
                .map(move |group| (project, workspace, group))
        })
    }

    pub fn ordered_groups(&self) -> Vec<(&Project, &WorkArea, &Group)> {
        let all: Vec<_> = self.groups().collect();
        if self.group_order.is_empty() {
            return all;
        }
        let mut ordered = Vec::with_capacity(all.len());
        let mut placed = HashSet::with_capacity(all.len());
        for id in &self.group_order {
            if let Some(entry) = all.iter().find(|(_, _, g)| g.id == *id)
                && placed.insert(*id)
            {
                ordered.push(*entry);
            }
        }
        for entry in all {
            if placed.insert(entry.2.id) {
                ordered.push(entry);
            }
        }
        ordered
    }

    pub fn reorder_group(&mut self, from_id: Uuid, to_id: Uuid) -> Result<bool> {
        if from_id == to_id {
            return Ok(false);
        }
        let mut order: Vec<Uuid> = self
            .ordered_groups()
            .into_iter()
            .map(|(_, _, g)| g.id)
            .collect();
        let from = order
            .iter()
            .position(|id| *id == from_id)
            .context(t("Group chat has been removed", "群聊已移除"))?;
        let to = order
            .iter()
            .position(|id| *id == to_id)
            .context(t("Group chat has been removed", "群聊已移除"))?;
        if !super::move_vec_item(&mut order, from, to) {
            return Ok(false);
        }
        self.group_order = order;
        Ok(true)
    }

    pub fn group(&self, id: Uuid) -> Option<(&WorkArea, &Group)> {
        self.groups()
            .find(|(_, _, group)| group.id == id)
            .map(|(_, workspace, group)| (workspace, group))
    }

    pub fn member_group(&self, slug: &str) -> Option<&Group> {
        self.workspaces()
            .flat_map(|(_, workspace)| &workspace.groups)
            .find(|group| group.has_member(slug))
    }

    pub fn group_member(&self, slug: &str) -> Option<&GroupMember> {
        self.workspaces()
            .flat_map(|(_, workspace)| &workspace.groups)
            .flat_map(|group| &group.members)
            .find(|member| member.slug == slug)
    }

    pub(super) fn group_uses_bot(&self, id: Uuid) -> bool {
        self.workspaces().any(|(_, workspace)| {
            workspace.sessions.iter().any(|session| {
                session.bot_id == Some(id)
                    && workspace
                        .groups
                        .iter()
                        .any(|group| group.has_member(&session.slug))
            })
        })
    }

    pub(super) fn ensure_standalone_sessions<'a>(
        &self,
        slugs: impl IntoIterator<Item = &'a str>,
    ) -> Result<()> {
        for slug in slugs {
            if let Some(group) = self.member_group(slug) {
                anyhow::bail!(
                    "{}",
                    crate::tf!(
                        "This chat belongs to group \"{}\"; please remove the member in the group",
                        "此会话属于群聊「{}」，请在群聊中移除成员",
                        group.name
                    )
                );
            }
        }
        Ok(())
    }
}

impl Store {
    pub fn select_group(&mut self, id: Option<Uuid>) -> Result<()> {
        let mut lib = self.library.clone();
        if let Some(id) = id {
            let (workspace, _) = lib
                .group(id)
                .context(t("Group chat has been removed", "群聊已移除"))?;
            let (p, w) = lib
                .find_workspace_index(&workspace.id, true)
                .context(t("Workspace has been removed", "工作区已移除"))?;
            lib.activate_workspace(p, w);
            lib.group_selection = Some(GroupSelection { id, member: None });
        } else {
            lib.group_selection = None;
        }
        self.save_fast(lib)
    }

    pub fn save_group(
        &mut self,
        workspace_id: &str,
        mut group: Group,
        mut additions: Vec<Conversation>,
    ) -> Result<()> {
        let (p, w) = self
            .library
            .find_workspace_index(workspace_id, true)
            .context(t("Workspace has been removed", "工作区已移除"))?;
        let project = &self.library.projects[p];
        let workspace = &project.workspaces[w];
        ensure!(
            self.library
                .group(group.id)
                .is_none_or(|(owner, _)| std::ptr::eq(owner, workspace)),
            "{}",
            t(
                "Group chat belongs to another workspace",
                "群聊属于其他工作区"
            )
        );
        group.name = group.name.trim().to_owned();
        ensure!(
            !group.name.is_empty(),
            "{}",
            t("Please enter a group chat name", "请输入群聊名称")
        );
        ensure!(
            !workspace.groups.iter().any(|existing| {
                existing.id != group.id && existing.name.eq_ignore_ascii_case(&group.name)
            }),
            "{}",
            t(
                "A group chat with this name already exists in the workspace",
                "工作区里已有同名群聊"
            )
        );
        group.validate_member_names()?;
        let members: HashMap<&str, &str> = group
            .members
            .iter()
            .map(|member| (member.slug.as_str(), member.name.as_str()))
            .collect();
        ensure!(
            members.len() == group.members.len(),
            "{}",
            t("Duplicate group member session", "群成员会话重复")
        );
        ensure!(
            group
                .host
                .as_deref()
                .is_none_or(|slug| members.contains_key(slug)),
            "{}",
            t(
                "Host must be a current group member",
                "主持人必须是当前群成员"
            )
        );

        let current = workspace.groups.iter().position(|item| item.id == group.id);
        let previous: HashSet<&str> = current
            .into_iter()
            .flat_map(|index| &workspace.groups[index].members)
            .map(|member| member.slug.as_str())
            .collect();
        let mut pending: HashSet<&str> = members
            .keys()
            .copied()
            .filter(|slug| !previous.contains(slug))
            .collect();
        ensure!(
            pending.len() == additions.len(),
            "{}",
            t(
                "New members must provide corresponding new sessions",
                "新增成员必须提供对应的新会话"
            )
        );
        if !additions.is_empty() {
            ensure!(
                workspace.directory(project).is_dir(),
                "{}",
                t("Workspace directory does not exist", "工作区目录不存在")
            );
        }
        for session in &mut additions {
            let slug = session.slug.as_str();
            ensure!(
                pending.remove(slug),
                "{}",
                crate::tf!(
                    "New session does not match group member: {slug}",
                    "新增会话与群成员不匹配：{slug}"
                )
            );
            ensure!(
                slug.strip_prefix(MEMBER_SLUG_PREFIX)
                    .and_then(|id| Uuid::try_parse(id).ok())
                    .is_some_and(|id| format!("{MEMBER_SLUG_PREFIX}{}", id.simple()) == slug),
                "{}",
                crate::tf!(
                    "Invalid group member session ID format: {slug}",
                    "群成员会话 ID 格式无效：{slug}"
                )
            );
            ensure!(
                self.library.member_group(slug).is_none()
                    && self.library.session_workspace(slug).is_none(),
                "{}",
                crate::tf!(
                    "Group member cannot use an existing session: {slug}",
                    "群成员不能使用已有会话：{slug}"
                )
            );
            ensure!(
                !session.archived && !session.draft && session.acp.is_none(),
                "{}",
                crate::tf!(
                    "Group member must use a new persistent session: {slug}",
                    "群成员必须使用新的持久会话：{slug}"
                )
            );
            if let Some(id) = session.bot_id {
                let bot = self
                    .library
                    .global_bot(id)
                    .context(t("Global Bot has been removed", "全局 Bot 已移除"))?;
                ensure!(
                    bot.agent == session.agent,
                    "{}",
                    t(
                        "Group member agent does not match the Bot's agent",
                        "群成员与 Bot 的智能体不匹配"
                    )
                );
            }
            session.closed = true;
        }
        for slug in previous
            .iter()
            .copied()
            .filter(|slug| members.contains_key(slug))
        {
            ensure!(
                workspace
                    .sessions
                    .iter()
                    .any(|session| { session.slug == slug && !session.draft && !session.archived }),
                "{}",
                crate::tf!(
                    "Group member session has changed: {slug}",
                    "群成员会话已变化：{slug}"
                )
            );
        }

        let removed = previous
            .into_iter()
            .filter(|slug| !members.contains_key(slug))
            .collect();
        let changed_configs: HashSet<&str> = current
            .into_iter()
            .flat_map(|index| &workspace.groups[index].members)
            .filter(|prev| {
                group
                    .members
                    .iter()
                    .find(|next| next.slug == prev.slug)
                    .is_some_and(|next| next.config_tuple() != prev.config_tuple())
            })
            .map(|prev| prev.slug.as_str())
            .collect();
        let mut lib = self.library.clone();
        let workspace = &mut lib.projects[p].workspaces[w];
        workspace.remove_group_member_sessions(&removed);
        workspace.sessions.extend(additions);
        for session in &mut workspace.sessions {
            if let Some(name) = members.get(session.slug.as_str()) {
                session.name = format!("{} · {name}", group.name);
            }
            if changed_configs.contains(session.slug.as_str()) {
                session.session_config = Default::default();
            }
        }
        let group_id = group.id;
        if let Some(index) = current {
            workspace.groups[index] = group;
        } else {
            workspace.groups.push(group);
            if !lib.group_order.is_empty() && !lib.group_order.contains(&group_id) {
                lib.group_order.push(group_id);
            }
        }
        if let Some(selection) = &mut lib.group_selection
            && selection
                .member
                .as_deref()
                .is_some_and(|slug| removed.contains(slug))
        {
            selection.member = None;
        }
        self.save(lib)
    }

    pub fn reorder_group(&mut self, from_id: Uuid, to_id: Uuid) -> Result<()> {
        let mut lib = self.library.clone();
        if !lib.reorder_group(from_id, to_id)? {
            return Ok(());
        }
        self.save(lib)
    }

    pub fn delete_group(&mut self, workspace_id: &str, id: Uuid) -> Result<()> {
        let (p, w) = self
            .library
            .find_workspace_index(workspace_id, true)
            .context(t("Workspace has been removed", "工作区已移除"))?;
        let mut lib = self.library.clone();
        let workspace = &mut lib.projects[p].workspaces[w];
        let index = workspace
            .groups
            .iter()
            .position(|group| group.id == id)
            .context(t(
                "Group chat in this workspace has been removed",
                "此工作区中的群聊已移除",
            ))?;
        let group = workspace.groups.remove(index);
        let slugs = group
            .members
            .iter()
            .map(|member| member.slug.as_str())
            .collect();
        workspace.remove_group_member_sessions(&slugs);
        if lib.selected_group() == Some(id) {
            lib.group_selection = None;
        }
        self.save(lib)
    }
}

impl WorkArea {
    fn remove_group_member_sessions(&mut self, slugs: &HashSet<&str>) {
        if slugs.is_empty() {
            return;
        }
        let selection = self.session().map(|session| session.slug.clone());
        self.sessions
            .retain(|session| !slugs.contains(session.slug.as_str()));
        if self.selected.is_some() {
            self.restore_selection(selection);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Bot, Checkout, SessionLaunch};
    use std::fs;

    fn member(name: &str, bot_id: Option<Uuid>) -> (GroupMember, Conversation) {
        let slug = format!("{MEMBER_SLUG_PREFIX}{}", Uuid::new_v4().simple());
        let session =
            Conversation::group_member(slug.clone(), name.into(), Agent::CodexChat, bot_id);
        let member = GroupMember::new(slug, name.into());
        (member, session)
    }

    #[test]
    fn workspace_without_groups_omits_the_field() -> Result<()> {
        let workspace: WorkArea = serde_json::from_value(serde_json::json!({
            "id": "scratch",
            "name": "对话",
            "sessions": [],
            "selected": null,
        }))?;
        assert!(workspace.groups.is_empty());
        assert!(serde_json::to_value(&workspace)?.get("groups").is_none());
        Ok(())
    }

    #[test]
    fn group_navigation_preserves_the_workspace_tab_across_restarts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("data");
        let mut store = Store::open(data.clone())?;
        store.add(dir.path())?;
        let project = store.library.selected.unwrap();
        store.create_workspace(project, "界面".into(), Checkout::Project)?;
        let owner = store.library.workspace().unwrap().id.clone();
        for slug in ["one", "two"] {
            store.create_session(
                &owner,
                slug.into(),
                slug.into(),
                Agent::CodexChat,
                SessionLaunch::Active,
            )?;
        }
        store.select_session("one")?;
        let (member, session) = member("秘书", None);
        let id = Uuid::new_v4();
        let group = Group {
            id,
            name: "测试群".into(),
            members: vec![member.clone()],
            host: None,
        };
        store.save_group(&owner, group, vec![session])?;
        store.create_workspace(project, "移动端".into(), Checkout::Project)?;
        drop(store);

        let mut store = Store::open(data.clone())?;
        assert_eq!(store.library.workspace().unwrap().name, "移动端");
        assert_eq!(store.library.groups().next().unwrap().2.id, id);
        store.select_group(Some(id))?;
        drop(store);

        let mut store = Store::open(data)?;
        assert_eq!(store.library.active_group(), Some(id));
        assert_eq!(store.library.workspace().unwrap().id, owner);
        assert!(store.library.session().is_none());
        store.select_session(&member.slug)?;
        assert_eq!(store.library.selected_group(), Some(id));
        assert!(store.library.active_group().is_none());
        assert_eq!(store.library.session().unwrap().slug, member.slug);
        let area = store.library.workspace().unwrap();
        assert_eq!(area.session().unwrap().slug, "one");
        assert_eq!(
            area.open_tabs()
                .map(|s| s.slug.as_str())
                .collect::<Vec<_>>(),
            ["one", "two"]
        );
        store.select_group(Some(id))?;
        store.select_group(None)?;
        assert_eq!(store.library.session().unwrap().slug, "one");
        store.select_session(&member.slug)?;
        store.select_workspace(project, 1)?;
        store.select_workspace(project, 0)?;
        assert!(store.library.selected_group().is_none());
        assert_eq!(store.library.session().unwrap().slug, "one");
        Ok(())
    }

    #[test]
    fn scratch_groups_persist_and_remove_member_sessions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path().to_owned())?;
        store.create_session(
            "scratch",
            "ordinary".into(),
            "普通会话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        let (host, host_session) = member("项目 主持", None);
        let (reviewer, reviewer_session) = member("代码 审阅", None);
        let group = Group {
            id: Uuid::new_v4(),
            name: "项目群".into(),
            host: Some(host.slug.clone()),
            members: vec![host.clone(), reviewer.clone()],
        };
        store.save_group(
            "scratch",
            group.clone(),
            vec![host_session, reviewer_session],
        )?;
        let (area, saved) = store.library.group(group.id).unwrap();
        assert_eq!(saved, &group);
        assert_eq!(area.open_tabs().count(), 1);
        assert!(
            area.sessions[1..]
                .iter()
                .all(|s| s.closed && !s.draft && !s.archived)
        );
        assert_eq!(area.sessions[1].name, "项目群 · 项目 主持");
        let saved_session = crate::acp::SavedSession {
            id: "group-reviewer".into(),
            cwd: store.library.directory().unwrap().to_path_buf(),
        };
        store.save_acp(&reviewer.slug, saved_session.clone())?;
        store.select_session(&host.slug)?;
        store.select_session(&reviewer.slug)?;
        drop(store);

        let mut store = Store::open(dir.path().to_owned())?;
        assert_eq!(store.library.member_group(&host.slug), Some(&group));
        assert_eq!(store.library.session().unwrap().slug, reviewer.slug);
        let mut edited = group.clone();
        edited.name = "日常群".into();
        edited.host = None;
        edited.members.remove(0);
        edited.members[0].name = "资深 审阅".into();
        let (new_member, new_session) = member("新成员", None);
        edited.members.push(new_member.clone());
        store.save_group("scratch", edited.clone(), vec![new_session])?;
        assert!(store.library.session_workspace(&host.slug).is_none());
        assert!(store.library.member_group(&host.slug).is_none());
        assert_eq!(store.library.member_group(&new_member.slug), Some(&edited));
        let selected = store.library.session().unwrap();
        assert_eq!(selected.slug, reviewer.slug);
        assert_eq!(selected.name, "日常群 · 资深 审阅");
        assert_eq!(selected.acp.as_ref(), Some(&saved_session));

        store.delete_group("scratch", group.id)?;
        drop(store);
        let store = Store::open(dir.path().to_owned())?;
        assert!(store.library.group(group.id).is_none());
        assert_eq!(store.library.sessions().count(), 1);
        assert_eq!(store.library.session().unwrap().slug, "ordinary");
        Ok(())
    }

    #[test]
    fn invalid_groups_leave_the_library_unchanged() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path().join("data"))?;
        store.add(dir.path())?;
        store.create_workspace(
            store.library.selected.unwrap(),
            "项目工作区".into(),
            Checkout::Project,
        )?;
        let workspace_id = store.library.workspace().unwrap().id.clone();
        let (first, first_session) = member("项目 主持", None);
        let group = Group {
            id: Uuid::new_v4(),
            name: "项目群".into(),
            host: Some(first.slug.clone()),
            members: vec![first.clone()],
        };
        store.save_group(&workspace_id, group.clone(), vec![first_session.clone()])?;
        let (other, other_session) = member("其他成员", None);
        store.create_session(
            "scratch",
            other.slug.clone(),
            "普通会话".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;
        let path = dir.path().join("data/library/workspace.json");
        let saved = fs::read(&path)?;
        let mut rejected = |workspace_id: &str, group: Group, additions| -> Result<()> {
            assert!(store.save_group(workspace_id, group, additions).is_err());
            assert_eq!(fs::read(&path)?, saved);
            Ok(())
        };

        rejected("missing", group.clone(), vec![])?;
        rejected("scratch", group.clone(), vec![])?;
        rejected(&workspace_id, group.clone(), vec![first_session.clone()])?;
        let mut invalid = group.clone();
        invalid.id = Uuid::new_v4();
        rejected(&workspace_id, invalid.clone(), vec![first_session.clone()])?;
        invalid.name = "新群".into();
        rejected("scratch", invalid.clone(), vec![first_session])?;
        invalid.host = None;
        invalid.members = vec![other];
        rejected(&workspace_id, invalid.clone(), vec![other_session])?;
        invalid.members.clear();
        rejected(&workspace_id, invalid, vec![])?;

        let (second, second_session) = member("第二名成员", None);
        let mut invalid = group.clone();
        invalid.members.push(second);
        rejected(&workspace_id, invalid.clone(), vec![])?;
        for name in [
            "项目 主持",
            "全体",
            "所有人 帮手",
            "讨论",
            "@主持",
            "主持\n",
        ] {
            invalid.members[1].name = name.into();
            rejected(&workspace_id, invalid.clone(), vec![second_session.clone()])?;
        }
        invalid.members[1].name = "第二名成员".into();
        invalid.members[1].slug = first.slug.clone();
        rejected(&workspace_id, invalid, vec![second_session])?;
        let mut invalid = group.clone();
        invalid.host = Some("unknown-host".into());
        rejected(&workspace_id, invalid, vec![])?;

        assert!(store.delete_group("scratch", group.id).is_err());
        assert_eq!(store.library.group(group.id).unwrap().1, &group);
        assert_eq!(fs::read(&path)?, saved);

        let backup = path.with_extension("backup");
        fs::rename(&path, &backup)?;
        fs::create_dir(&path)?;
        assert!(store.delete_group(&workspace_id, group.id).is_err());
        assert_eq!(store.library.member_group(&first.slug), Some(&group));
        assert!(store.library.session_workspace(&first.slug).is_some());
        assert_eq!(fs::read(backup)?, saved);
        Ok(())
    }

    #[test]
    fn group_members_and_their_bots_require_removal_from_the_group() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path().to_owned())?;
        let bot_id = Uuid::new_v4();
        let (member, mut session) = member("助手", Some(bot_id));
        let group = Group {
            id: Uuid::new_v4(),
            name: "项目群".into(),
            host: None,
            members: vec![member.clone()],
        };
        assert!(
            store
                .save_group("scratch", group.clone(), vec![session.clone()])
                .is_err()
        );
        store.save_global_bot(Bot {
            id: bot_id,
            name: "助手".into(),
            agent: Agent::CodexChat,
            prompt: "整理待办。".into(),
            defaults: Default::default(),
            avatar: None,
        })?;
        session.agent = Agent::AntigravityChat;
        assert!(
            store
                .save_group("scratch", group.clone(), vec![session.clone()])
                .is_err()
        );
        session.agent = Agent::CodexChat;
        store.save_group("scratch", group.clone(), vec![session])?;
        store.save_acp(
            &member.slug,
            crate::acp::SavedSession {
                id: "original-provider-session".into(),
                cwd: dir.path().to_owned(),
            },
        )?;
        let mut bot = store.library.global_bot(bot_id).unwrap().clone();
        bot.defaults.model = Some("deep".into());
        store.save_global_bot(bot.clone())?;
        assert!(
            store
                .library
                .session_workspace(&member.slug)
                .unwrap()
                .2
                .acp
                .is_some()
        );
        bot.agent = Agent::AntigravityChat;
        bot.defaults.model = None;
        store.save_global_bot(bot)?;
        let updated = store.library.session_workspace(&member.slug).unwrap().2;
        assert_eq!(updated.agent, Agent::AntigravityChat);
        assert_eq!(updated.bot_id, Some(bot_id));
        assert!(updated.acp.is_none());
        store.create_session(
            "scratch",
            "ordinary".into(),
            "普通会话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        let targets = ["ordinary".into(), member.slug.clone()];
        let path = dir.path().join("library/workspace.json");
        let saved = fs::read(&path)?;

        assert!(store.archive(&member.slug, true).is_err());
        assert!(store.delete_session(&member.slug).is_err());
        assert!(store.archive_sessions(&targets, true, &[]).is_err());
        assert!(store.delete_sessions(&targets).is_err());
        assert!(store.delete_global_bot(bot_id).is_err());
        assert_eq!(fs::read(path)?, saved);
        assert_eq!(store.library.session().unwrap().slug, "ordinary");
        store.delete_group("scratch", group.id)?;
        store.delete_global_bot(bot_id)?;
        Ok(())
    }

    #[test]
    fn reorder_groups_cross_workspace_and_prunes_deleted() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("data");
        let repo = dir.path().join("repo");
        fs::create_dir(&repo)?;
        let mut store = Store::open(data.clone())?;
        store.add(&repo)?;
        store.create_workspace(1, "主工作区".into(), crate::store::Checkout::Project)?;
        let ws_id = store.library.workspace().unwrap().id.clone();

        let (m1, s1) = member("甲", None);
        let g1 = Group {
            id: Uuid::new_v4(),
            name: "群一".into(),
            host: None,
            members: vec![m1],
        };
        let (m2, s2) = member("乙", None);
        let g2 = Group {
            id: Uuid::new_v4(),
            name: "群二".into(),
            host: None,
            members: vec![m2],
        };
        let (m3, s3) = member("丙", None);
        let g3 = Group {
            id: Uuid::new_v4(),
            name: "群三".into(),
            host: None,
            members: vec![m3],
        };

        store.save_group("scratch", g1.clone(), vec![s1])?;
        store.save_group(&ws_id, g2.clone(), vec![s2])?;
        store.save_group(&ws_id, g3.clone(), vec![s3])?;

        // Default order: g1 (scratch), g2 (ws), g3 (ws)
        let ids = |s: &Store| -> Vec<Uuid> {
            s.library
                .ordered_groups()
                .into_iter()
                .map(|(_, _, g)| g.id)
                .collect()
        };
        assert_eq!(ids(&store), vec![g1.id, g2.id, g3.id]);

        // Cross-workspace move: move g3 before g1
        store.reorder_group(g3.id, g1.id)?;
        assert_eq!(ids(&store), vec![g3.id, g1.id, g2.id]);

        // Deleting g1 prunes it from group_order
        store.delete_group("scratch", g1.id)?;
        assert_eq!(ids(&store), vec![g3.id, g2.id]);
        assert!(!store.library.group_order.contains(&g1.id));

        // Reopen preserves custom order
        drop(store);
        let reopened = Store::open(data)?;
        assert_eq!(ids(&reopened), vec![g3.id, g2.id]);
        Ok(())
    }
}
