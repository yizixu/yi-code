use super::acp_chat::{segment_group, segment_pill_item};
use super::*;
use crate::store::{Bot, BotDefaults, DefaultThoughtLevel};
use clap::ValueEnum;
use gpui::component::{checkbox::Checkbox, popover::Popover};
use yi_engine::skills::{self, Skill};

pub(super) struct BotEditor {
    name: Entity<InputState>,
    prompt: Entity<TextareaState>,
    agent: Agent,
    model: Entity<InputState>,
    effort: DefaultThoughtLevel,
    fast: Option<bool>,
    available_skills: anyhow::Result<Vec<Skill>>,
    skills: Option<Vec<String>>,
    tools: Option<Vec<String>>,
}

impl BotEditor {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "e.g. Secretary, Translator, Architecture Advisor",
                "例如：秘书、翻译官、架构顾问",
            ))
        });
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(t(
                "e.g. You are my personal assistant skilled at weekly reports, tracking tasks, and polishing emails. Keep replies concise and lead with key takeaways.",
                "例如：你是我的私人工作秘书，擅长整理周报、追踪待办和润色邮件。回答精炼直接，重要事项先给结论。",
            ))
        });
        cx.subscribe_in(&prompt, window, |_, input, event: &InputEvent, w, cx| {
            if matches!(
                event,
                InputEvent::PressEnter {
                    secondary: false,
                    ..
                }
            ) {
                input.update(cx, |input, cx| {
                    super::acp_chat::composer::continue_markdown_list_on_enter(input, w, cx);
                });
            }
        })
        .detach();
        let model = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "Leave blank to follow global default, or enter a model ID",
                "留空跟随全局设置，或输入模型 ID",
            ))
        });
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        Self {
            name,
            prompt,
            agent: Agent::AntigravityChat,
            model,
            effort: DefaultThoughtLevel::Auto,
            fast: None,
            available_skills: Ok(Vec::new()),
            skills: None,
            tools: None,
        }
    }
}

#[derive(Clone, Copy)]
enum BotPicker {
    Skills,
    Tools,
}

impl BotPicker {
    fn label(self) -> &'static str {
        match self {
            Self::Skills => t("Skills", "技能"),
            Self::Tools => t("Workbench Tools", "工作台工具"),
        }
    }

    fn selected(self, editor: &BotEditor) -> &Option<Vec<String>> {
        match self {
            Self::Skills => &editor.skills,
            Self::Tools => &editor.tools,
        }
    }

    fn selected_mut(self, editor: &mut BotEditor) -> &mut Option<Vec<String>> {
        match self {
            Self::Skills => &mut editor.skills,
            Self::Tools => &mut editor.tools,
        }
    }

    fn options(self, editor: &BotEditor) -> Vec<(&str, &str, &str)> {
        match self {
            Self::Skills => editor
                .available_skills
                .iter()
                .flatten()
                .map(|skill| {
                    let name = skill.name.as_str();
                    let label = match name {
                        "yi-code" => t("Workbench Operations", "工作台操作"),
                        "yi-orchestration" => t("Multi-Agent Collaboration", "多智能体协作"),
                        "yi-code-review" => t("Code Review", "代码审查"),
                        "yi-advisor" => t("Second Opinion", "第二意见"),
                        "yi-committee" => t("Committee Consultation", "委员会会诊"),
                        "yi-handoff" => t("Task Handoff", "任务交接"),
                        other => other,
                    };
                    (name, label, skill.description.as_str())
                })
                .collect(),
            Self::Tools => skills::TOOL_GROUPS
                .iter()
                .map(|&(key, label)| {
                    let display = match key {
                        "workspace" => t("Workbench", "工作台"),
                        "session" => t("Session", "会话"),
                        "bot" => t("Bot", "Bot"),
                        "group" => t("Group Chat", "群聊"),
                        "schedule" => t("Schedules", "定时任务"),
                        "memory" => t("Memory", "记忆"),
                        _ => label,
                    };
                    (key, display, "")
                })
                .collect(),
        }
    }

    fn set_checked(self, editor: &mut BotEditor, key: &str, checked: bool) {
        if self.selected(editor).is_none() {
            let keys = self
                .options(editor)
                .into_iter()
                .map(|(key, _, _)| key.to_owned())
                .collect();
            *self.selected_mut(editor) = Some(keys);
        }
        let selected = self.selected_mut(editor).as_mut().unwrap();
        if !checked {
            selected.retain(|selected_key| selected_key != key);
        } else if !selected.iter().any(|selected_key| selected_key == key) {
            selected.push(key.to_owned());
        }
    }
}

