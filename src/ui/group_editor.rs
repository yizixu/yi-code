use super::*;
use crate::store::{Bot, Conversation, DefaultThoughtLevel, Group, GroupMember, Library};
use gpui::{
    assets::IconName,
    component::popover::{Popover, PopoverState},
};

const IDENTITY_WIDTH: f32 = 132.;
const CONFIG_PICKER_WIDTH: f32 = 196.;

const THOUGHT_PILLS: [(DefaultThoughtLevel, &str, &str); 5] = [
    (DefaultThoughtLevel::Auto, "Default", "默认"),
    (DefaultThoughtLevel::Low, "Low", "Low"),
    (DefaultThoughtLevel::Medium, "Medium", "Medium"),
    (DefaultThoughtLevel::High, "High", "High"),
    (DefaultThoughtLevel::XHigh, "Extra", "Extra"),
];

fn effort_short_label(level: DefaultThoughtLevel) -> &'static str {
    match level {
        DefaultThoughtLevel::Auto => t("Default", "默认"),
        DefaultThoughtLevel::None => t("Off", "关闭"),
        DefaultThoughtLevel::Minimal => t("Min", "极低"),
        DefaultThoughtLevel::Low => "Low",
        DefaultThoughtLevel::Medium => "Medium",
        DefaultThoughtLevel::High => "High",
        DefaultThoughtLevel::XHigh => "Extra",
    }
}

fn no_host_label() -> &'static str {
    t("No host (broadcast to all)", "无主持人，发给全员")
}

pub(super) struct GroupEditor {
    workspace_id: Option<String>,
    pub(super) upgrade_from_slug: Option<String>,
    name: Entity<InputState>,
    model_search: Entity<InputState>,
    members: Vec<MemberDraft>,
    host: Option<String>,
    error: Option<String>,
}

struct MemberDraft {
    slug: String,
    nickname: Entity<InputState>,
    source: MemberSource,
    model: Option<String>,
    effort: DefaultThoughtLevel,
    fast: Option<bool>,
}

impl MemberDraft {
    fn agent(&self, library: &Library) -> Option<Agent> {
        match self.source {
            MemberSource::ExistingBot(id) | MemberSource::NewBot(id) => {
                library.global_bot(id).map(|bot| bot.agent)
            }
            MemberSource::ExistingAgent(agent) | MemberSource::NewAgent(agent) => Some(agent),
            MemberSource::Missing => None,
        }
    }

    fn is_bot(&self) -> bool {
        matches!(
            self.source,
            MemberSource::ExistingBot(_) | MemberSource::NewBot(_)
        )
    }

    fn has_override(&self) -> bool {
        self.model.as_deref().is_some_and(|m| !m.trim().is_empty())
            || self.effort != DefaultThoughtLevel::Auto
            || self.fast.is_some()
    }
}

enum MemberSource {
    ExistingBot(Uuid),
    ExistingAgent(Agent),
    Missing,
    NewBot(Uuid),
    NewAgent(Agent),
}

fn nickname_input(
    name: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<InputState> {
    let input = cx.new(|cx| {
        InputState::new(window, cx).placeholder(t("Enter member nickname", "输入成员昵称"))
    });
    input.update(cx, |input, cx| input.set_value(name.to_owned(), window, cx));
    cx.subscribe_in(&input, window, |workspace, _, event, _, cx| {
        if matches!(event, InputEvent::Change) {
            workspace.group_editor.error = None;
            cx.notify();
        }
    })
    .detach();
    input
}

impl GroupEditor {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let model_search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("Search model name or ID…", "搜索模型名称或 ID…"))
        });
        cx.observe(&model_search, |_, _, cx| cx.notify()).detach();
        Self {
            workspace_id: None,
            upgrade_from_slug: None,
            name: cx.new(|cx| {
                InputState::new(window, cx).placeholder(t("Enter group chat name", "输入群聊名称"))
            }),
            model_search,
            members: Vec::new(),
            host: None,
            error: None,
        }
    }

    pub(super) fn add_bot(&mut self, bot: &Bot, window: &mut Window, cx: &mut Context<Workspace>) {
        let taken: HashSet<_> = self
            .members
            .iter()
            .map(|member| member.nickname.read(cx).value().trim().to_lowercase())
            .collect();
        let name = GroupMember::default_name(&bot.name, bot.agent, taken);
        self.members.push(MemberDraft {
            slug: GroupMember::new_slug(),
            nickname: nickname_input(&name, window, cx),
            source: MemberSource::NewBot(bot.id),
            model: None,
            effort: DefaultThoughtLevel::Auto,
            fast: None,
        });
        self.error = None;
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn name_set_for_test(
        &mut self,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let value = value.to_owned();
        self.name.update(cx, |input, cx| {
            input.set_value(value, window, cx);
        });
    }

    #[cfg(test)]
    pub(super) fn set_member_config_for_test(
        &mut self,
        index: usize,
        model: Option<String>,
        effort: DefaultThoughtLevel,
        fast: Option<bool>,
    ) {
        if let Some(member) = self.members.get_mut(index) {
            member.model = model;
            member.effort = effort;
            member.fast = fast;
        }
    }

    pub(super) fn add_agent(
        &mut self,
        agent: Agent,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let taken: HashSet<_> = self
            .members
            .iter()
            .map(|member| member.nickname.read(cx).value().trim().to_lowercase())
            .collect();
        let name = GroupMember::default_name(agent.name(), agent, taken);
        self.members.push(MemberDraft {
            slug: GroupMember::new_slug(),
            nickname: nickname_input(&name, window, cx),
            source: MemberSource::NewAgent(agent),
            model: None,
            effort: DefaultThoughtLevel::Auto,
            fast: None,
        });
        self.error = None;
        cx.notify();
    }

    fn reorder_member_slot(&mut self, from: usize, to: usize) {
        crate::store::move_vec_item(&mut self.members, from, to);
    }

    fn finish(
        &self,
        id: Uuid,
        library: &Library,
        cx: &App,
    ) -> Result<(Group, Vec<Conversation>), String> {
        let name = self.name.read(cx).value();
        let name = name.trim();
        if name.is_empty() {
            return Err(t("Please enter a group chat name", "请输入群聊名称").into());
        }
        if self.members.is_empty() {
            return Err(t("Please add at least one member", "请至少添加一位群聊成员").into());
        }
        let mut taken = HashSet::new();
        let mut members = Vec::with_capacity(self.members.len());
        let mut additions = Vec::new();
        for (index, member) in self.members.iter().enumerate() {
            let raw = member.nickname.read(cx).value();
            let nickname = GroupMember::validate_name(&raw)
                .map_err(|error| tf!("Member {}: {error}", "成员 {}：{error}", index + 1))?;
            if !taken.insert(nickname.to_lowercase()) {
                return Err(tf!(
                    "Member nickname \"{nickname}\" already exists",
                    "成员昵称「{nickname}」已存在"
                ));
            }
            match &member.source {
                MemberSource::NewBot(bot_id) => {
                    let bot = library.global_bot(*bot_id).ok_or_else(|| {
                        tf!(
                            "The Bot for member \"{nickname}\" has been removed",
                            "成员「{nickname}」对应的 Bot 已移除"
                        )
                    })?;
                    additions.push(Conversation::group_member(
                        member.slug.clone(),
                        format!("{name} · {nickname}"),
                        bot.agent,
                        Some(bot.id),
                    ));
                }
                MemberSource::NewAgent(agent) => {
                    additions.push(Conversation::group_member(
                        member.slug.clone(),
                        format!("{name} · {nickname}"),
                        *agent,
                        None,
                    ));
                }
                MemberSource::ExistingBot(_)
                | MemberSource::ExistingAgent(_)
                | MemberSource::Missing => {}
            }
            members.push(GroupMember {
                slug: member.slug.clone(),
                name: nickname.to_owned(),
                model: member
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(str::to_owned),
                effort: member.effort,
                fast: member.fast,
            });
        }
        Ok((
            Group {
                id,
                name: name.to_owned(),
                members,
                host: self.host.clone(),
            },
            additions,
        ))
    }
}

