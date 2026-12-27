use super::*;
use crate::memory::{
    HistoryAction, HistorySource, MAX_MEMORY_LINES, MemoryEntry, MemoryScope, MemoryStore,
    format_date_cn, format_history_time,
};
use gpui::{
    assets::IconName as Asset,
    component::menu::{DropdownMenu, PopupMenuItem},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum MemoryTab {
    #[default]
    Entries,
    History,
}

#[derive(Clone)]
pub(super) enum MemoryAction {
    SetTab(MemoryTab),
    Add(MemoryScope),
    StartEdit(MemoryEntry),
    SaveEdit(MemoryScope),
    CancelEdit,
    Delete(MemoryScope, MemoryEntry),
    Move(MemoryScope, MemoryEntry, MemoryScope),
    Reorder(MemoryScope, MemoryEntry, usize),
    Restore(MemoryScope, Uuid, HistoryAction),
    OpenFile(MemoryScope),
    SwitchScope(MemoryScope),
}

pub(super) struct MemoryPanelState {
    pub(super) tab: MemoryTab,
    pub(super) add_input: Entity<InputState>,
    edit_entry: Option<MemoryEntry>,
    pub(super) edit_input: Entity<TextareaState>,
}

impl MemoryPanelState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let add_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("Remember something new…", "记住新的内容…"))
        });
        let edit_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(t("Edit memory…", "修改记忆内容…"))
        });
        cx.subscribe_in(
            &add_input,
            window,
            |workspace, _, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::PressEnter { .. })
                    && let Some(Form::Memory { scope, .. }) = workspace.form.clone()
                {
                    workspace.handle_memory_action(MemoryAction::Add(scope), w, cx);
                }
            },
        )
        .detach();
        Self {
            tab: MemoryTab::Entries,
            add_input,
            edit_entry: None,
            edit_input,
        }
    }

    pub(super) fn reset(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.tab = MemoryTab::Entries;
        self.edit_entry = None;
        self.add_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
    }
}