impl Workspace {
    pub(super) fn begin_bot_editor(
        &mut self,
        id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bot = id.and_then(|id| self.view.library.global_bot(id));
        self.bot_editor.agent = bot.map_or_else(
            || {
                std::iter::once(self.agent)
                    .chain(Agent::ALL)
                    .find(|agent| self.settings.provider_enabled(*agent))
                    .unwrap_or(self.agent)
            },
            |bot| bot.agent,
        );
        self.bot_editor.name.update(cx, |input, cx| {
            input.set_value(bot.map_or("", |bot| bot.name.as_str()), window, cx);
        });
        self.bot_editor.prompt.update(cx, |input, cx| {
            input.set_value(bot.map_or("", |bot| bot.prompt.as_str()), window, cx);
        });
        let defaults = bot.map(|b| b.defaults.clone()).unwrap_or_default();
        self.bot_editor.effort = defaults.effort;
        self.bot_editor.fast = defaults.fast;
        self.bot_editor.available_skills = skills::list(&self.ui_state_dir);
        self.bot_editor.skills = defaults.skills;
        self.bot_editor.tools = defaults.tools;
        self.bot_editor.model.update(cx, |input, cx| {
            input.set_value(defaults.model.unwrap_or_default(), window, cx);
        });
        self.load_bot_models(cx);
        self.bot_editor.name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn save_bot(&mut self, id: Option<Uuid>, cx: &mut Context<Self>) {
        let model = self.bot_editor.model.read(cx).value();
        let fast = match self.bot_speed_support(cx) {
            Some(true) => self.bot_editor.fast,
            Some(false) => None,
            None => id
                .and_then(|id| self.view.library.global_bot(id))
                .filter(|bot| {
                    bot.agent == self.bot_editor.agent
                        && bot.defaults.model.as_deref().unwrap_or_default() == model.trim()
                })
                .and_then(|bot| bot.defaults.fast),
        };
        let bot = Bot {
            id: id.unwrap_or_else(Uuid::new_v4),
            name: self.bot_editor.name.read(cx).value().to_string(),
            agent: self.bot_editor.agent,
            prompt: self.bot_editor.prompt.read(cx).value().to_string(),
            defaults: BotDefaults {
                model: Some(model.to_string()),
                effort: self.bot_editor.effort,
                fast,
                skills: self.bot_editor.skills.clone(),
                tools: self.bot_editor.tools.clone(),
            },
        };
        if let Err(error) = self.validate_bot_change(&bot) {
            self.error = Some(error.to_string());
            cx.notify();
            return;
        }
        self.run(Command::SaveGlobalBot(bot), cx);
    }

    pub(super) fn open_or_start_bot_chat(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((latest, _, _)) = self.bot_topics(id).into_iter().next() {
            let slug = latest.slug.clone();
            self.form = None;
            self.form_backdrop = None;
            self.click(Click::Run(Command::SelectSession(slug)), window, cx);
            return;
        }
        self.start_bot_chat(id, cx);
    }

    pub(super) fn start_bot_chat(&mut self, id: Uuid, cx: &mut Context<Self>) {
        // Global Bots live in the global scratch workspace so they never pull in
        // unrelated project memory when opened while viewing a repository.
        let Some(target_workspace) = self
            .view
            .library
            .scratch_workspace()
            .map(|w| w.id.clone())
            .or_else(|| {
                self.view
                    .library
                    .workspace()
                    .filter(|_| self.view.work_dir.is_some())
                    .map(|w| w.id.clone())
            })
        else {
            self.push_notice(
                notices::NoticeLevel::Error,
                t(
                    "No available workspace directory to open a Bot chat.",
                    "没有可用的工作区目录来打开 Bot 对话。",
                ),
                cx,
            );
            return;
        };
        self.start_bot_chat_in_workspace(id, target_workspace, cx);
    }

    pub(super) fn start_bot_chat_in_workspace(
        &mut self,
        id: Uuid,
        target_workspace: String,
        cx: &mut Context<Self>,
    ) {
        if self.pending_command.is_some() || self.tx.is_none() {
            return;
        }
        let Some(bot) = self.view.library.global_bot(id).cloned() else {
            self.push_notice(
                notices::NoticeLevel::Error,
                t(
                    "Bot has been removed; please choose another.",
                    "Bot 已移除，请重新选择。",
                ),
                cx,
            );
            return;
        };
        if !self.settings.can_use_provider(bot.agent) {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!(
                    "{} is currently unavailable. Check Providers settings.",
                    "{} 当前不可用，请在供应商设置中检查。",
                    bot.agent.name()
                ),
                cx,
            );
            return;
        }
        let slug = format!("bot-{}", Uuid::new_v4().simple());
        self.form = None;
        self.form_backdrop = None;
        self.run(
            Command::RunGlobalBot(target_workspace, id, slug, SessionLaunch::Active),
            cx,
        );
    }

