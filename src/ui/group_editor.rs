use super::*;
use crate::store::{Bot, Conversation, Group, GroupMember, Library};
use gpui::assets::IconName;

const IDENTITY_WIDTH: f32 = 148.;
const NO_HOST: &str = "无主持人，发给全员";

pub(super) struct GroupEditor {
    workspace_id: Option<String>,
    name: Entity<InputState>,
    members: Vec<MemberDraft>,
    host: Option<String>,
    error: Option<String>,
}

struct MemberDraft {
    slug: String,
    nickname: Entity<InputState>,
    source: MemberSource,
}

enum MemberSource {
    ExistingBot(Uuid),
    ExistingAgent(Agent),
    Missing,
    NewBot(Uuid),
}

fn nickname_input(
    name: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<InputState> {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("输入成员昵称"));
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
        Self {
            workspace_id: None,
            name: cx.new(|cx| InputState::new(window, cx).placeholder("输入群聊名称")),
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
            return Err("请输入群聊名称".into());
        }
        if self.members.is_empty() {
            return Err("请至少添加一位群聊成员".into());
        }
        let mut taken = HashSet::new();
        let mut members = Vec::with_capacity(self.members.len());
        let mut additions = Vec::new();
        for (index, member) in self.members.iter().enumerate() {
            let raw = member.nickname.read(cx).value();
            let nickname = GroupMember::validate_name(&raw)
                .map_err(|error| format!("成员 {}：{error}", index + 1))?;
            if !taken.insert(nickname.to_lowercase()) {
                return Err(format!("成员昵称「{nickname}」已存在"));
            }
            if let MemberSource::NewBot(bot_id) = member.source {
                let bot = library
                    .global_bot(bot_id)
                    .ok_or_else(|| format!("成员「{nickname}」对应的 Bot 已移除"))?;
                additions.push(Conversation::group_member(
                    member.slug.clone(),
                    format!("{name} · {nickname}"),
                    bot.agent,
                    Some(bot.id),
                ));
            }
            members.push(GroupMember {
                slug: member.slug.clone(),
                name: nickname.to_owned(),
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
        let library = &self.view.library;
        let target = match id {
            Some(id) => library
                .group(id)
                .map(|(workspace, group)| (workspace, Some(group))),
            None => library.workspace().map(|workspace| (workspace, None)),
        };
        let Some((workspace, group)) = target else {
            self.close_form(window, cx);
            self.error = Some(if id.is_some() {
                "群聊已移除".into()
            } else {
                "请选择群聊所属的工作区".into()
            });
            cx.notify();
            return;
        };
        let editor = &mut self.group_editor;
        editor.workspace_id = Some(workspace.id.clone());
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
        let result = if self.view.library.workspace_by_id(&workspace_id).is_none() {
            Err("工作区已移除".into())
        } else if editing.is_some_and(|id| self.view.library.group(id).is_none()) {
            Err("群聊已移除".into())
        } else {
            editor.finish(editing.unwrap_or_else(Uuid::new_v4), &self.view.library, cx)
        };
        match result {
            Ok((group, additions)) => {
                editor.error = None;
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
        col()
            .gap_4()
            .p_5()
            .child(div().pr_8().child(heading(if editing.is_some() {
                "编辑群聊"
            } else {
                "新建群聊"
            })))
            .child(
                row()
                    .gap_3()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .child(hint("群聊名称", cx))
                            .child(
                                div()
                                    .w_full()
                                    .debug_selector(|| "group-editor-name-input".into())
                                    .child(
                                        Input::new(&self.group_editor.name)
                                            .h(px(ACTION_HEIGHT))
                                            .aria_label("群聊名称")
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
        let mut options = vec![(None, NO_HOST.to_owned())];
        for (index, member) in editor.members.iter().enumerate() {
            let nickname = member.nickname.read(cx).value();
            let name = if nickname.trim().is_empty() {
                format!("成员 {}", index + 1)
            } else {
                nickname.trim().to_owned()
            };
            options.push((Some(member.slug.clone()), name));
        }
        let label = options
            .iter()
            .find(|(slug, _)| *slug == selected)
            .map_or(NO_HOST, |(_, name)| name.as_str())
            .to_owned();
        let weak = cx.weak_entity();
        let picker = Button::new("group-host")
            .debug_selector(|| "group-editor-host-picker".into())
            .w_full()
            .h(px(ACTION_HEIGHT))
            .dropdown_caret(true)
            .accessibility_label(format!("群聊主持人 · {label}"))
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
            .child(hint("主持人", cx))
            .child(picker)
    }

    fn group_bot_picker(&self, busy: bool, cx: &Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        Button::new("group-add-bot")
            .icon(IconName::Plus)
            .label("添加 Bot")
            .accessibility_label("添加 Bot")
            .dropdown_caret(true)
            .small()
            .disabled(busy || self.view.library.global_bots.is_empty())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                menu = menu
                    .scrollable(true)
                    .max_h(px(260.))
                    .min_w(px(180.))
                    .max_w(px(340.));
                let Some(workspace) = weak.upgrade() else {
                    return menu;
                };
                for bot in &workspace.read(cx).view.library.global_bots {
                    let id = bot.id;
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(bot.name.clone())
                            .icon(IconName::Bot)
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    if let Some(bot) = s.view.library.global_bot(id) {
                                        s.group_editor.add_bot(bot, window, cx);
                                    }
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
                    .child(hint("群成员", cx))
                    .child(self.group_bot_picker(busy, cx)),
            )
            .when(editor.members.is_empty(), |list| {
                let message = if self.view.library.global_bots.is_empty() {
                    "请先在左栏新建 Bot，再将它添加到群聊。"
                } else {
                    "请选择至少一个 Bot 加入群聊。"
                };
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
                        .child(div().w(px(IDENTITY_WIDTH)).child(hint("成员身份", cx)))
                        .child(hint("群内昵称", cx)),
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
        let (icon, identity, ghost_icon) = match member.source {
            MemberSource::NewBot(id) | MemberSource::ExistingBot(id) => (
                Icon::new(IconName::Bot).text_color(cx.theme().ring),
                library
                    .global_bot(id)
                    .map_or("Bot 已移除", |bot| bot.name.as_str()),
                drag_sort::GhostIcon::Asset(IconName::Bot),
            ),
            MemberSource::ExistingAgent(agent) => (
                agent_icon(agent, cx),
                agent.name(),
                drag_sort::GhostIcon::Agent(agent),
            ),
            MemberSource::Missing => (
                Icon::new(IconName::Bot),
                "成员已移除",
                drag_sort::GhostIcon::Asset(IconName::Bot),
            ),
        };
        let can_reorder = !busy && self.group_editor.members.len() > 1;
        let drag_label = {
            let trimmed = member.nickname.read(cx).value().trim().to_owned();
            if trimmed.is_empty() {
                SharedString::from(format!("成员 {number}"))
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
            .aria_label(format!("成员昵称 {number}"))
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
                    .child(icon.with_size(px(16.)))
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
            .child(
                Button::new(("group-remove-member", index))
                    .debug_selector(move || format!("group-editor-remove-{index}"))
                    .icon(IconName::Trash)
                    .accessibility_label(format!("移除成员 {number}"))
                    .tooltip("移除成员")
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
                        "删除群聊",
                        Click::Form(Form::DeleteGroup(id)),
                        busy,
                        cx,
                    )
                    .danger(),
                )
            })
            .child(div().flex_1())
            .child(self.button("cancel-group", "取消", Click::Cancel, busy, cx))
            .child(
                self.button(
                    "save-group",
                    if editing.is_some() {
                        "保存群聊"
                    } else {
                        "创建群聊"
                    },
                    Click::Save,
                    busy || self.group_editor.members.is_empty(),
                    cx,
                )
                .primary(),
            )
    }
}
