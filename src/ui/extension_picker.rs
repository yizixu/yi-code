//! Extension (skills / MCP servers / workbench tools) picker shared by the Bot
//! editor and the per-session toolbar button.
//!
//! Both entry points open the same popover. The popover edits a *draft*; nothing
//! is persisted until the user presses Apply:
//! - `PickerOwner::Bot` writes the draft back into `BotEditor::extensions`
//!   (persisted by "Save Bot").
//! - `PickerOwner::Session` calls `Workspace::apply_session_extensions`
//!   (`None` follows the Bot, `Some` is an explicit custom selection).

use super::*;
use gpui::assets::IconName;
use gpui::component::{checkbox::Checkbox, popover::Popover, popover::PopoverState};
use std::collections::BTreeSet;
use yi_engine::extensions::{self, ExtensionSelection, Extensions};
use yi_engine::skills::{self, Skill};

#[derive(Clone, PartialEq, Eq)]
pub(super) enum PickerOwner {
    Bot,
    Session(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum PickerTab {
    #[default]
    Skills,
    Servers,
    Tools,
}

impl PickerTab {
    fn short_label(self) -> &'static str {
        match self {
            Self::Skills => t("Skills", "技能"),
            Self::Servers => t("MCP", "MCP"),
            Self::Tools => t("Tools", "工具"),
        }
    }

    fn long_label(self) -> &'static str {
        match self {
            Self::Skills => t("Skills", "技能"),
            Self::Servers => t("MCP Servers", "MCP 服务"),
            Self::Tools => t("Built-in Tools", "内置工具"),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Skills => "skills",
            Self::Servers => "mcp",
            Self::Tools => "tools",
        }
    }
}

struct ServerInfo {
    name: String,
    endpoint: String,
    enabled: bool,
}

#[derive(Default)]
struct Catalog {
    skills: Vec<Skill>,
    skills_failed: bool,
    disabled_skills: BTreeSet<String>,
    servers: Vec<ServerInfo>,
    servers_failed: bool,
}

struct Item {
    key: String,
    name: String,
    detail: String,
    /// Disabled globally in Settings; kept visible but cannot be newly selected.
    disabled: bool,
}

impl Item {
    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || [&self.key, &self.name, &self.detail]
                .iter()
                .any(|text| text.to_lowercase().contains(query))
    }
}

#[derive(Default)]
pub(super) struct ExtensionPicker {
    owner: Option<PickerOwner>,
    tab: PickerTab,
    draft: ExtensionSelection,
    /// What would be saved if the user changes nothing; drives the Apply state.
    original: Option<ExtensionSelection>,
    /// `Some` only for sessions that belong to a Bot: the Bot's own selection.
    bot_selection: Option<ExtensionSelection>,
    follow: bool,
    custom_draft: Option<ExtensionSelection>,
    show_servers: bool,
    search: Option<Entity<InputState>>,
    catalog: Catalog,
}

fn skill_label(name: &str) -> &str {
    match name {
        "yi-code" => t("Workbench Operations", "工作台操作"),
        "yi-orchestration" => t("Multi-Agent Collaboration", "多智能体协作"),
        "yi-code-review" => t("Code Review", "代码审查"),
        "yi-advisor" => t("Second Opinion", "第二意见"),
        "yi-committee" => t("Committee Consultation", "委员会会诊"),
        "yi-handoff" => t("Task Handoff", "任务交接"),
        other => other,
    }
}