    pub(super) fn discard_first_prompt(&mut self, slug: &str, cx: &mut Context<Self>) {
        let result = self.chats.message_queues().and_then(|queues| {
            if let Some(first) = queues.get(slug).and_then(|queue| queue.front()) {
                queues.rollback_dispatch(slug, first.id)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!(
                    "Failed to clear the first queued message. {error:#}",
                    "无法清理首条待发消息。{error:#}"
                ),
                cx,
            );
        }
    }

    fn load_bot_models(&mut self, cx: &mut Context<Self>) {
        if self.bot_editor.agent == Agent::CodexChat
            && self
                .ui_state
                .known_models
                .get(settings::provider_config_key(self.bot_editor.agent))
                .is_none_or(|models| models.iter().all(|m| m.supports_fast.is_none()))
        {
            self.probe_codex_models(cx);
        }
    }

    fn bot_speed_support(&self, cx: &App) -> Option<bool> {
        let agent = self.bot_editor.agent;
        let models = self
            .ui_state
            .known_models
            .get(settings::provider_config_key(agent))?;
        let value = self.bot_editor.model.read(cx).value();
        let selected = value.trim();
        let model = if selected.is_empty() {
            self.settings.chat_defaults.default_model(agent)
        } else {
            Some(selected)
        };
        match model {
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

    fn bot_model_field(&self, cx: &Context<Self>) -> Div {
        let model = self.bot_editor.model.clone();
        let agent = self.bot_editor.agent;
        let choices = self
            .ui_state
            .known_models
            .get(settings::provider_config_key(agent))
            .cloned()
            .unwrap_or_default();
        let loading = agent == Agent::CodexChat && self.settings.codex_models_probing;
        let menu = Button::new("bot-choose-model")
            .h(px(ACTION_HEIGHT))
            .label(if loading {
                t("Loading…", "读取中…")
            } else {
                t("Select Model", "选择模型")
            })
            .accessibility_label(t("Select Bot model", "选择 Bot 模型"))
            .dropdown_caret(true)
            .disabled(self.is_processing() || loading)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                menu = menu.scrollable(true).max_h(px(260.));
                let current = model.read(cx).value();
                let input = model.clone();
                menu = menu.item(
                    PopupMenuItem::new(t("Follow global setting", "跟随全局设置"))
                        .checked(current.is_empty())
                        .on_click(move |_, w, cx| input.update(cx, |i, cx| i.set_value("", w, cx))),
                );
                if choices.is_empty() {
                    return menu.label(t(
                        "Connect this agent to select a model, or enter a model ID directly",
                        "连接此智能体后可选择模型，也可直接输入 ID",
                    ));
                }
                for choice in &choices {
                    let input = model.clone();
                    let value = choice.value.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.name.clone())
                            .checked(current.eq_ignore_ascii_case(&value))
                            .on_click(move |_, w, cx| {
                                input.update(cx, |i, cx| i.set_value(value.clone(), w, cx))
                            }),
                    );
                }
                menu
            });
        col()
            .gap_1p5()
            .child(hint(t("Default Model", "默认模型"), cx))
            .child(
                row()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.bot_editor.model)
                                .h(px(ACTION_HEIGHT))
                                .aria_label(t("Bot default model", "Bot 默认模型"))
                                .disabled(self.is_processing()),
                        ),
                    )
                    .child(menu),
            )
    }

    fn bot_preference<T: Copy + Eq + 'static>(
        &self,
        label: &'static str,
        current: T,
        options: impl IntoIterator<Item = (T, &'static str)>,
        set: fn(&mut BotEditor, T),
        cx: &Context<Self>,
    ) -> Div {
        let options: Vec<_> = options.into_iter().collect();
        let selected = options
            .iter()
            .find(|(value, _)| *value == current)
            .unwrap()
            .1;
        let weak = cx.weak_entity();
        let menu = Button::new(label)
            .w_full()
            .h(px(ACTION_HEIGHT))
            .dropdown_caret(true)
            .label(selected)
            .accessibility_label(format!("Bot {label} · {selected}"))
            .disabled(self.is_processing())
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for &(value, title) in &options {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(title)
                            .checked(value == current)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    set(&mut s.bot_editor, value);
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            });
        col()
            .flex_1()
            .min_w_0()
            .gap_1p5()
            .child(hint(label, cx))
            .child(menu)
    }

    fn bot_preferences(&self, cx: &Context<Self>) -> Div {
        let levels = DefaultThoughtLevel::value_variants().iter().map(|&level| {
            let label = if level == DefaultThoughtLevel::Auto {
                t("Follow Global", "跟随全局")
            } else {
                settings::thought_label(level)
            };
            (level, label)
        });
        row()
            .gap_3()
            .child(self.bot_preference(
                t("Thinking Effort", "思考程度"),
                self.bot_editor.effort,
                levels,
                |b, v| b.effort = v,
                cx,
            ))
            .when(self.bot_speed_support(cx) == Some(true), |row| {
                row.child(self.bot_preference(
                    t("Speed", "速度"),
                    self.bot_editor.fast,
                    [
                        (None, t("Agent Default", "智能体默认")),
                        (Some(false), t("Standard", "标准")),
                        (Some(true), t("Fast", "快速")),
                    ],
                    |b, v| b.fast = v,
                    cx,
                ))
            })
    }

    fn bot_picker(&self, picker: BotPicker, cx: &Context<Self>) -> Div {
        let label = picker.label();
        let summary = match picker.selected(&self.bot_editor) {
            None => t("All", "全部").to_owned(),
            Some(keys) if keys.is_empty() => t("None", "全关").to_owned(),
            Some(keys) => tf!("{} selected", "已选 {} 项", keys.len()),
        };
        let busy = self.is_processing();
        let trigger = Button::new(label)
            .w_full()
            .h(px(ACTION_HEIGHT))
            .dropdown_caret(true)
            .accessibility_label(tf!(
                "Select Bot {label}, {summary}",
                "选择 Bot {label}，{summary}"
            ))
            .label(summary)
            .when(matches!(picker, BotPicker::Tools), |button| {
                button.tooltip(t(
                    "Select workbench MCP tool groups exposed to the model",
                    "选择向模型提供的工作台 MCP 工具组",
                ))
            })
            .disabled(busy);
        let field = col().flex_1().min_w_0().gap_1p5().child(hint(label, cx));
        if busy {
            return field.child(trigger);
        }

        let weak = cx.weak_entity();
        field.child(
            Popover::new(label)
                .anchor(Anchor::BottomRight)
                .w(px(280.))
                .trigger_style(StyleRefinement::default().w_full())
                .trigger(trigger)
                .content(move |_, _, cx| {
                    weak.upgrade().map_or_else(div, |workspace| {
                        workspace.read(cx).bot_picker_panel(picker, &weak, cx)
                    })
                }),
        )
    }

    fn bot_picker_panel(&self, picker: BotPicker, weak: &WeakEntity<Self>, cx: &App) -> Div {
        let label = picker.label();
        let selected = picker.selected(&self.bot_editor);
        let options = picker.options(&self.bot_editor);
        let all = selected.is_none();
        let off = selected.as_ref().is_some_and(Vec::is_empty);
        let actions = [
            (t("Select All", "全选"), all, None),
            (t("Clear All", "全关"), off, Some(Vec::new())),
        ];
        let panel = col().gap_2().child(row().gap_2().children(actions.map(
            |(action, active, value)| {
                let weak = weak.clone();
                Button::new(action)
                    .small()
                    .label(action)
                    .accessibility_label(format!("{action} Bot {label}"))
                    .disabled(active)
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |workspace, cx| {
                            *picker.selected_mut(&mut workspace.bot_editor) = value.clone();
                            cx.notify();
                        });
                    })
            },
        )));

        if options.is_empty() {
            let message = match picker {
                BotPicker::Skills if self.bot_editor.available_skills.is_err() => {
                    t("Failed to load skills", "读取技能失败")
                }
                BotPicker::Skills => t("No skills available", "暂无可选技能"),
                BotPicker::Tools => t("No workbench tools available", "暂无可选工作台工具"),
            };
            return panel.child(hint(message, cx));
        }

        panel.child(
            scroll_edges::VerticalScroll::new(col().id("choices").gap_1().pr_2().children(
                options.into_iter().map(|(key, name, description)| {
                    let weak = weak.clone();
                    let checked = selected
                        .as_ref()
                        .is_none_or(|keys| keys.iter().any(|selected_key| selected_key == key));
                    let key = SharedString::from(key.to_owned());
                    Checkbox::new((ElementId::from("choice"), key.clone()))
                        .w_full()
                        .flex_shrink_0()
                        .py_1()
                        .label(SharedString::from(name.to_owned()))
                        .accessibility_label(format!("Bot {label} · {name}"))
                        .checked(checked)
                        .when(!description.is_empty(), |checkbox| {
                            checkbox.tooltip(description.to_owned())
                        })
                        .on_change(move |checked, _, cx| {
                            let _ = weak.update(cx, |workspace, cx| {
                                picker.set_checked(&mut workspace.bot_editor, &key, *checked);
                                cx.notify();
                            });
                        })
                }),
            ))
            .max_h(px(200.))
            .scrollbar(),
        )
    }

    pub(super) fn bot_form(&self, editing: Option<Uuid>, cx: &Context<Self>) -> Div {
        let busy = self.is_processing();
        let agents = segment_group(cx).self_start().flex_wrap().children(
            Agent::ALL.into_iter().enumerate().map(|(index, agent)| {
                let selected = self.bot_editor.agent == agent;
                bot_segment_pill(
                    ("bot-agent", index),
                    agent.name(),
                    agent_icon(agent, cx),
                    selected,
                    busy,
                    tf!("Bot Agent · {}", "Bot 智能体 · {}", agent.name()),
                    cx,
                )
                .when(!busy && !selected, |d| {
                    d.on_click(cx.listener(move |workspace, _, w, cx| {
                        workspace.bot_editor.agent = agent;
                        workspace.bot_editor.fast = None;
                        workspace
                            .bot_editor
                            .model
                            .update(cx, |i, cx| i.set_value("", w, cx));
                        workspace.load_bot_models(cx);
                        cx.notify();
                    }))
                })
            }),
        );

        col()
            .gap_2()
            .px_5()
            .py_4()
            .child(div().pr_8().child(heading(if editing.is_some() {
                t("Edit Bot", "编辑 Bot")
            } else {
                t("New Bot", "新建 Bot")
            })))
            .child(hint(
                t(
                    "Bots share dedicated memory across sessions with full access by default. Project sessions can override settings.",
                    "Bot 跨会话共享专属记忆，默认完全访问。项目会话可单独调整。",
                ),
                cx,
            ))
            .child(
                col().gap_1p5().child(hint(t("Name", "名称"), cx)).child(
                    Input::new(&self.bot_editor.name)
                        .h(px(ACTION_HEIGHT))
                        .aria_label(t("Bot name", "Bot 名称"))
                        .disabled(busy),
                ),
            )
            .child(
                col()
                    .gap_1p5()
                    .child(hint(t("Agent", "智能体"), cx))
                    .child(agents),
            )
            .child(self.bot_model_field(cx))
            .child(self.bot_preferences(cx))
            .child(
                row()
                    .gap_3()
                    .child(self.bot_picker(BotPicker::Skills, cx))
                    .child(self.bot_picker(BotPicker::Tools, cx)),
            )
            .child(
                col()
                    .gap_1p5()
                    .child(hint(
                        t("Role Prompt (System Prompt)", "角色设定（System Prompt）"),
                        cx,
                    ))
                    .child(
                        Textarea::new(&self.bot_editor.prompt)
                            .h(px(100.))
                            .aria_label(t("Bot role prompt", "Bot 角色设定"))
                            .disabled(busy),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_end()
                    .child(self.button("cancel-bot", t("Cancel", "取消"), Click::Cancel, busy, cx))
                    .child(self.action("save-bot", t("Save Bot", "保存 Bot"), Click::Save, cx)),
            )
    }
}

fn bot_segment_pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Icon,
    selected: bool,
    disabled: bool,
    aria: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    segment_pill_item(id, label, Some(icon), selected, disabled, aria, cx)
}