impl Workspace {
    pub(super) fn begin_group_editor(
        &mut self,
        id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_ws_id = match id {
            Some(id) => self
                .view
                .library
                .group(id)
                .map(|(workspace, _)| workspace.id.clone()),
            None => self.view.library.workspace().map(|ws| ws.id.clone()),
        };
        let Some(workspace_id) = target_ws_id else {
            self.close_form(window, cx);
            self.error = Some(if id.is_some() {
                t("Group chat has been removed", "群聊已移除").into()
            } else {
                t(
                    "Please select a workspace for the group chat",
                    "请选择群聊所属的工作区",
                )
                .into()
            });
            cx.notify();
            return;
        };
        self.begin_group_editor_in(workspace_id, id, window, cx);
    }

    pub(super) fn begin_group_editor_in(
        &mut self,
        workspace_id: String,
        id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let library = &self.view.library;
        let target = match id {
            Some(id) => library
                .group(id)
                .map(|(workspace, group)| (workspace, Some(group))),
            None => library
                .workspace_by_id(&workspace_id)
                .map(|workspace| (workspace, None)),
        };
        let Some((workspace, group)) = target else {
            self.close_form(window, cx);
            self.error = Some(if id.is_some() {
                t("Group chat has been removed", "群聊已移除").into()
            } else {
                t("Workspace has been removed", "工作区已移除").into()
            });
            cx.notify();
            return;
        };
        let editor = &mut self.group_editor;
        editor.workspace_id = Some(workspace.id.clone());
        editor.upgrade_from_slug = None;
        editor.members = group
            .into_iter()
            .flat_map(|group| &group.members)
            .map(|member| {
                let session = workspace.sessions.iter().find(|s| s.slug == member.slug);
                MemberDraft {
                    slug: member.slug.clone(),
                    nickname: nickname_input(&member.name, window, cx),
                    source: match session {
                        Some(s) => s.bot_id.map_or(
                            MemberSource::ExistingAgent(s.agent),
                            MemberSource::ExistingBot,
                        ),
                        None => MemberSource::Missing,
                    },
                    model: member.model.clone(),
                    effort: member.effort,
                    fast: member.fast,
                }
            })
            .collect();
        editor.host = group.and_then(|group| group.host.clone());
        editor.error = None;
        editor.name.update(cx, |input, cx| {
            input.set_value(group.map_or("", |group| group.name.as_str()), window, cx);
        });
        editor.name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn begin_upgrade_session_to_group(
        &mut self,
        slug: &str,
        extra_bot: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_command.is_some() || self.connection.is_some() || !self.can_write() {
            return;
        }
        let Some((_, workspace, session)) = self.view.library.session_workspace(slug) else {
            return;
        };
        let ws_id = workspace.id.clone();
        let origin_slug = session.slug.clone();
        let origin_name = session.name.clone();
        let origin_agent = session.agent;
        let origin_bot_id = session
            .bot_id
            .filter(|id| self.view.library.global_bot(*id).is_some());
        let taken_names: HashSet<String> = workspace
            .groups
            .iter()
            .map(|g| g.name.to_lowercase())
            .collect();
        let mut group_name = origin_name.clone();
        if taken_names.contains(&group_name.to_lowercase()) {
            let base = tf!("{origin_name} · Collab", "{origin_name} · 协作");
            group_name = base.clone();
            let mut n = 2usize;
            while taken_names.contains(&group_name.to_lowercase()) {
                group_name = format!("{base} {n}");
                n += 1;
            }
        }
        let origin_bot = origin_bot_id.and_then(|id| self.view.library.global_bot(id).cloned());
        let extra = extra_bot
            .filter(|id| Some(*id) != origin_bot_id)
            .and_then(|id| self.view.library.global_bot(id).cloned());

        self.form_backdrop = None;
        self.panels.expanded = false;
        self.form = Some(Form::GroupEditor(None));
        self.error = None;
        self.group_editor.workspace_id = Some(ws_id);
        self.group_editor.upgrade_from_slug = Some(origin_slug);
        self.group_editor.members.clear();
        self.group_editor.host = None;
        self.group_editor.error = None;
        self.group_editor.name.update(cx, |input, cx| {
            input.set_value(group_name, window, cx);
        });
        if let Some(bot) = origin_bot {
            self.group_editor.add_bot(&bot, window, cx);
        } else {
            self.group_editor.add_agent(origin_agent, window, cx);
        }
        if let Some(first_slug) = self.group_editor.members.first().map(|m| m.slug.clone()) {
            self.group_editor.host = Some(first_slug);
        }
        if let Some(bot) = extra {
            self.group_editor.add_bot(&bot, window, cx);
        }
        self.group_editor.name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn invite_bot_to_active_thread(
        &mut self,
        bot_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_command.is_some() || self.connection.is_some() || !self.can_write() {
            return;
        }
        let Some(bot) = self.view.library.global_bot(bot_id).cloned() else {
            return;
        };
        if let Some(gid) = self.view.library.active_group() {
            self.form_backdrop = None;
            self.panels.expanded = false;
            self.form = Some(Form::GroupEditor(Some(gid)));
            self.error = None;
            self.begin_group_editor(Some(gid), window, cx);
            let exists = self.group_editor.members.iter().any(|m| {
                matches!(
                    m.source,
                    MemberSource::ExistingBot(id) | MemberSource::NewBot(id) if id == bot_id
                )
            });
            if !exists {
                self.group_editor.add_bot(&bot, window, cx);
            }
            return;
        }
        if let Some(slug) = self.view.library.session().map(|s| s.slug.clone()) {
            self.begin_upgrade_session_to_group(&slug, Some(bot_id), window, cx);
        }
    }

    pub(super) fn save_group_editor(&mut self, cx: &mut Context<Self>) {
        let Some(Form::GroupEditor(editing)) = self.form.as_ref() else {
            return;
        };
        if self.pending_command.is_some() || self.tx.is_none() {
            return;
        }
        let editor = &mut self.group_editor;
        let Some(workspace_id) = editor.workspace_id.clone() else {
            return;
        };
        let upgrade_from = editor.upgrade_from_slug.clone();
        let result = if self.view.library.workspace_by_id(&workspace_id).is_none() {
            Err(t("Workspace has been removed", "工作区已移除").into())
        } else if editing.is_some_and(|id| self.view.library.group(id).is_none()) {
            Err(t("Group chat has been removed", "群聊已移除").into())
        } else {
            editor.finish(editing.unwrap_or_else(Uuid::new_v4), &self.view.library, cx)
        };
        match result {
            Ok((group, additions)) => {
                editor.error = None;
                self.pending_group_upgrade = upgrade_from.and_then(|slug| {
                    let (_, _, session) = self.view.library.session_workspace(&slug)?;
                    let title = session.name.clone();
                    let context = self.extract_session_context_summary(&slug);
                    Some((slug, title, context))
                });
                self.submit_group(workspace_id, group, additions, cx);
            }
            Err(error) => editor.error = Some(error),
        }
        cx.notify();
    }

    pub(super) fn group_editor_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let editing = match self.form.as_ref() {
            Some(Form::GroupEditor(id)) => *id,
            _ => None,
        };
        let busy = self.pending_command.is_some() || self.tx.is_none();
        let upgrading = editing.is_none() && self.group_editor.upgrade_from_slug.is_some();
        col()
            .gap_4()
            .p_5()
            .child(div().pr_8().child(heading(if editing.is_some() {
                t("Edit Group Chat", "编辑群聊")
            } else if upgrading {
                t(
                    "Invite Members · Upgrade to Group Chat",
                    "拉入成员 · 升级为多人协作",
                )
            } else {
                t("New Group Chat", "新建群聊")
            })))
            .when(upgrading, |d| {
                d.child(
                    row()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .rounded(px(10.))
                        .bg(cx.theme().ring.opacity(0.10))
                        .border_1()
                        .border_color(cx.theme().ring.opacity(0.28))
                        .text_xs()
                        .text_color(cx.theme().foreground)
                        .child(
                            Icon::new(IconName::Sparkles)
                                .with_size(px(14.))
                                .text_color(cx.theme().ring),
                        )
                        .child(t(
                            "Recent messages from the current chat will be seeded automatically for all members.",
                            "当前单聊的历史上下文将自动同步给所有群成员。",
                        )),
                )
            })
            .child(
                row()
                    .gap_3()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .child(hint(t("Group Chat Name", "群聊名称"), cx))
                            .child(
                                div()
                                    .w_full()
                                    .debug_selector(|| "group-editor-name-input".into())
                                    .child(
                                        Input::new(&self.group_editor.name)
                                            .h(px(ACTION_HEIGHT))
                                            .aria_label(t("Group chat name", "群聊名称"))
                                            .disabled(busy),
                                    ),
                            ),
                    )
                    .child(self.group_host_picker(busy, cx)),
            )
            .child(self.group_member_list(busy, window, cx))
            .when_some(self.group_editor.error.as_deref(), |d, error| {
                d.child(error_message("group-editor-error", error, cx))
            })
            .child(self.group_editor_actions(editing, busy, cx))
    }

