use super::acp_chat::segment_group;
use super::*;
use crate::{
    memory::{MemoryScope, MemoryStore},
    store::Bot,
};
use gpui::assets::IconName as Asset;

pub(super) struct BotEditor {
    name: Entity<InputState>,
    prompt: Entity<TextareaState>,
    agent: Agent,
}

impl BotEditor {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder("例如：秘书、翻译官、架构顾问"));
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("例如：你是我的私人工作秘书，擅长整理周报、追踪待办和润色邮件。回答精炼直接，重要事项先给结论。")
        });
        Self {
            name,
            prompt,
            agent: Agent::AntigravityChat,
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
        self.bot_editor.name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn save_bot(&mut self, id: Option<Uuid>, cx: &mut Context<Self>) {
        let bot = Bot {
            id: id.unwrap_or_else(Uuid::new_v4),
            name: self.bot_editor.name.read(cx).value().to_string(),
            agent: self.bot_editor.agent,
            prompt: self.bot_editor.prompt.read(cx).value().to_string(),
        };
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
            self.error = Some("没有可用的工作区目录来打开 Bot 对话。".into());
            cx.notify();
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
            self.error = Some("Bot 已移除，请重新选择。".into());
            cx.notify();
            return;
        };
        if !self.settings.can_use_provider(bot.agent) {
            self.error = Some(format!(
                "{} 当前不可用，请在供应商设置中检查。",
                bot.agent.name()
            ));
            cx.notify();
            return;
        }
        let slug = format!("bot-{}", Uuid::new_v4().simple());
        self.form = None;
        self.run(Command::RunGlobalBot(target_workspace, id, slug, true), cx);
    }

    pub(super) fn discard_first_prompt(&mut self, slug: &str) {
        if let Err(error) = self.chats.delete_session_data(&[slug]) {
            self.error = Some(match self.error.take() {
                Some(previous) => format!("{previous}\n无法清理 Bot 的待发指令。{error:#}"),
                None => format!("无法清理 Bot 的待发指令。{error:#}"),
            });
        }
    }

    pub(super) fn bot_list(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let memory_store = MemoryStore::new(&self.ui_state_dir);
        let global_mem_count = memory_store.count(&MemoryScope::Global);
        let active_project = self.view.library.project().filter(|p| !p.scratch);
        let active_project_mem = active_project.map(|project| {
            let key = project.memory_key();
            let count = memory_store.count(&MemoryScope::Project(key.clone()));
            (key, project.name(), count)
        });
        let busy = self.is_processing();
        let has_directory = self.view.work_dir.is_some();
        let bots = &self.view.library.global_bots;

        col()
            .gap_3()
            .p_4()
            .rounded(px(16.))
            .bg(surfaces.card)
            .border_1()
            .border_color(theme.border)
            .child(
                row()
                    .gap_2()
                    .items_center()
                    .child(heading("Bot 与记忆").flex_1())
                    .child(
                        self.button(
                            "new-bot",
                            "新建 Bot",
                            Click::Form(Form::BotEditor(None)),
                            busy,
                            cx,
                        )
                        .small()
                        .primary()
                        .icon(Asset::Plus),
                    )
                    .child(
                        self.button("close-bots", "返回会话", Click::Cancel, busy, cx)
                            .small()
                            .ghost(),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        row()
                            .id("open-global-memory-card")
                            .flex_1()
                            .min_w(px(200.))
                            .px_3()
                            .py_2()
                            .gap_2p5()
                            .items_center()
                            .rounded(px(12.))
                            .bg(surfaces.over.opacity(0.45))
                            .border_1()
                            .border_color(surfaces.line)
                            .cursor_pointer()
                            .hover(|s| s.border_color(theme.ring).bg(surfaces.over.opacity(0.75)))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.click(
                                    Click::Form(Form::Memory {
                                        scope: MemoryScope::Global,
                                        return_to: Some(Box::new(Form::Bots)),
                                    }),
                                    w,
                                    cx,
                                );
                            }))
                            .child(
                                row()
                                    .size(px(28.))
                                    .rounded(px(8.))
                                    .flex_shrink_0()
                                    .justify_center()
                                    .bg(theme.primary.opacity(0.12))
                                    .child(
                                        Icon::new(Asset::Globe)
                                            .with_size(px(14.))
                                            .text_color(theme.primary),
                                    ),
                            )
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.foreground)
                                            .child("全局记忆"),
                                    )
                                    .child(hint(format!("跨项目共享 · {global_mem_count} 条"), cx)),
                            )
                            .child(
                                Icon::new(Asset::ChevronRight)
                                    .with_size(px(14.))
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .when_some(active_project_mem, |d, (proj_key, proj_name, proj_count)| {
                        let tip = format!("打开项目「{proj_name}」的共享记忆（所有工作树共用）");
                        d.child(
                            row()
                                .id("open-project-memory-card")
                                .flex_1()
                                .min_w(px(200.))
                                .px_3()
                                .py_2()
                                .gap_2p5()
                                .items_center()
                                .rounded(px(12.))
                                .bg(surfaces.over.opacity(0.45))
                                .border_1()
                                .border_color(surfaces.line)
                                .cursor_pointer()
                                .hover(|s| {
                                    s.border_color(theme.ring).bg(surfaces.over.opacity(0.75))
                                })
                                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(
                                        Click::Form(Form::Memory {
                                            scope: MemoryScope::Project(proj_key.clone()),
                                            return_to: Some(Box::new(Form::Bots)),
                                        }),
                                        w,
                                        cx,
                                    );
                                }))
                                .child(
                                    row()
                                        .size(px(28.))
                                        .rounded(px(8.))
                                        .flex_shrink_0()
                                        .justify_center()
                                        .bg(theme.primary.opacity(0.12))
                                        .child(
                                            Icon::new(Asset::Folder)
                                                .with_size(px(14.))
                                                .text_color(theme.primary),
                                        ),
                                )
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child({
                                            let name_tip = format!("项目记忆 · {proj_name}");
                                            div()
                                                .id("bot-list-proj-mem-title")
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.foreground)
                                                .truncate()
                                                .tooltip(move |w, cx| {
                                                    Tooltip::new(name_tip.clone()).build(w, cx)
                                                })
                                                .child(format!("项目记忆 · {proj_name}"))
                                        })
                                        .child(hint(
                                            format!("本项目全部工作树共享 · {proj_count} 条"),
                                            cx,
                                        )),
                                )
                                .child(
                                    Icon::new(Asset::ChevronRight)
                                        .with_size(px(14.))
                                        .text_color(theme.muted_foreground),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(theme.muted_foreground)
                    .child("所有 Bot 均为全局角色。在「对话」中运行时仅加载全局记忆与该 Bot 记忆；在项目中运行时自动附加当前项目记忆，不会混入其他项目。"),
            )
            .when(bots.is_empty(), |d| {
                d.child(
                    hint(
                        "还没有 Bot。新建一个跨工作区可用的全局角色（如「秘书」「代码审查」「发版助手」）。",
                        cx,
                    )
                    .py_3(),
                )
            })
            .children(bots.iter().map(|bot| {
                let provider_available = self.settings.can_use_provider(bot.agent);
                let mem_count = memory_store.count(&MemoryScope::Bot(bot.id));
                let can_run = provider_available
                    && (has_directory || self.view.library.scratch_workspace().is_some());
                let chat_tip = if !provider_available {
                    "供应商当前不可用"
                } else if !can_run {
                    "没有可用的工作区目录"
                } else {
                    "进入与该 Bot 的对话"
                };
                row()
                    .gap_2()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .rounded(px(12.))
                    .bg(surfaces.over.opacity(0.35))
                    .border_1()
                    .border_color(surfaces.line)
                    .child(agent_icon(bot.agent, cx).small())
                    .child(
                        col()
                            .min_w_0()
                            .flex_1()
                            .gap_0p5()
                            .child({
                                let tip = bot.name.clone();
                                div()
                                    .id(SharedString::from(format!("bot-name-{}", bot.id)))
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                    .child(bot.name.clone())
                            })
                            .child(hint(
                                format!("{} · 专属记忆 {mem_count} 条", bot.agent.name()),
                                cx,
                            )),
                    )
                    .child(
                        self.toolbar_button(
                            SharedString::from(format!("memory-bot-{}", bot.id)),
                            format!("专属记忆 ({mem_count})"),
                            Asset::Brain,
                            Click::Form(Form::Memory {
                                scope: MemoryScope::Bot(bot.id),
                                return_to: Some(Box::new(Form::Bots)),
                            }),
                            cx,
                        )
                        .label(if mem_count > 0 {
                            format!("记忆 {mem_count}")
                        } else {
                            "记忆".into()
                        })
                        .small(),
                    )
                    .child(
                        self.toolbar_button(
                            SharedString::from(format!("chat-bot-{}", bot.id)),
                            format!("与 {} 对话", bot.name),
                            Asset::MessageSquare,
                            Click::OpenBot(bot.id),
                            cx,
                        )
                        .label("对话")
                        .tooltip(chat_tip)
                        .small()
                        .disabled(busy || self.tx.is_none() || !can_run),
                    )
                    .child(
                        self.toolbar_button(
                            SharedString::from(format!("edit-bot-{}", bot.id)),
                            format!("编辑人设 · {}", bot.name),
                            Asset::Pencil,
                            Click::Form(Form::BotEditor(Some(bot.id))),
                            cx,
                        )
                        .small(),
                    )
                    .child(
                        self.toolbar_button(
                            SharedString::from(format!("delete-bot-{}", bot.id)),
                            format!("删除 Bot · {}", bot.name),
                            Asset::Trash,
                            Click::Form(Form::DeleteBot(bot.id)),
                            cx,
                        )
                        .small(),
                    )
            }))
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
                    format!("Bot 智能体 · {}", agent.name()),
                    cx,
                )
                .when(!busy && !selected, |d| {
                    d.on_click(cx.listener(move |workspace, _, _, cx| {
                        workspace.bot_editor.agent = agent;
                        cx.notify();
                    }))
                })
            }),
        );

        col()
            .gap_4()
            .p_5()
            .rounded(px(16.))
            .bg(Surfaces::new(cx).card)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .child(heading(if editing.is_some() {
                        "编辑 Bot"
                    } else {
                        "新建 Bot"
                    }))
                    .when_some(editing, |d, bot_id| {
                        d.child(
                            self.button(
                                "editor-open-memory",
                                "管理记忆",
                                Click::Form(Form::Memory {
                                    scope: MemoryScope::Bot(bot_id),
                                    return_to: Some(Box::new(Form::BotEditor(Some(bot_id)))),
                                }),
                                busy,
                                cx,
                            )
                            .small()
                            .ghost()
                            .icon(Asset::Brain),
                        )
                    }),
            )
            .child(hint(
                "全局 Bot 是常驻的 AI 助手角色，拥有独立人设、专属对话记忆与全局记忆，不会混入项目记忆。",
                cx,
            ))
            .child(
                col().gap_1p5().child(hint("名称", cx)).child(
                    Input::new(&self.bot_editor.name)
                        .h(px(ACTION_HEIGHT))
                        .aria_label("Bot 名称")
                        .disabled(busy),
                ),
            )
            .child(col().gap_1p5().child(hint("智能体", cx)).child(agents))
            .child(
                col()
                    .gap_1p5()
                    .child(hint("角色设定（System Prompt）", cx))
                    .child(
                        Textarea::new(&self.bot_editor.prompt)
                            .h(px(136.))
                            .aria_label("Bot 角色设定")
                            .disabled(busy),
                    )
                    .child(hint(
                        "作为系统角色设定在对话底层自动注入，点开 Bot 时不会作为用户消息自动发出。",
                        cx,
                    )),
            )
            .child(
                row()
                    .gap_2()
                    .justify_end()
                    .child(
                        self.button("cancel-bot", "取消", Click::Cancel, busy, cx)
                            .ghost(),
                    )
                    .child(self.action("save-bot", "保存 Bot", Click::Save, cx)),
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
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(aria)
        .h(px(26.))
        .px_3()
        .rounded_full()
        .border_1()
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(rems(0.78125))
        .when(selected, |d| {
            d.bg(cx.theme().ring.opacity(0.15))
                .border_color(cx.theme().ring.opacity(0.19))
                .text_color(cx.theme().foreground)
                .font_weight(FontWeight::SEMIBOLD)
        })
        .when(!selected, |d| {
            d.border_color(transparent_black())
                .text_color(cx.theme().muted_foreground)
                .when(!disabled, |d| {
                    d.cursor_pointer()
                        .hover(|s| {
                            s.bg(cx.theme().secondary_hover)
                                .text_color(cx.theme().foreground)
                        })
                        .active(|s| s.bg(cx.theme().button_active))
                })
        })
        .when(disabled, |d| d.opacity(0.55))
        .child(icon.xsmall())
        .child(label.into())
}