impl Workspace {
    pub(super) fn handle_memory_action(
        &mut self,
        action: MemoryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = MemoryStore::new(&self.ui_state_dir);
        match action {
            MemoryAction::SetTab(tab) => {
                self.memory_panel.tab = tab;
                self.memory_panel.edit_entry = None;
            }
            MemoryAction::SwitchScope(next_scope) => {
                if let Some(Form::Memory { scope }) = &mut self.form {
                    *scope = next_scope;
                }
                self.memory_panel.edit_entry = None;
                self.error = None;
            }
            MemoryAction::Add(scope) => {
                let text = self.memory_panel.add_input.read(cx).value().to_string();
                if text.trim().is_empty() {
                    return;
                }
                match store.add(&scope, &text, HistorySource::Manual, t("Manual", "手动")) {
                    Ok(_) => {
                        self.memory_panel.add_input.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                        });
                        self.error = None;
                        self.push_notice(
                            notices::NoticeLevel::Success,
                            t("Memory added", "记忆已添加"),
                            cx,
                        );
                    }
                    Err(error) => {
                        self.error = Some(tf!(
                            "Failed to add memory: {error:#}",
                            "添加记忆失败：{error:#}"
                        ));
                    }
                }
            }
            MemoryAction::StartEdit(entry) => {
                self.memory_panel.edit_input.update(cx, |input, cx| {
                    input.set_value(entry.content.clone(), window, cx);
                });
                self.memory_panel.edit_entry = Some(entry);
                self.memory_panel
                    .edit_input
                    .focus_handle(cx)
                    .focus(window, cx);
            }
            MemoryAction::SaveEdit(scope) => {
                let Some(entry) = &self.memory_panel.edit_entry else {
                    return;
                };
                let text = self.memory_panel.edit_input.read(cx).value().to_string();
                match store.update(
                    &scope,
                    entry,
                    &text,
                    HistorySource::Manual,
                    t("Manual", "手动"),
                ) {
                    Ok(_) => {
                        self.memory_panel.edit_entry = None;
                        self.error = None;
                        self.push_notice(
                            notices::NoticeLevel::Success,
                            t("Memory updated", "记忆已更新"),
                            cx,
                        );
                    }
                    Err(error) => {
                        self.error = Some(tf!(
                            "Failed to update memory: {error:#}",
                            "修改记忆失败：{error:#}"
                        ));
                    }
                }
            }
            MemoryAction::CancelEdit => {
                self.memory_panel.edit_entry = None;
            }
            MemoryAction::Delete(scope, entry) => {
                match store.delete(&scope, &entry, HistorySource::Manual, t("Manual", "手动")) {
                    Ok(_) => {
                        self.error = None;
                        self.push_notice(
                            notices::NoticeLevel::Success,
                            t("Memory deleted", "记忆已删除"),
                            cx,
                        );
                    }
                    Err(error) => {
                        self.error = Some(tf!(
                            "Failed to delete memory: {error:#}",
                            "删除记忆失败：{error:#}"
                        ));
                    }
                }
            }
            MemoryAction::Move(from, entry, to) => {
                let target_label = self.memory_scope_label(&to);
                match store.move_entry(
                    &from,
                    &entry,
                    &to,
                    HistorySource::Manual,
                    t("Manual", "手动"),
                ) {
                    Ok(_) => {
                        self.error = None;
                        self.push_notice(
                            notices::NoticeLevel::Success,
                            tf!(
                                "Memory moved to \"{target_label}\"",
                                "记忆已转移至「{target_label}」"
                            ),
                            cx,
                        );
                    }
                    Err(error) => {
                        self.error = Some(tf!(
                            "Failed to move memory: {error:#}",
                            "转移记忆失败：{error:#}"
                        ));
                    }
                }
            }
            MemoryAction::Reorder(scope, entry, to_index) => {
                match store.reorder(&scope, &entry, to_index) {
                    Ok(()) => {
                        self.error = None;
                    }
                    Err(error) => {
                        self.error = Some(tf!(
                            "Failed to reorder memory: {error:#}",
                            "调整记忆顺序失败：{error:#}"
                        ));
                    }
                }
            }
            MemoryAction::Restore(scope, history_id, action) => {
                match store.restore_from_history(&scope, history_id, t("Manual", "手动")) {
                    Ok(_) => {
                        self.memory_panel.tab = MemoryTab::Entries;
                        self.error = None;
                        self.push_notice(
                            notices::NoticeLevel::Success,
                            if action == HistoryAction::Update {
                                t("Reverted this edit", "已撤回这次修改")
                            } else {
                                t("Restored memory from history", "已从历史记录恢复该条记忆")
                            },
                            cx,
                        );
                    }
                    Err(error) => {
                        self.error = Some(if action == HistoryAction::Update {
                            tf!(
                                "Failed to revert edit: {error:#}",
                                "撤回修改失败：{error:#}"
                            )
                        } else {
                            tf!(
                                "Failed to restore memory: {error:#}",
                                "恢复记忆失败：{error:#}"
                            )
                        });
                    }
                }
            }
            MemoryAction::OpenFile(scope) => {
                match store
                    .ensure_file(&scope)
                    .and_then(|path| crate::editors::open_file(&path, self.last_editor))
                {
                    Ok(()) => {
                        self.error = None;
                    }
                    Err(error) => {
                        self.error = Some(tf!(
                            "Unable to open MEMORY.md: {error:#}",
                            "无法打开 MEMORY.md：{error:#}"
                        ));
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn memory_scope_label(&self, scope: &MemoryScope) -> String {
        match scope {
            MemoryScope::Global => t("Global Memory", "全局记忆").into(),
            MemoryScope::Bot(id) => match self.view.library.global_bot(*id) {
                Some(bot) => tf!("{} · Chat Memory", "{} · 对话记忆", bot.name),
                None => t("Bot Memory", "Bot 记忆").into(),
            },
            MemoryScope::Project(key) => match self.view.library.project_by_memory_key(key) {
                Some(project) => tf!("Project Memory · {}", "项目记忆 · {}", project.name()),
                None => t("Project Memory", "项目记忆").into(),
            },
        }
    }

    fn move_targets(&self, current: &MemoryScope) -> Vec<(MemoryScope, String)> {
        let mut out = Vec::new();
        if *current != MemoryScope::Global {
            out.push((MemoryScope::Global, t("Global Memory", "全局记忆").into()));
        }
        for bot in &self.view.library.global_bots {
            let scope = MemoryScope::Bot(bot.id);
            if scope != *current {
                out.push((scope, format!("Bot · {}", bot.name)));
            }
        }
        for project in self.view.library.projects.iter().filter(|p| !p.scratch) {
            let scope = MemoryScope::Project(project.memory_key());
            if scope != *current {
                out.push((scope, tf!("Project · {}", "项目 · {}", project.name())));
            }
        }
        out
    }

    fn memory_header(
        &self,
        scope: &MemoryScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Div, String) {
        let primary = cx.theme().primary;
        let foreground = cx.theme().foreground;
        let (title, subtitle) = match scope {
            MemoryScope::Global => (
                t("Global Memory", "全局记忆").to_owned(),
                t(
                    "User preferences, local environment, and general lessons shared across all projects, sessions, and Bots.",
                    "跨项目共享的用户偏好、本机环境与通用教训，所有会话与 Bot 均可参考。",
                )
                .to_owned(),
            ),
            MemoryScope::Bot(id) => match self.view.library.global_bot(*id) {
                Some(bot) => (
                    tf!("{} · Dedicated Memory", "{} · 专属记忆", bot.name),
                    t(
                        "Dedicated memory for this Bot. In Chats, only global and Bot memory are loaded; inside a project, project memory is also attached.",
                        "该 Bot 的专属记忆。在「对话」中仅加载全局与本记忆；进入项目时自动附加当前项目记忆。",
                    )
                    .to_owned(),
                ),
                None => (
                    t("Bot Memory", "Bot 记忆").to_owned(),
                    t(
                        "Manage long-term memory entries for this Bot.",
                        "管理该 Bot 的长期记忆条目。",
                    )
                    .to_owned(),
                ),
            },
            MemoryScope::Project(key) => match self.view.library.project_by_memory_key(key) {
                Some(project) => (
                    tf!("{} · Project Memory", "{} · 项目记忆", project.name()),
                    tf!(
                        "Shared memory for project \"{}\". Applies across all worktrees and sessions and persists even if a worktree is deleted.",
                        "属于项目「{}」的共享记忆，该项目下所有工作树与会话自动生效，删除工作树不会丢失。",
                        project.name()
                    ),
                ),
                None => (
                    t("Project Memory", "项目记忆").to_owned(),
                    t(
                        "Manage shared memory entries for this project.",
                        "管理该项目的共享记忆条目。",
                    )
                    .to_owned(),
                ),
            },
        };

        let scope_icon = match scope {
            MemoryScope::Global => Icon::new(Asset::Globe)
                .with_size(px(14.))
                .text_color(primary),
            MemoryScope::Bot(id) => match self.view.library.global_bot(*id) {
                Some(bot) => agent_icon(bot.agent, cx).with_size(px(14.)),
                None => Icon::new(Asset::Brain)
                    .with_size(px(14.))
                    .text_color(primary),
            },
            MemoryScope::Project(_) => Icon::new(Asset::Folder)
                .with_size(px(14.))
                .text_color(primary),
        };

        let title_label = truncated_label(
            "memory-panel-title",
            title,
            window.rem_size(),
            FontWeight::SEMIBOLD,
            window,
            cx,
        )
        .flex_1()
        .text_base()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(foreground);

        let header = row()
            .w_full()
            .pr_10()
            .gap_2()
            .items_center()
            .child(
                row()
                    .size(px(26.))
                    .rounded(px(8.))
                    .flex_shrink_0()
                    .justify_center()
                    .bg(primary.opacity(0.12))
                    .child(scope_icon),
            )
            .child(title_label);
        (header, subtitle)
    }

    fn memory_scope_sidebar(
        &self,
        current_scope: &MemoryScope,
        store: &MemoryStore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme().clone();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let nav_item = |id: SharedString,
                        target: MemoryScope,
                        label: String,
                        icon: Icon,
                        count: usize,
                        pinned: bool,
                        window: &mut Window,
                        cx: &mut Context<Self>| {
            let active = *current_scope == target;
            let text_scale = if pinned { 0.84375 } else { 0.8125 };
            let text_label = truncated_label(
                SharedString::from(format!("{id}-label")),
                label.clone(),
                window.rem_size() * text_scale,
                if active || pinned {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                },
                window,
                cx,
            )
            .flex_1()
            .text_size(rems(text_scale))
            .text_color(if active {
                theme.foreground
            } else if pinned {
                theme.foreground.opacity(0.92)
            } else {
                surfaces.soft
            });
            let drop_scope = target.clone();
            let check_scope = target.clone();
            let over_scope = target.clone();
            Button::new(id)
                .ghost()
                .focus_ring(false)
                .w_full()
                .h(if pinned { px(36.) } else { px(32.) })
                .px_2p5()
                .rounded(if pinned { px(10.) } else { px(8.) })
                .cursor_pointer()
                .border_1()
                .border_color(if active {
                    surfaces.accent_edge
                } else if pinned {
                    surfaces.line.opacity(0.75)
                } else {
                    transparent_black()
                })
                .when(active, |b| {
                    b.bg(surfaces.tint).font_weight(FontWeight::MEDIUM)
                })
                .when(!active && pinned, |b| b.bg(surfaces.over.opacity(0.35)))
                .can_drop(move |drag, _, _| {
                    drag.downcast_ref::<drag_sort::DragMemoryEntry>()
                        .is_some_and(|d| d.scope != check_scope)
                })
                .drag_over::<drag_sort::DragMemoryEntry>(move |style, drag, _, cx| {
                    if drag.scope != over_scope {
                        drag_sort::scope_drop_style(style, cx)
                    } else {
                        style
                    }
                })
                .on_drop(
                    cx.listener(move |s, drag: &drag_sort::DragMemoryEntry, w, cx| {
                        drag_sort::clear_active(cx);
                        if drag.scope != drop_scope {
                            s.click(
                                Click::Memory(MemoryAction::Move(
                                    drag.scope.clone(),
                                    drag.entry.clone(),
                                    drop_scope.clone(),
                                )),
                                w,
                                cx,
                            );
                        }
                    }),
                )
                .accessibility_label(label)
                .child(
                    row()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(icon.flex_shrink_0())
                        .child(text_label)
                        .when(count > 0, |r| {
                            r.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(if active {
                                        theme.ring.opacity(0.18)
                                    } else {
                                        surfaces.over
                                    })
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if active { theme.ring } else { surfaces.sub })
                                    .child(count.to_string()),
                            )
                        }),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.click(
                        Click::Memory(MemoryAction::SwitchScope(target.clone())),
                        w,
                        cx,
                    );
                }))
        };