fn tool_label(key: &str) -> String {
    skills::tool_group_label(key).to_owned()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl ExtensionPicker {
    /// Forget the open popover (used when its host form is rebuilt).
    pub(super) fn close(&mut self) {
        self.owner = None;
    }

    fn close_if(&mut self, owner: &PickerOwner) {
        if self.owner.as_ref() == Some(owner) {
            self.owner = None;
        }
    }

    fn visible_tabs(&self) -> Vec<PickerTab> {
        let mut tabs = vec![PickerTab::Skills];
        if self.show_servers {
            tabs.push(PickerTab::Servers);
        }
        tabs.push(PickerTab::Tools);
        tabs
    }

    fn set(&self, tab: PickerTab) -> &BTreeSet<String> {
        match tab {
            PickerTab::Skills => &self.draft.skills,
            PickerTab::Servers => &self.draft.mcp_servers,
            PickerTab::Tools => &self.draft.tools,
        }
    }

    fn set_mut(&mut self, tab: PickerTab) -> &mut BTreeSet<String> {
        match tab {
            PickerTab::Skills => &mut self.draft.skills,
            PickerTab::Servers => &mut self.draft.mcp_servers,
            PickerTab::Tools => &mut self.draft.tools,
        }
    }

    fn items(&self, tab: PickerTab) -> Vec<Item> {
        match tab {
            PickerTab::Skills => self
                .catalog
                .skills
                .iter()
                .map(|skill| Item {
                    key: skill.name.clone(),
                    name: skill_label(&skill.name).to_owned(),
                    detail: one_line(&skill.description),
                    disabled: self.catalog.disabled_skills.contains(&skill.name),
                })
                .collect(),
            PickerTab::Servers => self
                .catalog
                .servers
                .iter()
                .map(|server| Item {
                    key: server.name.clone(),
                    name: server.name.clone(),
                    detail: server.endpoint.clone(),
                    disabled: !server.enabled,
                })
                .collect(),
            PickerTab::Tools => skills::TOOL_GROUPS
                .iter()
                .map(|&(key, _)| Item {
                    key: key.to_owned(),
                    name: tool_label(key),
                    detail: String::new(),
                    disabled: false,
                })
                .collect(),
        }
    }

    fn query(&self, cx: &App) -> String {
        self.search
            .as_ref()
            .map(|search| search.read(cx).value().trim().to_lowercase())
            .unwrap_or_default()
    }

    fn toggle(&mut self, tab: PickerTab, key: &str, on: bool) {
        if self.follow {
            return;
        }
        let set = self.set_mut(tab);
        if on {
            set.insert(key.to_owned());
            if tab == PickerTab::Skills {
                extensions::link_required_tools(&mut self.draft);
            }
        } else {
            set.remove(key);
        }
    }

    /// Select (or clear) every item currently visible under the search filter.
    fn set_visible(&mut self, tab: PickerTab, query: &str, on: bool) {
        if self.follow {
            return;
        }
        let keys: Vec<String> = self
            .items(tab)
            .into_iter()
            .filter(|item| item.matches(query) && (!on || !item.disabled))
            .filter(|item| on || tab != PickerTab::Tools || !self.required_tool(&item.key))
            .map(|item| item.key)
            .collect();
        for key in keys {
            self.toggle(tab, &key, on);
        }
    }

    fn set_follow(&mut self, follow: bool) {
        let Some(bot) = self.bot_selection.clone() else {
            return;
        };
        if self.follow == follow {
            return;
        }
        if follow {
            self.custom_draft = Some(std::mem::replace(&mut self.draft, bot));
        } else {
            self.draft = self.custom_draft.take().unwrap_or(bot);
        }
        self.follow = follow;
    }

    fn required_tool(&self, key: &str) -> bool {
        self.draft
            .skills
            .iter()
            .any(|skill| extensions::required_tools(skill).contains(&key))
    }

    /// The value to persist for a session (`None` = follow the Bot / default).
    fn session_result(&self) -> Option<ExtensionSelection> {
        if self.bot_selection.is_some() {
            (!self.follow).then(|| self.draft.clone())
        } else {
            (self.draft != ExtensionSelection::default()).then(|| self.draft.clone())
        }
    }

    fn dirty(&self) -> bool {
        match &self.owner {
            Some(PickerOwner::Bot) => self.original.as_ref() != Some(&self.draft),
            Some(PickerOwner::Session(_)) => self.session_result() != self.original,
            None => false,
        }
    }
}

fn counts_label(selection: &ExtensionSelection) -> String {
    tf!(
        "Skills {} · MCP {} · Tools {}",
        "技能 {} · MCP {} · 工具 {}",
        selection.skills.len(),
        selection.mcp_servers.len(),
        selection.tools.len()
    )
}

impl Workspace {
    /// Open the shared popover: reload the catalog and build the draft for `owner`.
    fn open_extension_picker(
        &mut self,
        owner: PickerOwner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut catalog = Catalog::default();
        match skills::list(&self.ui_state_dir) {
            Ok(list) => catalog.skills = list,
            Err(_) => catalog.skills_failed = true,
        }
        match Extensions::load(&self.ui_state_dir) {
            Ok(config) => {
                catalog.disabled_skills = config.disabled_skills;
                catalog.servers = config
                    .mcp_servers
                    .into_iter()
                    .map(|(name, server)| ServerInfo {
                        endpoint: server.transport.endpoint().to_owned(),
                        enabled: server.enabled,
                        name,
                    })
                    .collect();
            }
            Err(_) => catalog.servers_failed = true,
        }

        let mut original = None;
        let mut bot_selection = None;
        let mut follow = false;
        let (mut draft, show_servers) = match &owner {
            PickerOwner::Bot => (
                self.bot_editor.extensions.clone(),
                self.bot_editor.agent != Agent::PiChat,
            ),
            PickerOwner::Session(slug) => {
                let library = &self.view.library;
                let conversation = library
                    .session_workspace(slug)
                    .map(|(_, _, conversation)| conversation);
                original = conversation.and_then(|c| c.extensions.clone());
                bot_selection = conversation
                    .and_then(|c| c.bot_id)
                    .and_then(|id| library.global_bot(id))
                    .map(|bot| bot.defaults.extensions.clone());
                follow = bot_selection.is_some() && original.is_none();
                (
                    library.session_extensions(slug),
                    conversation.is_none_or(|c| c.agent != Agent::PiChat),
                )
            }
        };
        // Drop names that no longer exist so stale entries cannot linger.
        if !catalog.skills_failed {
            draft
                .skills
                .retain(|name| catalog.skills.iter().any(|skill| &skill.name == name));
        }
        if show_servers && !catalog.servers_failed {
            draft
                .mcp_servers
                .retain(|name| catalog.servers.iter().any(|server| &server.name == name));
        }
        if owner == PickerOwner::Bot {
            original = Some(draft.clone());
        }

        let search = match self.extension_picker.search.clone() {
            Some(search) => search,
            None => {
                let search = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(t("Search name or description…", "搜索名称或描述…"))
                });
                cx.subscribe_in(&search, window, |_, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
                .detach();
                search
            }
        };
        search.update(cx, |input, cx| input.set_value("", window, cx));
        search.focus_handle(cx).focus(window, cx);

        self.extension_picker = ExtensionPicker {
            owner: Some(owner),
            tab: PickerTab::Skills,
            draft,
            original,
            bot_selection,
            follow,
            custom_draft: None,
            show_servers,
            search: Some(search),
            catalog,
        };
        cx.notify();
    }

    /// Returns whether the popover can close (apply succeeded).
    fn apply_extension_picker(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(owner) = self.extension_picker.owner.clone() else {
            return false;
        };
        match owner {
            PickerOwner::Bot => {
                self.bot_editor.extensions = self.extension_picker.draft.clone();
                cx.notify();
                true
            }
            PickerOwner::Session(slug) => {
                let selection = self.extension_picker.session_result();
                match self.apply_session_extensions(&slug, selection, cx) {
                    Ok(()) => {
                        cx.notify();
                        true
                    }
                    Err(error) => {
                        self.push_notice(
                            notices::NoticeLevel::Error,
                            tf!(
                                "Failed to update session extensions. {error:#}",
                                "无法更新会话扩展。{error:#}"
                            ),
                            cx,
                        );
                        false
                    }
                }
            }
        }
    }

    /// Toolbar button for the current session; opens the shared picker popover.
    pub(super) fn session_extension_button(&self, slug: &str, cx: &Context<Self>) -> AnyElement {
        let count = self.view.library.session_extensions(slug).count();
        let label: SharedString = if count > 0 {
            tf!("Extensions · {count} selected", "扩展 · 已选 {count} 项").into()
        } else {
            t("Extensions", "扩展").into()
        };
        let trigger = Button::new(SharedString::from(format!("session-extensions-btn-{slug}")))
            .debug_selector(|| "session-extensions-trigger".into())
            .ghost()
            .small()
            .h(px(30.))
            .flex_shrink_0()
            .rounded(px(8.))
            .icon(Icon::new(IconName::Layers))
            .when(count > 0, |button| button.label(count.to_string()))
            .accessibility_label(label.clone())
            .tooltip(label);
        self.extension_popover(
            SharedString::from(format!("session-extensions-{slug}")),
            PickerOwner::Session(slug.to_owned()),
            Anchor::BottomLeft,
            trigger,
            false,
            cx,
        )
    }

    /// Form field for the Bot editor: summary button that opens the picker.
    pub(super) fn bot_extension_field(&self, cx: &Context<Self>) -> Div {
        let selection = &self.bot_editor.extensions;
        let count = selection.count();
        let summary: SharedString = if count == 0 {
            t("None selected", "未选择").into()
        } else {
            tf!("{} selected", "已选 {} 项", count).into()
        };
        let trigger = Button::new("bot-extensions-btn")
            .w_full()
            .h(px(ACTION_HEIGHT))
            .dropdown_caret(true)
            .label(summary.clone())
            .accessibility_label(tf!("Bot extensions, {summary}", "Bot 扩展，{summary}"))
            .disabled(self.is_processing());
        let detail = if count == 0 {
            t(
                "New Bots start with no skills, MCP servers, or built-in tools.",
                "新建 Bot 默认不启用任何技能、MCP 服务或内置工具。",
            )
            .to_owned()
        } else {
            counts_label(selection)
        };
        col()
            .gap_1p5()
            .child(hint(t("Extensions", "扩展"), cx))
            .child(if self.is_processing() {
                trigger.into_any_element()
            } else {
                self.extension_popover(
                    SharedString::from("bot-extensions-popover"),
                    PickerOwner::Bot,
                    Anchor::TopLeft,
                    trigger,
                    true,
                    cx,
                )
            })
            .child(hint(detail, cx))
    }

    fn extension_popover(
        &self,
        id: SharedString,
        owner: PickerOwner,
        anchor: Anchor,
        trigger: Button,
        full_width: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let weak_open = cx.weak_entity();
        let weak_content = cx.weak_entity();
        let owner_open = owner.clone();
        let popover_bg = cx.theme().popover;
        let line = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx).line;
        let shadow = Surfaces::pane_shadow(cx);
        Popover::new(id)
            .anchor(anchor)
            .offset(px(6.))
            .p_0()
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow)
            .when(full_width, |popover| {
                popover.trigger_style(StyleRefinement::default().w_full())
            })
            .trigger(trigger)
            .on_open_change(move |open, window, cx| {
                let open = *open;
                let owner = owner_open.clone();
                let _ = weak_open.update(cx, |s, cx| {
                    if open {
                        s.open_extension_picker(owner, window, cx);
                    } else {
                        s.extension_picker.close_if(&owner);
                        cx.notify();
                    }
                });
            })
            .content(move |_, window, cx| {
                let popover = cx.weak_entity();
                let Some(workspace) = weak_content.upgrade() else {
                    return div();
                };
                let viewport = window.viewport_size();
                let width = (f32::from(viewport.width) - 24.).clamp(260., 360.);
                let list_height = (f32::from(viewport.height) - 380.).clamp(96., 260.);
                workspace.read(cx).extension_panel(
                    &owner,
                    width,
                    list_height,
                    &weak_content,
                    &popover,
                    cx,
                )
            })
            .into_any_element()
    }

    fn extension_panel(
        &self,
        owner: &PickerOwner,
        width: f32,
        list_height: f32,
        weak: &WeakEntity<Self>,
        popover: &WeakEntity<PopoverState>,
        cx: &App,
    ) -> Div {
        let picker = &self.extension_picker;
        if picker.owner.as_ref() != Some(owner) {
            // The open callback has not run yet (or another picker took over).
            return col().w(px(width)).h(px(48.));
        }
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let is_session = matches!(owner, PickerOwner::Session(_));
        let follow = picker.follow;
        let visible_tabs = picker.visible_tabs();
        let tab = if visible_tabs.contains(&picker.tab) {
            picker.tab
        } else {
            PickerTab::Skills
        };
        let query = picker.query(cx);
        let items = picker.items(tab);
        let total = items.len();
        let visible: Vec<Item> = items
            .into_iter()
            .filter(|item| item.matches(&query))
            .collect();
        let selected_count = picker.set(tab).len();
        let can_select_all = !follow
            && visible
                .iter()
                .any(|item| !item.disabled && !picker.set(tab).contains(&item.key));
        let can_clear = !follow
            && visible.iter().any(|item| {
                picker.set(tab).contains(&item.key)
                    && (tab != PickerTab::Tools || !picker.required_tool(&item.key))
            });

        let header = row()
            .w_full()
            .items_center()
            .gap_2()
            .px_3()
            .pt_3()
            .pb_2()
            .child(
                Icon::new(IconName::Layers)
                    .with_size(px(15.))
                    .text_color(cx.theme().ring),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(t("Extensions", "扩展")),
            )
            .child(
                div()
                    .px_1p5()
                    .py(px(1.))
                    .rounded_full()
                    .bg(surfaces.tint)
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .font_family(mono_font(cx))
                    .text_color(cx.theme().ring)
                    .child(picker.draft.count().to_string()),
            )
            .when(!follow && picker.draft.count() > 0, |header| {
                let weak = weak.clone();
                header.child(div().flex_1()).child(
                    Button::new("ext-clear-all")
                        .ghost()
                        .xsmall()
                        .label(t("Clear all", "全部清空"))
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.extension_picker.draft = ExtensionSelection::default();
                                cx.notify();
                            });
                        }),
                )
            });

        let follow_row = picker.bot_selection.is_some().then(|| {
            let modes = [
                ("ext-follow-bot", t("Follow Bot", "跟随 Bot"), true),
                ("ext-custom", t("Custom", "自定义"), false),
            ];
            let mode_tabs = segmented_tabs("ext-mode-tabs", &surfaces)
                .aria_label(t("Extension source", "扩展来源"))
                .children(modes.into_iter().enumerate().map(|(index, (id, label, value))| {
                    let weak = weak.clone();
                    segmented_tab(id, label, follow == value, &surfaces, cx)
                        .set_position(index + 1, modes.len())
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.extension_picker.set_follow(value);
                                cx.notify();
                            });
                        })
                }));
            col()
                .px_3()
                .pb_2()
                .gap_1()
                .child(mode_tabs)
                .child(hint(
                    if follow {
                        t(
                            "Using the Bot's selection. Switch to Custom to change it for this session only.",
                            "当前沿用 Bot 的设置。切换到自定义后仅影响本会话。",
                        )
                    } else {
                        t(
                            "Custom selection for this session only.",
                            "仅本会话使用自定义选择。",
                        )
                    },
                    cx,
                ))
        });

        let tabs = segmented_tabs("ext-category-tabs", &surfaces)
            .aria_label(t("Extension category", "扩展分类"))
            .children(
                visible_tabs
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(index, candidate)| {
                        let weak = weak.clone();
                        let label = candidate.short_label();
                        let count = picker.set(candidate).len();
                        segmented_tab(
                            ("ext-tab", candidate as usize),
                            label,
                            candidate == tab,
                            &surfaces,
                            cx,
                        )
                        .debug_selector(move || format!("ext-tab-{}", candidate.id()))
                        .set_position(index + 1, visible_tabs.len())
                        .accessibility_label(format!("{label} {count}"))
                        .px_1()
                        .gap_1()
                        .child(div().flex_shrink_0().child(count.to_string()))
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                if let Some(search) = &s.extension_picker.search {
                                    search.update(cx, |input, cx| input.set_value("", window, cx));
                                }
                                s.extension_picker.tab = candidate;
                                cx.notify();
                            });
                        })
                    }),
            );

        let search = picker.search.as_ref().map(|search| {
            Input::new(search)
                .small()
                .cleanable(true)
                .prefix(
                    Icon::new(IconName::Search)
                        .with_size(px(13.))
                        .text_color(cx.theme().muted_foreground),
                )
                .aria_label(t("Search extensions", "搜索扩展"))
        });

        let bulk_button = |id: &'static str, label: &'static str, enabled: bool, on: bool| {
            let weak = weak.clone();
            let query = query.clone();
            Button::new(id)
                .ghost()
                .xsmall()
                .label(label)
                .accessibility_label(format!("{label} · {}", tab.long_label()))
                .disabled(!enabled)
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |s, cx| {
                        s.extension_picker.set_visible(tab, &query, on);
                        cx.notify();
                    });
                })
        };
        let toolbar = row()
            .w_full()
            .items_center()
            .justify_between()
            .px_3()
            .pb_1()
            .child(hint(
                tf!(
                    "{} · {}/{} selected",
                    "{} · 已选 {}/{}",
                    tab.long_label(),
                    selected_count,
                    total
                ),
                cx,
            ))
            .child(
                row()
                    .gap_1()
                    .child(bulk_button(
                        "ext-all",
                        t("Select All", "全选"),
                        can_select_all,
                        true,
                    ))
                    .child(bulk_button(
                        "ext-clear",
                        t("Clear", "清空"),
                        can_clear,
                        false,
                    )),
            );

        let list = col()
            .id(SharedString::from(format!("ext-list-{}", tab.id())))
            .gap_0p5()
            .px_3();
        let list = if visible.is_empty() {
            let message = if !query.is_empty() {
                t("No matches", "没有匹配项")
            } else {
                match tab {
                    PickerTab::Skills if picker.catalog.skills_failed => {
                        t("Failed to load skills", "读取技能失败")
                    }
                    PickerTab::Skills => t("No skills available", "暂无可选技能"),
                    PickerTab::Servers if picker.catalog.servers_failed => {
                        t("Failed to load MCP servers", "读取 MCP 服务失败")
                    }
                    PickerTab::Servers => t(
                        "No MCP servers yet. Add one in Settings → MCP Servers.",
                        "暂无 MCP 服务，请先在设置 → MCP 服务中添加。",
                    ),
                    PickerTab::Tools => t("No built-in tools available", "暂无可选内置工具"),
                }
            };
            list.justify_center().child(hint(message, cx).text_center())
        } else {
            let children = visible.into_iter().map(|item| {
                let weak = weak.clone();
                let checked = picker.set(tab).contains(&item.key);
                let linked = tab == PickerTab::Tools && picker.required_tool(&item.key);
                let locked = follow || linked || (item.disabled && !checked);
                let required: Vec<String> = if tab == PickerTab::Skills {
                    extensions::required_tools(&item.key)
                        .iter()
                        .map(|tool| tool_label(tool))
                        .collect()
                } else {
                    Vec::new()
                };
                let key = item.key.clone();
                let element_key = SharedString::from(format!("{}:{}", tab.id(), item.key));
                let display: SharedString = item.name.clone().into();
                let tooltip = if linked {
                    t("Required by a selected skill", "已选技能需要此工具组").to_owned()
                } else if item.disabled {
                    tf!(
                        "{} is disabled globally; it will not be active until re-enabled in Settings.",
                        "{} 已在设置中全局停用，重新启用前不会生效。",
                        item.name
                    )
                } else {
                    item.detail.clone()
                };
                col()
                    .w_full()
                    .flex_shrink_0()
                    .py_1()
                    .when(item.disabled, |d| d.opacity(0.7))
                    .child(
                        row()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Checkbox::new((ElementId::from("ext-item"), element_key))
                                        .label(display)
                                        .accessibility_label(format!(
                                            "{} · {}",
                                            tab.long_label(),
                                            item.name
                                        ))
                                        .checked(checked)
                                        .disabled(locked)
                                        .when(!tooltip.is_empty(), |checkbox| {
                                            checkbox.tooltip(tooltip)
                                        })
                                        .on_change(move |checked, _, cx| {
                                            let checked = *checked;
                                            let key = key.clone();
                                            let _ = weak.update(cx, |s, cx| {
                                                s.extension_picker.toggle(tab, &key, checked);
                                                cx.notify();
                                            });
                                        }),
                                ),
                            )
                            .when(item.disabled, |d| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(surfaces.warning.opacity(0.14))
                                        .text_size(px(10.5))
                                        .text_color(surfaces.warning)
                                        .child(t("Off globally", "全局停用")),
                                )
                            }),
                    )
                    .when(!item.detail.is_empty(), |d| {
                        d.child(
                            div()
                                .pl(px(26.))
                                .pr_1()
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(item.detail.clone()),
                        )
                    })
                    .when(!required.is_empty(), |d| {
                        d.child(
                            div()
                                .pl(px(26.))
                                .pr_1()
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(tf!(
                                    "Needs tools: {}",
                                    "需要工具：{}",
                                    required.join(t(", ", "、"))
                                )),
                        )
                    })
            });
            list.pr_4().children(children)
        };
        let list = scroll_edges::VerticalScroll::new(list)
            .h(px(list_height))
            .scrollbar();

        let manage = match tab {
            PickerTab::Skills | PickerTab::Servers => {
                let weak = weak.clone();
                let popover = popover.clone();
                let servers = tab == PickerTab::Servers;
                Button::new("ext-manage")
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::ExternalLink))
                    .label(if servers {
                        t("Manage MCP", "管理 MCP")
                    } else {
                        t("Manage Skills", "管理技能")
                    })
                    .on_click(move |_, window, cx| {
                        let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                        let _ = weak.update(cx, |s, cx| {
                            if servers {
                                s.open_mcp_settings(window, cx);
                            } else {
                                s.open_skills_settings(window, cx);
                            }
                        });
                    })
                    .into_any_element()
            }
            PickerTab::Tools => div().into_any_element(),
        };

        let cancel = {
            let popover = popover.clone();
            Button::new("ext-cancel")
                .small()
                .label(t("Cancel", "取消"))
                .on_click(move |_, window, cx| {
                    let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                })
        };
        let apply = {
            let weak = weak.clone();
            let popover = popover.clone();
            Button::new("ext-apply")
                .debug_selector(|| "ext-apply".into())
                .primary()
                .small()
                .label(t("Apply", "应用"))
                .disabled(!picker.dirty())
                .on_click(move |_, window, cx| {
                    let applied = weak
                        .update(cx, |s, cx| s.apply_extension_picker(cx))
                        .unwrap_or(false);
                    if applied {
                        let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                    }
                })
        };
        let footer = col()
            .w_full()
            .gap_1p5()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(surfaces.line)
            .when(is_session, |d| {
                d.child(hint(
                    t(
                        "Changes apply automatically on the next turn.",
                        "更改将在下一轮对话自动生效。",
                    ),
                    cx,
                ))
            })
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(manage)
                    .child(row().gap_2().child(cancel).child(apply)),
            );

        col()
            .debug_selector(|| "extension-panel".into())
            .w(px(width))
            .child(header)
            .children(follow_row)
            .child(div().px_3().pb_2().child(tabs))
            .children(search.map(|search| div().px_3().pb_2().child(search)))
            .child(toolbar)
            .child(div().pb_2().child(list))
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::{Agent, PickerTab, Skill, Workspace};

    #[gpui::test]
    fn extension_tabs_keep_panel_and_actions_in_place(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
            cx.set_reduce_motion(true);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = crate::store::Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::CodexChat).unwrap();
        let backend = root.path().join("no-backend");
        std::fs::write(&backend, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(backend, w, cx);
            ws.error = None;
            ws.view.library = store.library.clone();
            ws.view.work_dir = Some(root.path().into());
            ws
        });
        cx.run_until_parked();
        let trigger = cx.debug_bounds("session-extensions-trigger").unwrap();
        cx.simulate_click(trigger.center(), Default::default());
        workspace.update(cx, |ws, cx| {
            let catalog = &mut ws.extension_picker.catalog;
            catalog.skills = (0..20)
                .map(|i| Skill {
                    name: format!("skill-{i}"),
                    description: String::new(),
                })
                .collect();
            catalog.servers.clear();
            cx.notify();
        });
        cx.run_until_parked();
        let panel = cx.debug_bounds("extension-panel").unwrap();
        let apply = cx.debug_bounds("ext-apply").unwrap();
        for (selector, tab) in [
            ("ext-tab-mcp", PickerTab::Servers),
            ("ext-tab-tools", PickerTab::Tools),
            ("ext-tab-skills", PickerTab::Skills),
        ] {
            let button = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(button.center(), Default::default());
            cx.run_until_parked();
            workspace.read_with(cx, |ws, _| assert!(ws.extension_picker.tab == tab));
            assert_eq!(cx.debug_bounds("extension-panel"), Some(panel));
            assert_eq!(cx.debug_bounds("ext-apply"), Some(apply));
        }
    }
}