    fn group_host_picker(&self, busy: bool, cx: &Context<Self>) -> Div {
        let editor = &self.group_editor;
        let selected = editor.host.clone();
        let no_host = no_host_label();
        let mut options = vec![(None, no_host.to_owned())];
        for (index, member) in editor.members.iter().enumerate() {
            let nickname = member.nickname.read(cx).value();
            let name = if nickname.trim().is_empty() {
                tf!("Member {}", "成员 {}", index + 1)
            } else {
                nickname.trim().to_owned()
            };
            options.push((Some(member.slug.clone()), name));
        }
        let label = options
            .iter()
            .find(|(slug, _)| *slug == selected)
            .map_or(no_host, |(_, name)| name.as_str())
            .to_owned();
        let weak = cx.weak_entity();
        let picker = Button::new("group-host")
            .debug_selector(|| "group-editor-host-picker".into())
            .w_full()
            .h(px(ACTION_HEIGHT))
            .dropdown_caret(true)
            .accessibility_label(tf!("Group chat host · {label}", "群聊主持人 · {label}"))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .disabled(busy || editor.members.is_empty())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                menu = menu
                    .scrollable(true)
                    .max_h(px(260.))
                    .min_w(px(200.))
                    .max_w(px(340.));
                for (slug, name) in &options {
                    let weak = weak.clone();
                    let slug = slug.clone();
                    menu = menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(slug == selected)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.group_editor.host = slug.clone();
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            });
        col()
            .w(px(210.))
            .flex_shrink_0()
            .gap_1p5()
            .child(hint(t("Host", "主持人"), cx))
            .child(picker)
    }

    fn group_bot_picker(&self, busy: bool, cx: &Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        Button::new("group-add-bot")
            .icon(IconName::Plus)
            .label(t("Add Member", "添加成员"))
            .accessibility_label(t("Add Member", "添加成员"))
            .dropdown_caret(true)
            .small()
            .disabled(busy)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                menu = menu
                    .scrollable(true)
                    .max_h(px(300.))
                    .min_w(px(200.))
                    .max_w(px(340.));
                let Some(workspace) = weak.upgrade() else {
                    return menu;
                };
                let (bots, agents): (Vec<(Uuid, String)>, Vec<Agent>) = {
                    let s = workspace.read(cx);
                    let bots = s
                        .view
                        .library
                        .global_bots
                        .iter()
                        .map(|b| (b.id, b.name.clone()))
                        .collect();
                    let mut agents: Vec<Agent> = Agent::ALL
                        .into_iter()
                        .filter(|a| s.settings.provider_enabled(*a))
                        .collect();
                    if agents.is_empty() {
                        agents.push(s.agent);
                    }
                    (bots, agents)
                };
                if !bots.is_empty() {
                    for (id, name) in bots {
                        let weak = weak.clone();
                        menu = menu.item(PopupMenuItem::new(name).icon(IconName::Bot).on_click(
                            move |_, window, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    if let Some(bot) = s.view.library.global_bot(id).cloned() {
                                        s.group_editor.add_bot(&bot, window, cx);
                                    }
                                });
                            },
                        ));
                    }
                    menu = menu.separator();
                }
                for agent in agents {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(agent.name())
                            .icon(agent_icon(agent, cx))
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.group_editor.add_agent(agent, window, cx);
                                });
                            }),
                    );
                }
                menu
            })
    }

    fn group_member_list(&self, busy: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let editor = &self.group_editor;
        let list_id = drag_sort::SortListId::GroupMembers;
        let can_reorder = !busy && editor.members.len() > 1;
        let mut member_rows = Vec::with_capacity(editor.members.len());
        for (index, member) in editor.members.iter().enumerate() {
            let motion = drag_sort::slot_motion(&list_id, index, window, cx);
            let row_el = self.group_member_row(index, member, busy, cx);
            member_rows.push(drag_sort::wrap_animated_slot(row_el, motion, px(8.), cx));
        }
        let rows_col = col()
            .gap_2()
            .on_children_prepainted(|bounds, _, cx| {
                drag_sort::record_layout(
                    drag_sort::SortListId::GroupMembers,
                    drag_sort::SortAxis::Vertical,
                    bounds,
                    cx,
                );
            })
            .when(can_reorder, |c| {
                c.on_drag_move(cx.listener(
                    |_, event: &DragMoveEvent<drag_sort::DragGroupMember>, _, cx| {
                        if drag_sort::update_pointer(
                            &drag_sort::SortListId::GroupMembers,
                            event.event.position,
                            None,
                            cx,
                        ) {
                            cx.notify();
                        }
                    },
                ))
                .can_drop(|drag, _, _| drag.downcast_ref::<drag_sort::DragGroupMember>().is_some())
                .on_drop(cx.listener(
                    |s, _: &drag_sort::DragGroupMember, _, cx| {
                        if let Some((from, to)) =
                            drag_sort::take_drop(&drag_sort::SortListId::GroupMembers, cx)
                            && from != to
                        {
                            s.group_editor.reorder_member_slot(from, to);
                            cx.notify();
                        }
                    },
                ))
            })
            .children(member_rows);

        col()
            .gap_2()
            .child(
                row()
                    .justify_between()
                    .child(hint(t("Members", "群成员"), cx))
                    .child(self.group_bot_picker(busy, cx)),
            )
            .when(editor.members.is_empty(), |list| {
                let message = t(
                    "Add at least one Bot or native agent to join the group chat.",
                    "请至少添加一位 Bot 或原生智能体加入群聊。",
                );
                list.child(
                    row()
                        .justify_center()
                        .py_5()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(hint(message, cx)),
                )
            })
            .when(!editor.members.is_empty(), |list| {
                list.child(
                    row()
                        .gap_2()
                        .child(
                            div()
                                .w(px(IDENTITY_WIDTH))
                                .flex_shrink_0()
                                .child(hint(t("Identity", "成员身份"), cx)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(hint(t("Nickname", "群内昵称"), cx)),
                        )
                        .child(
                            div()
                                .w(px(CONFIG_PICKER_WIDTH))
                                .flex_shrink_0()
                                .child(hint(t("Model & Thinking", "模型与思考"), cx)),
                        )
                        .child(div().w(px(ACTION_HEIGHT)).flex_shrink_0()),
                )
            })
            .when(!editor.members.is_empty(), |list| list.child(rows_col))
    }

    fn group_member_row(
        &self,
        index: usize,
        member: &MemberDraft,
        busy: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let number = index + 1;
        let remove_slug = member.slug.clone();
        let library = &self.view.library;
        let (icon, identity, ghost_icon): (AnyElement, &str, drag_sort::GhostIcon) =
            match member.source {
                MemberSource::NewBot(id) | MemberSource::ExistingBot(id) => {
                    if let Some(bot) = library.global_bot(id) {
                        let av = bot.resolved_avatar();
                        (
                            super::bots::bot_pixel_avatar(av, px(18.), px(5.)).into_any_element(),
                            bot.name.as_str(),
                            drag_sort::GhostIcon::BotAvatar(av),
                        )
                    } else {
                        (
                            Icon::new(IconName::Bot)
                                .with_size(px(16.))
                                .text_color(cx.theme().ring)
                                .into_any_element(),
                            t("Bot removed", "Bot 已移除"),
                            drag_sort::GhostIcon::Asset(IconName::Bot),
                        )
                    }
                }
                MemberSource::ExistingAgent(agent) | MemberSource::NewAgent(agent) => (
                    agent_icon(agent, cx).with_size(px(16.)).into_any_element(),
                    agent.name(),
                    drag_sort::GhostIcon::Agent(agent),
                ),
                MemberSource::Missing => (
                    Icon::new(IconName::Bot)
                        .with_size(px(16.))
                        .into_any_element(),
                    t("Member removed", "成员已移除"),
                    drag_sort::GhostIcon::Asset(IconName::Bot),
                ),
            };
        let can_reorder = !busy && self.group_editor.members.len() > 1;
        let drag_label = {
            let trimmed = member.nickname.read(cx).value().trim().to_owned();
            if trimmed.is_empty() {
                SharedString::from(tf!("Member {number}", "成员 {number}"))
            } else {
                SharedString::from(trimmed)
            }
        };
        let spec = drag_sort::GhostSpec {
            label: drag_label,
            subtitle: None,
            icon: ghost_icon,
            icon_color: Some(cx.theme().ring),
            size: None,
            max_height: Some(px(ACTION_HEIGHT)),
            radius: px(8.),
            compact: false,
            frosted: self.settings.appearance.frosted_glass,
        };
        let nickname = Input::new(&member.nickname)
            .h(px(ACTION_HEIGHT))
            .aria_label(tf!("Member nickname {number}", "成员昵称 {number}"))
            .disabled(busy);
        row()
            .id(SharedString::from(member.slug.clone()))
            .gap_2()
            .when(can_reorder, |r| {
                r.on_drag(
                    drag_sort::DragGroupMember { slot: index, spec },
                    |drag, _, _, cx| {
                        let mut spec = drag.spec.clone();
                        spec.size = drag_sort::begin_drag(
                            drag_sort::SortListId::GroupMembers,
                            drag_sort::SortAxis::Vertical,
                            drag.slot,
                            cx,
                        );
                        drag_sort::DragGhost::spawn(spec, cx)
                    },
                )
            })
            .child(
                row()
                    .w(px(IDENTITY_WIDTH))
                    .flex_shrink_0()
                    .gap_2()
                    .when(can_reorder, |r| {
                        r.cursor_grab().child(drag_sort::drag_grip(
                            cx.theme().muted_foreground.opacity(0.45),
                        ))
                    })
                    .child(icon)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(identity.to_owned()),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .debug_selector(move || format!("group-editor-nickname-{index}"))
                    .child(nickname),
            )
            .child(self.group_member_config_picker(index, member, busy, cx))
            .child(
                Button::new(("group-remove-member", index))
                    .debug_selector(move || format!("group-editor-remove-{index}"))
                    .icon(IconName::Trash)
                    .accessibility_label(tf!("Remove member {number}", "移除成员 {number}"))
                    .tooltip(t("Remove member", "移除成员"))
                    .size(px(ACTION_HEIGHT))
                    .flex_shrink_0()
                    .danger()
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        let editor = &mut s.group_editor;
                        if editor.host.as_ref() == Some(&remove_slug) {
                            editor.host = None;
                        }
                        editor.members.retain(|member| member.slug != remove_slug);
                        editor.error = None;
                        cx.notify();
                    })),
            )
    }

    fn member_model_display_name(&self, agent: Agent, model_id: &str) -> String {
        let trimmed = model_id.trim();
        self.available_models_for_agent(agent)
            .into_iter()
            .find(|m| m.value.eq_ignore_ascii_case(trimmed))
            .map(|m| m.name)
            .unwrap_or_else(|| trimmed.to_owned())
    }

    fn member_speed_support(&self, agent: Agent, effective_model: Option<&str>) -> Option<bool> {
        let models = self.available_models_for_agent(agent);
        if models.is_empty() {
            return None;
        }
        match effective_model.map(str::trim).filter(|m| !m.is_empty()) {
            Some(id) => models
                .iter()
                .find(|m| m.value.eq_ignore_ascii_case(id))
                .or_else(|| models.iter().find(|m| m.name.eq_ignore_ascii_case(id)))
                .and_then(|m| m.supports_fast),
            None => {
                let support = models.first()?.supports_fast;
                support.filter(|_| models.iter().all(|m| m.supports_fast == support))
            }
        }
    }

    fn group_member_config_picker(
        &self,
        index: usize,
        member: &MemberDraft,
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let agent = member.agent(&self.view.library);
        let inherited_model = match member.source {
            MemberSource::ExistingBot(id) | MemberSource::NewBot(id) => self
                .view
                .library
                .global_bot(id)
                .and_then(|bot| bot.defaults.model.as_deref())
                .or_else(|| agent.and_then(|a| self.settings.chat_defaults.default_model(a))),
            _ => agent.and_then(|a| self.settings.chat_defaults.default_model(a)),
        };
        let has_override = member.has_override();
        let summary = if let Some(agent) = agent {
            let mut parts: Vec<String> = Vec::new();
            if let Some(model) = member
                .model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
            {
                parts.push(self.member_model_display_name(agent, model));
            } else if has_override {
                parts.push(t("Default model", "默认模型").into());
            }
            if member.effort != DefaultThoughtLevel::Auto {
                parts.push(effort_short_label(member.effort).into());
            }
            if let Some(fast) = member.fast {
                parts.push(if fast {
                    t("Fast", "快速").into()
                } else {
                    t("Std", "标准").into()
                });
            }
            if parts.is_empty() {
                if let Some(model) = inherited_model {
                    tf!(
                        "Default · {}",
                        "默认 · {}",
                        self.member_model_display_name(agent, model)
                    )
                } else if member.is_bot() {
                    t("Follow Bot default", "跟随 Bot 默认").into()
                } else {
                    t("Follow global default", "跟随全局默认").into()
                }
            } else {
                parts.join(" · ")
            }
        } else {
            t("Unavailable", "不可用").into()
        };

        let trigger = Button::new(("group-member-config-btn", index))
            .debug_selector(move || format!("group-editor-config-{index}"))
            .w(px(CONFIG_PICKER_WIDTH))
            .h(px(ACTION_HEIGHT))
            .flex_shrink_0()
            .dropdown_caret(true)
            .disabled(busy || agent.is_none())
            .accessibility_label(tf!(
                "Member model and thinking · {summary}",
                "成员模型与思考 · {summary}"
            ))
            .tooltip(summary.clone())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(if has_override {
                        cx.theme().foreground
                    } else {
                        surfaces.sub
                    })
                    .child(summary),
            );

        let Some(agent) = agent else {
            return trigger.into_any_element();
        };
        let member_slug = member.slug.clone();
        let popover_bg = cx.theme().popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let weak_open = cx.weak_entity();
        let weak_content = cx.weak_entity();
        let slug_content = member_slug.clone();

        Popover::new(SharedString::from(format!(
            "group-member-config-popover-{member_slug}"
        )))
        .anchor(Anchor::TopRight)
        .offset(px(6.))
        .p_0()
        .w(px(308.))
        .bg(popover_bg)
        .rounded(px(14.))
        .border_1()
        .border_color(line)
        .shadow(shadow)
        .on_open_change(move |open, window, cx| {
            if *open {
                let _ = weak_open.update(cx, |s, cx| {
                    s.group_editor.model_search.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                        input.focus(window, cx);
                    });
                    if agent == Agent::CodexChat
                        && s.ui_state
                            .known_models
                            .get(settings::provider_config_key(agent))
                            .is_none_or(|models| models.iter().all(|m| m.supports_fast.is_none()))
                    {
                        s.probe_codex_models(cx);
                    }
                    cx.notify();
                });
            }
        })
        .trigger(trigger)
        .content(move |_, _, cx| {
            let popover = cx.weak_entity();
            if let Some(workspace) = weak_content.upgrade() {
                workspace.read(cx).render_group_member_config_popover(
                    &slug_content,
                    weak_content.clone(),
                    popover,
                    cx,
                )
            } else {
                div()
            }
        })
        .into_any_element()
    }

    fn render_group_member_config_popover(
        &self,
        member_slug: &str,
        weak: WeakEntity<Self>,
        popover: WeakEntity<PopoverState>,
        cx: &App,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let Some((member_idx, member)) = self
            .group_editor
            .members
            .iter()
            .enumerate()
            .find(|(_, m)| m.slug == member_slug)
        else {
            return col()
                .p_3()
                .child(hint(t("Member unavailable", "成员不可用"), cx).text_xs());
        };
        let Some(agent) = member.agent(&self.view.library) else {
            return col()
                .p_3()
                .child(hint(t("Provider unavailable", "供应商不可用"), cx).text_xs());
        };

        let is_bot = member.is_bot();
        let inherited_model = match member.source {
            MemberSource::ExistingBot(id) | MemberSource::NewBot(id) => self
                .view
                .library
                .global_bot(id)
                .and_then(|bot| bot.defaults.model.as_deref())
                .or_else(|| self.settings.chat_defaults.default_model(agent)),
            _ => self.settings.chat_defaults.default_model(agent),
        };
        let current_model = member
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        let effective_model = current_model.or(inherited_model);
        let has_override = member.has_override();
        let bound_name = agent.name().to_owned();
        let status_label = if has_override {
            t("Custom member settings", "已自定义成员参数").to_owned()
        } else if is_bot {
            t("Following Bot defaults", "跟随 Bot 默认配置").to_owned()
        } else {
            tf!("Bound to {bound_name}", "成员已绑定 {bound_name}")
        };

        let slug_reset = member_slug.to_owned();
        let weak_reset = weak.clone();
        let header = row()
            .w_full()
            .px_2p5()
            .py_2()
            .justify_between()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .items_center()
                    .p(px(3.))
                    .rounded(px(10.))
                    .bg(surfaces.inset)
                    .border_1()
                    .border_color(surfaces.line)
                    .child(
                        div()
                            .id(("group-member-bound-provider", member_idx))
                            .w(px(32.))
                            .h(px(26.))
                            .rounded(px(7.))
                            .border_1()
                            .bg(surfaces.tab_active_bg)
                            .border_color(surfaces.tab_active_border)
                            .text_color(surfaces.tab_active_fg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                agent_icon(agent, cx)
                                    .with_size(px(15.))
                                    .text_color(surfaces.tab_active_agent),
                            )
                            .tooltip(move |w, cx| Tooltip::new(bound_name.clone()).build(w, cx)),
                    ),
            )
            .child(
                row()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(surfaces.soft)
                            .child(status_label),
                    )
                    .when(has_override, |r| {
                        r.child(
                            Button::new(("group-member-config-reset", member_idx))
                                .ghost()
                                .xsmall()
                                .h(px(22.))
                                .px_1p5()
                                .rounded(px(6.))
                                .label(t("Reset", "重置"))
                                .on_click(move |_, _, cx| {
                                    let _ = weak_reset.update(cx, |s, cx| {
                                        if let Some(m) = s
                                            .group_editor
                                            .members
                                            .iter_mut()
                                            .find(|m| m.slug == slug_reset)
                                        {
                                            m.model = None;
                                            m.effort = DefaultThoughtLevel::Auto;
                                            m.fast = None;
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                    }),
            );

        let query = self.group_editor.model_search.read(cx).value().to_string();
        let trimmed_query = query.trim();
        let choices = self.available_models_for_agent(agent);
        let filtered: Vec<_> = choices
            .iter()
            .enumerate()
            .filter(|(_, choice)| {
                acp_chat::model_matches_query(&choice.name, &choice.value, &query)
            })
            .collect();
        let total_count = choices.len();
        let matched_count = filtered.len();
        let has_query = !trimmed_query.is_empty();
        let exact_match = has_query
            && choices.iter().any(|c| {
                c.value.eq_ignore_ascii_case(trimmed_query)
                    || c.name.eq_ignore_ascii_case(trimmed_query)
            });

        let search_bar = row()
            .w_full()
            .h(px(32.))
            .px_2()
            .gap_1p5()
            .items_center()
            .rounded(px(9.))
            .bg(surfaces.inset)
            .border_1()
            .border_color(surfaces.line)
            .child(
                Icon::new(IconName::Search)
                    .with_size(px(13.))
                    .text_color(surfaces.sub)
                    .flex_shrink_0(),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.group_editor.model_search)
                        .appearance(false)
                        .cleanable(true)
                        .h(px(28.))
                        .aria_label(t("Search models", "搜索模型")),
                ),
            )
            .when(has_query && total_count > 0, |r| {
                r.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_family(mono_font(cx))
                        .text_color(if matched_count == 0 {
                            surfaces.negative
                        } else {
                            surfaces.soft
                        })
                        .child(format!("{matched_count}/{total_count}")),
                )
            });

        let mut rows: Vec<AnyElement> = Vec::new();
        if !has_query {
            let selected = current_model.is_none();
            let weak_default = weak.clone();
            let slug_default = member_slug.to_owned();
            let default_label = if is_bot {
                t("Follow Bot default", "跟随 Bot 默认")
            } else {
                t("Follow global default", "跟随全局默认")
            };
            let inherited_display =
                inherited_model.map(|m| self.member_model_display_name(agent, m));
            rows.push(
                div()
                    .id(("group-member-model-default", member_idx))
                    .role(Role::MenuItem)
                    .w_full()
                    .min_h(px(32.))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .cursor_pointer()
                    .when(selected, |d| {
                        d.bg(cx.theme().ring.opacity(0.11))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .hover(|s| s.bg(surfaces.tint))
                    .on_click(move |_, _, cx| {
                        let _ = weak_default.update(cx, |s, cx| {
                            if let Some(m) = s
                                .group_editor
                                .members
                                .iter_mut()
                                .find(|m| m.slug == slug_default)
                            {
                                m.model = None;
                                cx.notify();
                            }
                        });
                    })
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(default_label),
                            )
                            .when_some(inherited_display, |r, name| {
                                r.child(
                                    div()
                                        .text_xs()
                                        .text_color(surfaces.sub)
                                        .truncate()
                                        .child(name),
                                )
                            }),
                    )
                    .when(selected, |d| {
                        d.child(
                            Icon::new(IconName::Check)
                                .xsmall()
                                .text_color(cx.theme().ring)
                                .flex_shrink_0(),
                        )
                    })
                    .into_any_element(),
            );
        }

        for (idx, choice) in filtered {
            let selected = current_model.is_some_and(|m| m.eq_ignore_ascii_case(&choice.value));
            let value = choice.value.clone();
            let supports_fast = choice.supports_fast;
            let weak_click = weak.clone();
            let slug_click = member_slug.to_owned();
            rows.push(
                div()
                    .id(("group-member-model-choice", member_idx * 1000 + idx))
                    .role(Role::MenuItem)
                    .w_full()
                    .min_h(px(32.))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .cursor_pointer()
                    .when(selected, |d| {
                        d.bg(cx.theme().ring.opacity(0.11))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .hover(|s| s.bg(surfaces.tint))
                    .on_click(move |_, _, cx| {
                        let _ = weak_click.update(cx, |s, cx| {
                            if let Some(m) = s
                                .group_editor
                                .members
                                .iter_mut()
                                .find(|m| m.slug == slug_click)
                            {
                                m.model = Some(value.clone());
                                if supports_fast == Some(false) {
                                    m.fast = None;
                                }
                                cx.notify();
                            }
                        });
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(cx.theme().foreground)
                            .child(choice.name.clone()),
                    )
                    .when(selected, |d| {
                        d.child(
                            Icon::new(IconName::Check)
                                .xsmall()
                                .text_color(cx.theme().ring)
                                .flex_shrink_0(),
                        )
                    })
                    .into_any_element(),
            );
        }

        if has_query && !exact_match {
            let custom_id = trimmed_query.to_owned();
            let label = tf!(
                "Use model ID: {custom_id}",
                "使用自定义模型 ID：{custom_id}"
            );
            let weak_custom = weak.clone();
            let slug_custom = member_slug.to_owned();
            let pop_custom = popover.clone();
            rows.push(
                div()
                    .id(("group-member-model-custom", member_idx))
                    .role(Role::MenuItem)
                    .w_full()
                    .min_h(px(32.))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .cursor_pointer()
                    .hover(|s| s.bg(surfaces.tint))
                    .on_click(move |_, w, cx| {
                        let _ = weak_custom.update(cx, |s, cx| {
                            if let Some(m) = s
                                .group_editor
                                .members
                                .iter_mut()
                                .find(|m| m.slug == slug_custom)
                            {
                                m.model = Some(custom_id.clone());
                                cx.notify();
                            }
                        });
                        let _ = pop_custom.update(cx, |st, cx| st.dismiss(w, cx));
                    })
                    .child(
                        Icon::new(IconName::Plus)
                            .with_size(px(13.))
                            .text_color(cx.theme().ring)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().foreground)
                            .child(label),
                    )
                    .into_any_element(),
            );
        } else if choices.is_empty() && !has_query {
            let loading = agent == Agent::CodexChat && self.settings.codex_models_probing;
            rows.push(
                div()
                    .px_2p5()
                    .py_2()
                    .text_xs()
                    .text_color(surfaces.sub)
                    .child(if loading {
                        t("Loading available models…", "正在读取可用模型列表…")
                    } else {
                        t(
                            "Type a model ID above, or connect this provider once to list its models.",
                            "可在上方直接输入模型 ID，或连接该供应商一次后自动列出模型。",
                        )
                    })
                    .into_any_element(),
            );
        }

        let body = col().w_full().p_2().gap_1p5().child(search_bar).child(
            scroll_edges::VerticalScroll::new(
                col()
                    .id(("group-member-models-list", member_idx))
                    .w_full()
                    .gap_0p5()
                    .children(rows),
            )
            .max_h(px(210.))
            .scrollbar(),
        );

        let current_effort = member.effort;
        let thought_pills =
            THOUGHT_PILLS
                .into_iter()
                .enumerate()
                .map(|(pill_idx, (level, en, zh))| {
                    let selected = current_effort == level;
                    let weak_click = weak.clone();
                    let slug_click = member_slug.to_owned();
                    div()
                        .id(("group-member-thought", member_idx * 10 + pill_idx))
                        .role(Role::Tab)
                        .flex_1()
                        .min_w_0()
                        .h(px(26.))
                        .px_1p5()
                        .rounded(px(6.5))
                        .border_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .whitespace_nowrap()
                        .when(selected, |d| {
                            d.bg(cx.theme().ring.opacity(0.15))
                                .border_color(cx.theme().ring.opacity(0.28))
                                .text_color(cx.theme().foreground)
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!selected, |d| {
                            d.border_color(transparent_black())
                                .text_color(surfaces.soft)
                                .cursor_pointer()
                                .hover(|s| s.bg(surfaces.tint).text_color(cx.theme().foreground))
                        })
                        .when(!selected, |d| {
                            d.on_click(move |_, _, cx| {
                                let _ = weak_click.update(cx, |s, cx| {
                                    if let Some(m) = s
                                        .group_editor
                                        .members
                                        .iter_mut()
                                        .find(|m| m.slug == slug_click)
                                    {
                                        m.effort = level;
                                        cx.notify();
                                    }
                                });
                            })
                        })
                        .child(div().min_w_0().truncate().child(t(en, zh)))
                });

        let speed_support = self.member_speed_support(agent, effective_model) == Some(true)
            || member.fast.is_some();
        let current_fast = member.fast;
        let speed_section = speed_support.then(|| {
            let speed_options = [
                (None, t("Default", "默认")),
                (Some(false), t("Standard", "标准")),
                (Some(true), t("Fast", "快速")),
            ];
            let pills = speed_options
                .into_iter()
                .enumerate()
                .map(|(pill_idx, (value, label))| {
                    let selected = current_fast == value;
                    let weak_click = weak.clone();
                    let slug_click = member_slug.to_owned();
                    div()
                        .id(("group-member-speed", member_idx * 10 + pill_idx))
                        .role(Role::Tab)
                        .flex_1()
                        .min_w_0()
                        .h(px(24.))
                        .px_2()
                        .rounded(px(6.5))
                        .border_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .whitespace_nowrap()
                        .when(selected, |d| {
                            d.bg(cx.theme().ring.opacity(0.15))
                                .border_color(cx.theme().ring.opacity(0.28))
                                .text_color(cx.theme().foreground)
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!selected, |d| {
                            d.border_color(transparent_black())
                                .text_color(surfaces.soft)
                                .cursor_pointer()
                                .hover(|s| s.bg(surfaces.tint).text_color(cx.theme().foreground))
                        })
                        .when(!selected, |d| {
                            d.on_click(move |_, _, cx| {
                                let _ = weak_click.update(cx, |s, cx| {
                                    if let Some(m) = s
                                        .group_editor
                                        .members
                                        .iter_mut()
                                        .find(|m| m.slug == slug_click)
                                    {
                                        m.fast = value;
                                        cx.notify();
                                    }
                                });
                            })
                        })
                        .child(label)
                });
            col()
                .w_full()
                .gap_1p5()
                .child(
                    row()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::Sparkles)
                                .with_size(px(13.))
                                .text_color(surfaces.sub),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(surfaces.soft)
                                .child(t("Speed", "速度模式")),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .p(px(3.))
                        .gap(px(2.))
                        .rounded(px(9.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .children(pills),
                )
        });

        let footer = col()
            .w_full()
            .px_2p5()
            .py_2()
            .gap_2()
            .border_t_1()
            .border_color(surfaces.line)
            .child(
                col()
                    .w_full()
                    .gap_1p5()
                    .child(
                        row()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::Brain)
                                    .with_size(px(13.))
                                    .text_color(surfaces.sub),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(surfaces.soft)
                                    .child(t("Thinking Effort", "思考程度")),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .p(px(3.))
                            .gap(px(2.))
                            .rounded(px(9.))
                            .bg(surfaces.inset)
                            .border_1()
                            .border_color(surfaces.line)
                            .children(thought_pills),
                    ),
            )
            .children(speed_section);

        col()
            .w_full()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(header)
            .child(body)
            .child(footer)
    }

    fn group_editor_actions(&self, editing: Option<Uuid>, busy: bool, cx: &Context<Self>) -> Div {
        row()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .when_some(editing, |d, id| {
                d.child(
                    self.button(
                        "delete-group",
                        t("Delete Group Chat", "删除群聊"),
                        Click::Form(Form::DeleteGroup(id)),
                        busy,
                        cx,
                    )
                    .danger(),
                )
            })
            .child(div().flex_1())
            .child(self.button("cancel-group", t("Cancel", "取消"), Click::Cancel, busy, cx))
            .child(
                self.button(
                    "save-group",
                    if editing.is_some() {
                        t("Save Group Chat", "保存群聊")
                    } else {
                        t("Create Group Chat", "创建群聊")
                    },
                    Click::Save,
                    busy || self.group_editor.members.is_empty(),
                    cx,
                )
                .primary(),
            )
    }
}