        let section_card = |title: &'static str, count: usize, items: Div| {
            col()
                .w_full()
                .gap_1p5()
                .child(
                    row()
                        .w_full()
                        .px_1p5()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(surfaces.mut_fg)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(surfaces.mut_fg.opacity(0.75))
                                .child(format!("· {count}")),
                        ),
                )
                .child(
                    items
                        .w_full()
                        .p_1()
                        .gap_0p5()
                        .rounded(px(11.))
                        .bg(surfaces.over.opacity(0.35))
                        .border_1()
                        .border_color(surfaces.line.opacity(0.75)),
                )
        };

        let global_count = store.count(&MemoryScope::Global);
        let global_active = *current_scope == MemoryScope::Global;
        let global_icon =
            Icon::new(Asset::Globe)
                .with_size(px(14.5))
                .text_color(if global_active {
                    theme.ring
                } else {
                    surfaces.sub
                });

        let mut list = col().w_full().p_3().gap_3p5().child(nav_item(
            "memory-nav-global".into(),
            MemoryScope::Global,
            t("Global Memory", "全局记忆").into(),
            global_icon,
            global_count,
            true,
            window,
            cx,
        ));

        let bots: Vec<(Uuid, String, Agent)> = self
            .view
            .library
            .global_bots
            .iter()
            .map(|b| (b.id, b.name.clone(), b.agent))
            .collect();
        if !bots.is_empty() {
            let bot_count = bots.len();
            let mut bot_items = col();
            for (bot_id, bot_name, bot_agent) in bots {
                let target = MemoryScope::Bot(bot_id);
                let count = store.count(&target);
                let icon = agent_icon(bot_agent, cx).with_size(px(14.));
                bot_items = bot_items.child(nav_item(
                    SharedString::from(format!("memory-nav-bot-{bot_id}")),
                    target,
                    bot_name,
                    icon,
                    count,
                    false,
                    window,
                    cx,
                ));
            }
            list = list.child(section_card("Bot", bot_count, bot_items));
        }

        let projects: Vec<(String, String)> = self
            .view
            .library
            .projects
            .iter()
            .filter(|p| !p.scratch)
            .map(|p| (p.memory_key(), p.name()))
            .collect();
        if !projects.is_empty() {
            let project_count = projects.len();
            let mut project_items = col();
            for (key, name) in projects {
                let target = MemoryScope::Project(key.clone());
                let active = *current_scope == target;
                let count = store.count(&target);
                let icon = Icon::new(Asset::Folder)
                    .with_size(px(14.))
                    .text_color(if active { theme.ring } else { surfaces.sub });
                project_items = project_items.child(nav_item(
                    SharedString::from(format!("memory-nav-project-{key}")),
                    target,
                    name,
                    icon,
                    count,
                    false,
                    window,
                    cx,
                ));
            }
            list = list.child(section_card(
                t("Projects", "项目"),
                project_count,
                project_items,
            ));
        }

        col()
            .w(px(236.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .rounded_l(px(15.))
            .bg(surfaces.inset)
            .border_r_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .flex_shrink_0()
                    .px_4()
                    .py_3p5()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(surfaces.line)
                    .child(
                        Icon::new(Asset::Brain)
                            .with_size(px(16.))
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(t("Memory Center", "记忆中心")),
                    ),
            )
            .child(
                scroll_edges::VerticalScroll::new(list.id("memory-nav-scroll"))
                    .flex_1()
                    .min_h_0()
                    .scrollbar(),
            )
    }

    fn memory_tabs(&self, entry_count: usize, history_count: usize, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let tab_entries_active = self.memory_panel.tab == MemoryTab::Entries;
        row()
            .w_full()
            .p(px(3.))
            .gap_1()
            .rounded(px(11.))
            .bg(surfaces.over)
            .border_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .id("memory-tab-entries")
                    .role(Role::Button)
                    .aria_label(t("What It Knows", "它知道的事"))
                    .flex_1()
                    .h(px(30.))
                    .justify_center()
                    .gap_1p5()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .text_sm()
                    .font_weight(if tab_entries_active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .when(tab_entries_active, |d| {
                        d.bg(surfaces.card)
                            .text_color(theme.foreground)
                            .border_1()
                            .border_color(surfaces.line)
                    })
                    .when(!tab_entries_active, |d| {
                        d.text_color(theme.muted_foreground)
                            .hover(|s| s.text_color(theme.foreground))
                    })
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.click(
                            Click::Memory(MemoryAction::SetTab(MemoryTab::Entries)),
                            w,
                            cx,
                        );
                    }))
                    .child(t("What It Knows", "它知道的事"))
                    .child(
                        div()
                            .px_1p5()
                            .py(px(0.5))
                            .rounded_full()
                            .bg(if tab_entries_active {
                                theme.primary.opacity(0.14)
                            } else {
                                surfaces.card
                            })
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if tab_entries_active {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            })
                            .child(entry_count.to_string()),
                    ),
            )
            .child(
                row()
                    .id("memory-tab-history")
                    .role(Role::Button)
                    .aria_label(t("History", "历史记录"))
                    .flex_1()
                    .h(px(30.))
                    .justify_center()
                    .gap_1p5()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .text_sm()
                    .font_weight(if !tab_entries_active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .when(!tab_entries_active, |d| {
                        d.bg(surfaces.card)
                            .text_color(theme.foreground)
                            .border_1()
                            .border_color(surfaces.line)
                    })
                    .when(tab_entries_active, |d| {
                        d.text_color(theme.muted_foreground)
                            .hover(|s| s.text_color(theme.foreground))
                    })
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.click(
                            Click::Memory(MemoryAction::SetTab(MemoryTab::History)),
                            w,
                            cx,
                        );
                    }))
                    .child(t("History", "历史记录"))
                    .when(history_count > 0, |d| {
                        d.child(
                            div()
                                .px_1p5()
                                .py(px(0.5))
                                .rounded_full()
                                .bg(if !tab_entries_active {
                                    theme.primary.opacity(0.14)
                                } else {
                                    surfaces.card
                                })
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if !tab_entries_active {
                                    theme.primary
                                } else {
                                    theme.muted_foreground
                                })
                                .child(history_count.to_string()),
                        )
                    }),
            )
    }

    fn memory_meta_bar(&self, doc: &crate::memory::MemoryDoc, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let line_count = doc.line_count;
        let max_lines = doc.max_lines;
        let ratio = (line_count as f32 / max_lines.max(1) as f32).clamp(0.0, 1.0);
        let budget_color = if line_count >= max_lines {
            theme.danger
        } else if line_count * 5 >= max_lines * 4 {
            surfaces.warning
        } else {
            theme.primary
        };
        let scope_open = doc.scope.clone();
        let file_tip = doc.file_path.display().to_string();
        row()
            .w_full()
            .justify_between()
            .items_center()
            .px_0p5()
            .child(
                row()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .id("memory-md-label")
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .tooltip(move |w, cx| Tooltip::new(file_tip.clone()).build(w, cx))
                            .child("MEMORY.md"),
                    )
                    .child(
                        Button::new("memory-open-file")
                            .ghost()
                            .icon(Asset::ExternalLink)
                            .size(px(22.))
                            .rounded(px(6.))
                            .accessibility_label(t("Open MEMORY.md", "打开 MEMORY.md"))
                            .tooltip(t(
                                "Open MEMORY.md in external editor",
                                "在外部编辑器中打开 MEMORY.md",
                            ))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(
                                    Click::Memory(MemoryAction::OpenFile(scope_open.clone())),
                                    w,
                                    cx,
                                );
                            })),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(if line_count >= max_lines {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(tf!(
                                "{line_count} / {max_lines} lines",
                                "{line_count} / {max_lines} 行"
                            )),
                    )
                    .child(
                        div()
                            .w(px(56.))
                            .h(px(4.))
                            .rounded_full()
                            .bg(surfaces.over)
                            .overflow_hidden()
                            .child(
                                div().h_full().rounded_full().bg(budget_color).w(relative(
                                    if line_count > 0 { ratio.max(0.06) } else { 0.0 },
                                )),
                            ),
                    ),
            )
    }

    fn memory_quick_add(&self, scope: &MemoryScope, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let scope_add = scope.clone();
        row()
            .w_full()
            .gap_2()
            .items_center()
            .px_3()
            .py_1p5()
            .rounded(px(12.))
            .bg(surfaces.composer)
            .border_1()
            .border_color(surfaces.accent_edge)
            .child(
                Icon::new(Asset::Plus)
                    .with_size(px(14.))
                    .text_color(theme.muted_foreground)
                    .flex_shrink_0(),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.memory_panel.add_input)
                        .appearance(false)
                        .h(px(28.))
                        .aria_label(t("Remember something new", "记住新的内容")),
                ),
            )
            .child(
                Button::new("memory-add-submit")
                    .primary()
                    .small()
                    .h(px(26.))
                    .px_2p5()
                    .rounded(px(7.))
                    .label(t("Remember", "记住"))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.click(Click::Memory(MemoryAction::Add(scope_add.clone())), w, cx);
                    })),
            )
    }

    fn memory_entry_editor(
        &self,
        scope: MemoryScope,
        index: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let cancel = Button::new(("memory-cancel-edit", index))
            .small()
            .label(t("Cancel", "取消"))
            .on_click(cx.listener(|s, _, w, cx| {
                s.click(Click::Memory(MemoryAction::CancelEdit), w, cx);
            }));
        let save = Button::new(("memory-save-edit", index))
            .primary()
            .small()
            .label(t("Save", "保存"))
            .on_click(cx.listener(move |s, _, w, cx| {
                s.click(Click::Memory(MemoryAction::SaveEdit(scope.clone())), w, cx);
            }));
        col()
            .id(("memory-edit", index))
            .w_full()
            .gap_2()
            .p_3()
            .rounded(px(12.))
            .bg(Surfaces::for_mode(self.settings.appearance.frosted_glass, cx).composer)
            .border_1()
            .border_color(cx.theme().ring)
            .child(
                Textarea::new(&self.memory_panel.edit_input)
                    .h(px(84.))
                    .aria_label(t("Edit memory", "编辑记忆内容")),
            )
            .child(row().justify_end().gap_1p5().child(cancel).child(save))
            .into_any_element()
    }

    pub(super) fn memory_center_modal(
        &self,
        scope: &MemoryScope,
        modal_h: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme().clone();
        let store = MemoryStore::new(&self.ui_state_dir);
        let mut doc_error = None;
        let doc = store.load(scope).unwrap_or_else(|error| {
            doc_error = Some(tf!(
                "Unable to read memory: {error:#}",
                "无法读取记忆：{error:#}"
            ));
            crate::memory::MemoryDoc {
                scope: scope.clone(),
                file_path: store.file_path(scope),
                entries: Vec::new(),
                line_count: 0,
                max_lines: MAX_MEMORY_LINES,
                raw_markdown: String::new(),
            }
        });
        let mut history_error = None;
        let history = store.load_history(scope).unwrap_or_else(|error| {
            history_error = Some(tf!(
                "Unable to read memory history: {error:#}",
                "无法读取记忆历史：{error:#}"
            ));
            Vec::new()
        });
        let entry_count = doc.entries.len();
        let history_count = history.len();
        let line_count = doc.line_count;
        let max_lines = doc.max_lines;
        let (header, subtitle) = self.memory_header(scope, window, cx);
        let sidebar = self.memory_scope_sidebar(scope, &store, window, cx);
        let tabs = self.memory_tabs(entry_count, history_count, cx);
        let meta_bar = self.memory_meta_bar(&doc, cx);
        let tab_entries_active = self.memory_panel.tab == MemoryTab::Entries;
        let move_targets = self.move_targets(scope);
        let edit_index = self
            .memory_panel
            .edit_entry
            .as_ref()
            .and_then(|entry| doc.locate_entry(entry).ok())
            .map(|position| position + 1);

        let read_error = if tab_entries_active {
            doc_error.as_deref()
        } else {
            history_error.as_deref()
        };
        let body = if let Some(error) = read_error {
            col().w_full().p_3().child(hint(error.to_owned(), cx))
        } else if tab_entries_active {
            if doc.entries.is_empty() {
                col()
                    .w_full()
                    .items_center()
                    .py_8()
                    .gap_2()
                    .child(
                        Icon::new(Asset::Brain)
                            .with_size(px(22.))
                            .text_color(theme.muted_foreground.opacity(0.6)),
                    )
                    .child(hint(t("No memory entries yet", "还没有记忆条目"), cx))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(t(
                                "Add one above, or let agents automatically capture memories during conversations.",
                                "在上方直接输入添加，或在对话中让智能体自主判断并记录。",
                            )),
                    )
            } else {
                let entry_total = doc.entries.len();
                let can_drag_entries = edit_index.is_none();
                let can_reorder_entries = can_drag_entries && entry_total > 1;
                let list_id = drag_sort::SortListId::MemoryEntries(scope.clone());
                let entry_snapshots: Vec<MemoryEntry> = doc.entries.clone();
                let mut cards = Vec::with_capacity(entry_total);
                for (pos, entry) in doc.entries.into_iter().enumerate() {
                    let entry_index = entry.index;
                    if edit_index == Some(entry_index) {
                        cards.push(
                            self.memory_entry_editor(scope.clone(), entry_index, cx)
                                .into_any_element(),
                        );
                        continue;
                    }
                    let motion = if can_reorder_entries {
                        drag_sort::slot_motion(&list_id, pos, window, cx)
                    } else {
                        drag_sort::SlotMotion::default()
                    };
                    let card = self.memory_entry_card(
                        scope,
                        pos,
                        entry_total,
                        can_drag_entries,
                        entry,
                        &move_targets,
                        cx,
                    );
                    cards.push(
                        drag_sort::wrap_animated_slot(card, motion, px(12.), cx).into_any_element(),
                    );
                }
                let prepaint_list = list_id.clone();
                let move_list = list_id.clone();
                let drop_list = list_id;
                let move_scope = scope.clone();
                let check_scope = scope.clone();
                let drop_scope = scope.clone();
                col()
                    .w_full()
                    .gap_2()
                    .on_children_prepainted(move |bounds, _, cx| {
                        drag_sort::record_layout(
                            prepaint_list.clone(),
                            drag_sort::SortAxis::Vertical,
                            bounds,
                            cx,
                        );
                    })
                    .when(can_reorder_entries, |c| {
                        c.on_drag_move(cx.listener(
                            move |_, event: &DragMoveEvent<drag_sort::DragMemoryEntry>, _, cx| {
                                if event.drag(cx).scope == move_scope
                                    && drag_sort::update_pointer(
                                        &move_list,
                                        event.event.position,
                                        Some(event.bounds),
                                        cx,
                                    )
                                {
                                    cx.notify();
                                }
                            },
                        ))
                        .can_drop(move |drag, _, _| {
                            drag.downcast_ref::<drag_sort::DragMemoryEntry>()
                                .is_some_and(|d| d.scope == check_scope)
                        })
                        .on_drop(cx.listener(
                            move |s, drag: &drag_sort::DragMemoryEntry, w, cx| {
                                if drag.scope != drop_scope {
                                    return;
                                }
                                if let Some((from, to)) = drag_sort::take_drop(&drop_list, cx)
                                    && from != to
                                    && let Some(entry) = entry_snapshots.get(from)
                                {
                                    s.click(
                                        Click::Memory(MemoryAction::Reorder(
                                            drop_scope.clone(),
                                            entry.clone(),
                                            to,
                                        )),
                                        w,
                                        cx,
                                    );
                                }
                            },
                        ))
                    })
                    .children(cards)
            }
        } else {
            self.memory_history(scope, history, cx)
        };

        let right_pane = col()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .child(
                col()
                    .flex_shrink_0()
                    .px_5()
                    .pt_4()
                    .pb_3()
                    .gap_3()
                    .child(header)
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(18.))
                            .text_color(theme.muted_foreground)
                            .child(subtitle),
                    )
                    .when_some(self.error.as_ref(), |d, e| {
                        d.child(error_message("command-error", e, cx))
                    })
                    .child(tabs)
                    .when(tab_entries_active && doc_error.is_none(), |d| {
                        d.child(self.memory_quick_add(scope, cx))
                    })
                    .child(meta_bar)
                    .when(doc_error.is_none() && line_count >= max_lines, |d| {
                        d.child(hint(
                            t(
                                "Line limit reached. Delete or move entries, or open the file to trim content.",
                                "已达行数上限。可删除、移出条目，或打开文件精简正文。",
                            ),
                            cx,
                        ))
                    }),
            )
            .child(
                scroll_edges::VerticalScroll::new(
                    body.id("memory-center-body-scroll").px_5().pb_5(),
                )
                .flex_1()
                .min_h_0()
                .scrollbar(),
            );

        row()
            .w_full()
            .h(px(modal_h))
            .min_h_0()
            .items_stretch()
            .child(sidebar)
            .child(right_pane)
    }

    #[allow(clippy::too_many_arguments)]
    fn memory_entry_card(
        &self,
        scope: &MemoryScope,
        position: usize,
        entry_total: usize,
        can_drag: bool,
        entry: MemoryEntry,
        move_targets: &[(MemoryScope, String)],
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let entry_index = entry.index;
        let date_label = format_date_cn(entry.date.as_deref());
        let scope_del = scope.clone();
        let scope_move_from = scope.clone();
        let edit_entry = entry.clone();
        let move_entry = entry.clone();
        let delete_entry = entry.clone();
        let drag_entry = entry.clone();
        let drag_scope = scope.clone();
        let drag_list = drag_sort::SortListId::MemoryEntries(scope.clone());
        let drag_label = SharedString::from(short(&entry.content.replace(['\n', '\r'], " "), 60));
        let can_reorder = can_drag && entry_total > 1;
        let can_move_scope = can_drag && !move_targets.is_empty();
        let targets = move_targets.to_vec();
        let weak = cx.weak_entity();
        let ghost = drag_sort::GhostSpec {
            label: drag_label,
            subtitle: (!date_label.is_empty()).then(|| SharedString::from(date_label.clone())),
            icon: drag_sort::GhostIcon::Asset(Asset::Brain),
            icon_color: Some(theme.ring),
            size: None,
            max_height: Some(px(64.)),
            radius: px(12.),
            compact: false,
            frosted: self.settings.appearance.frosted_glass,
        };

        col()
            .id(SharedString::from(format!("memory-entry-{entry_index}")))
            .w_full()
            .gap_1p5()
            .px_3()
            .py_2p5()
            .rounded(px(12.))
            .bg(surfaces.over.opacity(0.45))
            .border_1()
            .border_color(surfaces.line)
            .when(can_reorder || can_move_scope, |c| {
                c.on_drag(
                    drag_sort::DragMemoryEntry {
                        scope: drag_scope,
                        entry: drag_entry,
                        slot: position,
                        spec: ghost,
                    },
                    move |drag, _, _, cx| {
                        let mut spec = drag.spec.clone();
                        spec.size = drag_sort::begin_drag(
                            drag_list.clone(),
                            drag_sort::SortAxis::Vertical,
                            drag.slot,
                            cx,
                        );
                        drag_sort::DragGhost::spawn(spec, cx)
                    },
                )
            })
            .child(
                div()
                    .w_full()
                    .text_sm()
                    .line_height(px(21.))
                    .text_color(theme.foreground)
                    .child(entry.content),
            )
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(
                        row()
                            .gap_1p5()
                            .items_center()
                            .when(can_reorder || can_move_scope, |r| {
                                r.child(div().cursor_grab().child(drag_sort::drag_grip(
                                    theme.muted_foreground.opacity(0.6),
                                )))
                            })
                            .child(div().text_xs().text_color(theme.muted_foreground).child(
                                if date_label.is_empty() {
                                    t("Manual entry", "手动写入").to_owned()
                                } else {
                                    date_label
                                },
                            )),
                    )
                    .child(
                        row()
                            .gap_0p5()
                            .items_center()
                            .child(
                                Button::new(SharedString::from(format!(
                                    "memory-edit-btn-{entry_index}"
                                )))
                                .ghost()
                                .small()
                                .icon(Asset::Pencil)
                                .rounded(px(6.))
                                .accessibility_label(t("Edit memory", "编辑记忆"))
                                .tooltip(t("Edit", "编辑"))
                                .on_click(cx.listener(
                                    move |s, _, w, cx| {
                                        s.click(
                                            Click::Memory(MemoryAction::StartEdit(
                                                edit_entry.clone(),
                                            )),
                                            w,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .when(!targets.is_empty(), |d| {
                                d.child(
                                    Button::new(SharedString::from(format!(
                                        "memory-move-btn-{entry_index}"
                                    )))
                                    .ghost()
                                    .small()
                                    .icon(Asset::ArrowRightLeft)
                                    .rounded(px(6.))
                                    .accessibility_label(t(
                                        "Move memory to another scope",
                                        "转移记忆归属",
                                    ))
                                    .tooltip(t(
                                        "Move to another memory scope",
                                        "转移归属到其他记忆库",
                                    ))
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopRight,
                                        move |mut menu, _, _| {
                                            for (target_scope, label) in &targets {
                                                let weak = weak.clone();
                                                let from = scope_move_from.clone();
                                                let entry = move_entry.clone();
                                                let to = target_scope.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(label.clone())
                                                        .icon(match &to {
                                                            MemoryScope::Global => Asset::Globe,
                                                            MemoryScope::Bot(_) => Asset::Bot,
                                                            MemoryScope::Project(_) => {
                                                                Asset::Folder
                                                            }
                                                        })
                                                        .on_click(move |_, w, cx| {
                                                            let _ = weak.update(cx, |s, cx| {
                                                                s.click(
                                                                    Click::Memory(
                                                                        MemoryAction::Move(
                                                                            from.clone(),
                                                                            entry.clone(),
                                                                            to.clone(),
                                                                        ),
                                                                    ),
                                                                    w,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                );
                                            }
                                            menu
                                        },
                                    ),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!(
                                    "memory-del-btn-{entry_index}"
                                )))
                                .ghost()
                                .small()
                                .icon(Asset::Trash)
                                .rounded(px(6.))
                                .accessibility_label(t("Delete memory", "删除记忆"))
                                .tooltip(t("Delete", "删除"))
                                .on_click(cx.listener(
                                    move |s, _, w, cx| {
                                        s.click(
                                            Click::Memory(MemoryAction::Delete(
                                                scope_del.clone(),
                                                delete_entry.clone(),
                                            )),
                                            w,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn memory_history(
        &self,
        scope: &MemoryScope,
        history: Vec<crate::memory::MemoryHistoryItem>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        if history.is_empty() {
            col()
                .w_full()
                .items_center()
                .py_8()
                .gap_2()
                .child(
                    Icon::new(Asset::Clock)
                        .with_size(px(22.))
                        .text_color(theme.muted_foreground.opacity(0.6)),
                )
                .child(hint(
                    t("No memory change history yet", "暂无记忆变更历史"),
                    cx,
                ))
        } else {
            col()
                .w_full()
                .gap_2()
                .children(history.into_iter().map(|item| {
                    let (action_bg, action_fg) = match item.action {
                        HistoryAction::Add | HistoryAction::Restore | HistoryAction::MoveIn => {
                            (surfaces.positive.opacity(0.14), surfaces.positive)
                        }
                        HistoryAction::Update => (theme.primary.opacity(0.14), theme.primary),
                        HistoryAction::Delete | HistoryAction::MoveOut => {
                            (theme.danger.opacity(0.14), theme.danger)
                        }
                    };
                    let can_restore = matches!(
                        item.action,
                        HistoryAction::Delete | HistoryAction::Update | HistoryAction::MoveOut
                    );
                    let scope_restore = scope.clone();
                    let item_id = item.id;
                    let action = item.action;
                    let source_label = match item.source {
                        HistorySource::Manual => {
                            if item.actor.is_empty()
                                || item.actor == "手动"
                                || item.actor.eq_ignore_ascii_case("manual")
                            {
                                t("Manual", "手动").into()
                            } else {
                                tf!("Manual · {}", "手动 · {}", item.actor)
                            }
                        }
                        HistorySource::Agent => tf!("Agent · {}", "智能体 · {}", item.actor),
                    };
                    let time_label = format_history_time(&item.timestamp);

                    col()
                        .id(SharedString::from(format!("memory-history-{item_id}")))
                        .w_full()
                        .gap_1p5()
                        .px_3()
                        .py_2p5()
                        .rounded(px(12.))
                        .bg(surfaces.over.opacity(0.45))
                        .border_1()
                        .border_color(surfaces.line)
                        .child(
                            row()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    row()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(action_bg)
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(action_fg)
                                                .child(item.action.label()),
                                        )
                                        .child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(if item.source == HistorySource::Agent {
                                                    theme.primary.opacity(0.12)
                                                } else {
                                                    surfaces.card
                                                })
                                                .text_xs()
                                                .text_color(
                                                    if item.source == HistorySource::Agent {
                                                        theme.primary
                                                    } else {
                                                        theme.muted_foreground
                                                    },
                                                )
                                                .child(source_label),
                                        ),
                                )
                                .child(
                                    row()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(time_label),
                                        )
                                        .when(can_restore, |d| {
                                            d.child(
                                                Button::new(SharedString::from(format!(
                                                    "memory-restore-{item_id}"
                                                )))
                                                .ghost()
                                                .small()
                                                .h(px(22.))
                                                .px_2()
                                                .rounded(px(6.))
                                                .icon(Asset::RotateCcw)
                                                .label(if action == HistoryAction::Update {
                                                    t("Revert Edit", "撤回修改")
                                                } else {
                                                    t("Restore", "恢复")
                                                })
                                                .on_click(cx.listener(move |s, _, w, cx| {
                                                    s.click(
                                                        Click::Memory(MemoryAction::Restore(
                                                            scope_restore.clone(),
                                                            item_id,
                                                            action,
                                                        )),
                                                        w,
                                                        cx,
                                                    );
                                                })),
                                            )
                                        }),
                                ),
                        )
                        .when_some(item.before.as_ref(), |d, before| {
                            d.child(
                                div()
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(theme.muted_foreground)
                                    .when(item.after.is_some(), |d| d.line_through())
                                    .child(before.clone()),
                            )
                        })
                        .when_some(item.after.as_ref(), |d, after| {
                            d.child(
                                div()
                                    .text_sm()
                                    .line_height(px(20.))
                                    .text_color(theme.foreground)
                                    .child(after.clone()),
                            )
                        })
                }))
        }
    }
}
