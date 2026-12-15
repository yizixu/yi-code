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
        let add_input = cx.new(|cx| InputState::new(window, cx).placeholder("记住新的内容…"));
        let edit_input = cx.new(|cx| TextareaState::new(window, cx).placeholder("修改记忆内容…"));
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
                if let Some(Form::Memory { scope, .. }) = &mut self.form {
                    *scope = next_scope;
                }
                self.memory_panel.edit_entry = None;
            }
            MemoryAction::Add(scope) => {
                let text = self.memory_panel.add_input.read(cx).value().to_string();
                if text.trim().is_empty() {
                    return;
                }
                match store.add(&scope, &text, HistorySource::Manual, "手动") {
                    Ok(_) => {
                        self.memory_panel.add_input.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                        });
                        self.error = None;
                        self.push_notice(notices::NoticeLevel::Success, "记忆已添加", cx);
                    }
                    Err(error) => {
                        self.error = Some(format!("添加记忆失败：{error:#}"));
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
                match store.update(&scope, entry, &text, HistorySource::Manual, "手动") {
                    Ok(_) => {
                        self.memory_panel.edit_entry = None;
                        self.error = None;
                        self.push_notice(notices::NoticeLevel::Success, "记忆已更新", cx);
                    }
                    Err(error) => {
                        self.error = Some(format!("修改记忆失败：{error:#}"));
                    }
                }
            }
            MemoryAction::CancelEdit => {
                self.memory_panel.edit_entry = None;
            }
            MemoryAction::Delete(scope, entry) => {
                match store.delete(&scope, &entry, HistorySource::Manual, "手动") {
                    Ok(_) => {
                        self.error = None;
                        self.push_notice(notices::NoticeLevel::Success, "记忆已删除", cx);
                    }
                    Err(error) => {
                        self.error = Some(format!("删除记忆失败：{error:#}"));
                    }
                }
            }
            MemoryAction::Move(from, entry, to) => {
                let target_label = self.memory_scope_label(&to);
                match store.move_entry(&from, &entry, &to, HistorySource::Manual, "手动") {
                    Ok(_) => {
                        self.error = None;
                        self.push_notice(
                            notices::NoticeLevel::Success,
                            format!("记忆已转移至「{target_label}」"),
                            cx,
                        );
                    }
                    Err(error) => {
                        self.error = Some(format!("转移记忆失败：{error:#}"));
                    }
                }
            }
            MemoryAction::Restore(scope, history_id, action) => {
                match store.restore_from_history(&scope, history_id, "手动") {
                    Ok(_) => {
                        self.memory_panel.tab = MemoryTab::Entries;
                        self.error = None;
                        self.push_notice(
                            notices::NoticeLevel::Success,
                            if action == HistoryAction::Update {
                                "已撤回这次修改"
                            } else {
                                "已从历史记录恢复该条记忆"
                            },
                            cx,
                        );
                    }
                    Err(error) => {
                        self.error = Some(if action == HistoryAction::Update {
                            format!("撤回修改失败：{error:#}")
                        } else {
                            format!("恢复记忆失败：{error:#}")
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
                        self.error = Some(format!("无法打开 MEMORY.md：{error:#}"));
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn memory_scope_label(&self, scope: &MemoryScope) -> String {
        match scope {
            MemoryScope::Global => "全局记忆".into(),
            MemoryScope::Bot(id) => match self.view.library.global_bot(*id) {
                Some(bot) => format!("{} · 对话记忆", bot.name),
                None => "Bot 记忆".into(),
            },
            MemoryScope::Project(key) => match self.view.library.project_by_memory_key(key) {
                Some(project) => format!("项目记忆 · {}", project.name()),
                None => "项目记忆".into(),
            },
        }
    }

    fn move_targets(&self, current: &MemoryScope) -> Vec<(MemoryScope, String)> {
        let mut out = Vec::new();
        if *current != MemoryScope::Global {
            out.push((MemoryScope::Global, "全局记忆".into()));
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
                out.push((scope, format!("项目 · {}", project.name())));
            }
        }
        out
    }

    fn memory_header(&self, scope: &MemoryScope, cx: &Context<Self>) -> (Div, String) {
        let theme = cx.theme();
        let (breadcrumb_title, subtitle, show_global_switch) = match scope {
            MemoryScope::Global => (
                "全局记忆".to_owned(),
                "跨项目共享的用户偏好、本机环境与通用教训，所有会话与全局 Bot 均可参考。"
                    .to_owned(),
                false,
            ),
            MemoryScope::Bot(id) => match self.view.library.global_bot(*id) {
                Some(bot) => (
                    format!("{} / 对话记忆", bot.name),
                    "该 Bot 的专属对话记忆。在「对话」中运行时仅加载全局记忆与本记忆；进入具体项目时才按需附加当前项目记忆。"
                        .to_owned(),
                    true,
                ),
                None => (
                    "Bot 记忆".to_owned(),
                    "管理该 Bot 的长期记忆条目。".to_owned(),
                    true,
                ),
            },
            MemoryScope::Project(key) => match self.view.library.project_by_memory_key(key) {
                Some(project) => (
                    format!("{} / 项目记忆", project.name()),
                    format!(
                        "属于项目「{}」的共享记忆，该项目下所有工作树、普通对话及任意 Bot 进入此项目时自动生效，删除工作树不会丢失。",
                        project.name()
                    ),
                    true,
                ),
                None => (
                    "项目记忆".to_owned(),
                    "管理该项目的共享记忆条目。".to_owned(),
                    true,
                ),
            },
        };

        let scope_icon = match scope {
            MemoryScope::Global => Asset::Globe,
            MemoryScope::Bot(_) => Asset::Brain,
            MemoryScope::Project(_) => Asset::Folder,
        };

        let header = row()
            .w_full()
            .gap_2()
            .items_center()
            .child(
                Button::new("memory-back")
                    .ghost()
                    .small()
                    .icon(Asset::ChevronLeft)
                    .size(px(28.))
                    .rounded(px(8.))
                    .accessibility_label("返回")
                    .tooltip("返回")
                    .on_click(cx.listener(|s, _, w, cx| s.click(Click::Cancel, w, cx))),
            )
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(
                        row()
                            .size(px(26.))
                            .rounded(px(8.))
                            .flex_shrink_0()
                            .justify_center()
                            .bg(theme.primary.opacity(0.12))
                            .child(
                                Icon::new(scope_icon)
                                    .with_size(px(14.))
                                    .text_color(theme.primary),
                            ),
                    )
                    .child({
                        let tip = breadcrumb_title.clone();
                        div()
                            .id("memory-panel-title")
                            .flex_1()
                            .min_w_0()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .truncate()
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            .child(breadcrumb_title)
                    }),
            )
            .when(show_global_switch, |d| {
                d.child(
                    Button::new("memory-switch-global")
                        .ghost()
                        .small()
                        .icon(Asset::Globe)
                        .label("全局记忆")
                        .rounded(px(8.))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.click(
                                Click::Memory(MemoryAction::SwitchScope(MemoryScope::Global)),
                                w,
                                cx,
                            );
                        })),
                )
            })
            .child(
                Button::new("memory-close-all")
                    .ghost()
                    .small()
                    .label("返回会话")
                    .rounded(px(8.))
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.form = None;
                        s.error = None;
                        s.focus.focus(w, cx);
                        cx.notify();
                    })),
            );
        (header, subtitle)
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
                    .aria_label("它知道的事")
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
                    .child("它知道的事")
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
                    .aria_label("历史记录")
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
                    .child("历史记录")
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
                            .accessibility_label("打开 MEMORY.md")
                            .tooltip("在外部编辑器中打开 MEMORY.md")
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
                            .child(format!("{line_count} / {max_lines} 行")),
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
                        .aria_label("记住新的内容"),
                ),
            )
            .child(
                Button::new("memory-add-submit")
                    .primary()
                    .small()
                    .h(px(26.))
                    .px_2p5()
                    .rounded(px(7.))
                    .label("记住")
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.click(Click::Memory(MemoryAction::Add(scope_add.clone())), w, cx);
                    })),
            )
    }

    pub(super) fn memory_panel(&self, scope: &MemoryScope, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let store = MemoryStore::new(&self.ui_state_dir);
        let mut doc_error = None;
        let doc = store.load(scope).unwrap_or_else(|error| {
            doc_error = Some(format!("无法读取记忆：{error:#}"));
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
            history_error = Some(format!("无法读取记忆历史：{error:#}"));
            Vec::new()
        });
        let entry_count = doc.entries.len();
        let history_count = history.len();
        let line_count = doc.line_count;
        let max_lines = doc.max_lines;
        let (header, subtitle) = self.memory_header(scope, cx);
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
                    .child(hint("还没有记忆条目", cx))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("在上方直接输入添加，或在对话中让智能体自主判断并记录。"),
                    )
            } else {
                col().w_full().gap_2().children(doc.entries.into_iter().map(|entry| {
                    let is_editing = edit_index == Some(entry.index);
                    let entry_index = entry.index;
                    let date_label = format_date_cn(entry.date.as_deref());
                    let scope_save = scope.clone();
                    let scope_del = scope.clone();
                    let scope_move_from = scope.clone();
                    let edit_entry = entry.clone();
                    let move_entry = entry.clone();
                    let delete_entry = entry.clone();
                    let targets = move_targets.clone();
                    let weak = cx.weak_entity();

                    if is_editing {
                        return col()
                            .id(SharedString::from(format!("memory-edit-{entry_index}")))
                            .w_full()
                            .gap_2()
                            .p_3()
                            .rounded(px(12.))
                            .bg(surfaces.composer)
                            .border_1()
                            .border_color(theme.ring)
                            .child(
                                Textarea::new(&self.memory_panel.edit_input)
                                    .h(px(84.))
                                    .aria_label("编辑记忆内容"),
                            )
                            .child(
                                row()
                                    .justify_end()
                                    .gap_1p5()
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "memory-cancel-edit-{entry_index}"
                                        )))
                                        .ghost()
                                        .small()
                                        .label("取消")
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            s.click(
                                                Click::Memory(MemoryAction::CancelEdit),
                                                w,
                                                cx,
                                            );
                                        })),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "memory-save-edit-{entry_index}"
                                        )))
                                        .primary()
                                        .small()
                                        .label("保存")
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(
                                                Click::Memory(MemoryAction::SaveEdit(scope_save.clone())),
                                                w,
                                                cx,
                                            );
                                        })),
                                    ),
                            )
                            .into_any_element();
                    }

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
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(if date_label.is_empty() {
                                            "手动写入".to_owned()
                                        } else {
                                            date_label
                                        }),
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
                                            .icon(Asset::Pencil)
                                            .size(px(24.))
                                            .rounded(px(6.))
                                            .accessibility_label("编辑记忆")
                                            .tooltip("编辑")
                                            .on_click(cx.listener(move |s, _, w, cx| {
                                                s.click(
                                                    Click::Memory(MemoryAction::StartEdit(edit_entry.clone())),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                        )
                                        .when(!targets.is_empty(), |d| {
                                            d.child(
                                                Button::new(SharedString::from(format!(
                                                    "memory-move-btn-{entry_index}"
                                                )))
                                                .ghost()
                                                .icon(Asset::ArrowUpRight)
                                                .size(px(24.))
                                                .rounded(px(6.))
                                                .accessibility_label("转移记忆归属")
                                                .tooltip("转移归属到其他记忆库")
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
                                                                        MemoryScope::Global => {
                                                                            Asset::Globe
                                                                        }
                                                                        MemoryScope::Bot(_) => {
                                                                            Asset::Bot
                                                                        }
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
                                            .icon(Asset::Trash)
                                            .size(px(24.))
                                            .rounded(px(6.))
                                            .accessibility_label("删除记忆")
                                            .tooltip("删除")
                                            .on_click(cx.listener(move |s, _, w, cx| {
                                                s.click(
                                                    Click::Memory(MemoryAction::Delete(
                                                        scope_del.clone(),
                                                        delete_entry.clone(),
                                                    )),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                        ),
                                ),
                        )
                        .into_any_element()
                }))
            }
        } else if history.is_empty() {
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
                .child(hint("暂无记忆变更历史", cx))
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
                            if item.actor.is_empty() || item.actor == "手动" {
                                "手动".into()
                            } else {
                                format!("手动 · {}", item.actor)
                            }
                        }
                        HistorySource::Agent => format!("智能体 · {}", item.actor),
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
                                                    "撤回修改"
                                                } else {
                                                    "恢复"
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
        };

        col()
            .gap_3()
            .p_4()
            .rounded(px(16.))
            .bg(surfaces.card)
            .border_1()
            .border_color(theme.border)
            .child(header)
            .child(
                div()
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(theme.muted_foreground)
                    .child(subtitle),
            )
            .child(tabs)
            .when(tab_entries_active && doc_error.is_none(), |d| {
                d.child(self.memory_quick_add(scope, cx))
            })
            .child(meta_bar)
            .when(doc_error.is_none() && line_count >= max_lines, |d| {
                d.child(hint(
                    "已达行数上限。可删除、移出条目，或打开文件精简正文。",
                    cx,
                ))
            })
            .child(body)
    }
}
