use super::acp_chat::segment_group;
use super::*;
use crate::store::Bot;
use gpui::assets::IconName as Asset;

pub(super) struct BotEditor {
    name: Entity<InputState>,
    prompt: Entity<TextareaState>,
    agent: Agent,
}

impl BotEditor {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("例如：变更审查"));
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("例如：检查当前改动，按严重程度列出问题和缺失的测试。")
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
        workspace_id: &str,
        id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bot = self
            .view
            .library
            .project_workspace(workspace_id)
            .and_then(|workspace| id.and_then(|id| workspace.bot(id)));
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

    pub(super) fn save_bot(&mut self, workspace: String, id: Option<Uuid>, cx: &mut Context<Self>) {
        let bot = Bot {
            id: id.unwrap_or_else(Uuid::new_v4),
            name: self.bot_editor.name.read(cx).value().to_string(),
            agent: self.bot_editor.agent,
            prompt: self.bot_editor.prompt.read(cx).value().to_string(),
        };
        self.run(Command::SaveBot(workspace, bot), cx);
    }

    pub(super) fn run_bot(&mut self, workspace: String, id: Uuid, cx: &mut Context<Self>) {
        if self.pending_command.is_some() || self.tx.is_none() {
            return;
        }
        let Some(bot) = self
            .view
            .library
            .workspace()
            .filter(|current| current.id == workspace && self.view.work_dir.is_some())
            .and_then(|current| current.bot(id))
        else {
            self.error = Some("工作区或 Bot 已变化，请重新选择。".into());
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
        if let Err(error) = self.chats.queue_first_prompt(&slug, bot.prompt.clone()) {
            self.error = Some(format!("无法保存 Bot 的待发指令。{error:#}"));
            cx.notify();
            return;
        }
        self.run(Command::RunBot(workspace, id, slug.clone(), true), cx);
        if self.pending_command.is_none() {
            self.discard_first_prompt(&slug);
        }
    }

    pub(super) fn discard_first_prompt(&mut self, slug: &str) {
        if let Err(error) = self.chats.delete_session_data(&[slug]) {
            self.error = Some(match self.error.take() {
                Some(previous) => format!("{previous}\n无法清理 Bot 的待发指令。{error:#}"),
                None => format!("无法清理 Bot 的待发指令。{error:#}"),
            });
        }
    }

    pub(super) fn bot_list(&self, id: &str, cx: &Context<Self>) -> Div {
        let bots = self
            .view
            .library
            .project_workspace(id)
            .map_or(&[][..], |w| &w.bots);
        let busy = self.is_processing();
        let has_directory = self.view.work_dir.is_some();
        col()
            .gap_3()
            .p_4()
            .rounded_lg()
            .bg(Surfaces::new(cx).card)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .gap_2()
                    .child(heading("工作区 Bot").flex_1())
                    .child(
                        self.button("close-bots", "返回会话", Click::Cancel, busy, cx)
                            .small()
                            .ghost(),
                    )
                    .child(
                        self.button(
                            "new-bot",
                            "新建 Bot",
                            Click::Form(Form::BotEditor(id.to_owned(), None)),
                            busy,
                            cx,
                        )
                        .small()
                        .primary()
                        .icon(Asset::Plus),
                    ),
            )
            .when(bots.is_empty(), |d| {
                d.child(hint("保存常用任务，一键在当前工作区运行。", cx).py_2())
            })
            .children(bots.iter().map(|bot| {
                let provider_available = self.settings.can_use_provider(bot.agent);
                let run_tip = if !provider_available {
                    "供应商当前不可用"
                } else if !has_directory {
                    "工作区目录不可用"
                } else {
                    "在新会话中运行"
                };
                row()
                    .gap_2()
                    .min_w_0()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(agent_icon(bot.agent, cx).small())
                    .child(
                        col()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(bot.name.clone()),
                            )
                            .child(hint(bot.agent.name(), cx)),
                    )
                    .child(
                        self.toolbar_button(
                            SharedString::from(format!("run-bot-{}", bot.id)),
                            format!("运行 Bot · {}", bot.name),
                            Asset::Play,
                            Click::RunBot(id.to_owned(), bot.id),
                            cx,
                        )
                        .label("运行")
                        .tooltip(run_tip)
                        .small()
                        .disabled(
                            busy || self.tx.is_none() || !provider_available || !has_directory,
                        ),
                    )
                    .child(
                        self.toolbar_button(
                            SharedString::from(format!("edit-bot-{}", bot.id)),
                            format!("编辑 Bot · {}", bot.name),
                            Asset::Pencil,
                            Click::Form(Form::BotEditor(id.to_owned(), Some(bot.id))),
                            cx,
                        )
                        .small(),
                    )
                    .child(
                        self.toolbar_button(
                            SharedString::from(format!("delete-bot-{}", bot.id)),
                            format!("删除 Bot · {}", bot.name),
                            Asset::Trash,
                            Click::Form(Form::DeleteBot(id.to_owned(), bot.id)),
                            cx,
                        )
                        .small(),
                    )
            }))
    }

    pub(super) fn bot_form(&self, editing: bool, cx: &Context<Self>) -> Div {
        let busy = self.is_processing();
        let agents =
            segment_group(cx)
                .self_start()
                .children(Agent::ALL.into_iter().enumerate().map(|(index, agent)| {
                    Button::new(("bot-agent", index))
                        .ghost()
                        .small()
                        .icon(agent_icon(agent, cx))
                        .label(agent.name())
                        .accessibility_label(format!("Bot 智能体 · {}", agent.name()))
                        .selected(self.bot_editor.agent == agent)
                        .disabled(busy)
                        .on_click(cx.listener(move |workspace, _, _, cx| {
                            workspace.bot_editor.agent = agent;
                            cx.notify();
                        }))
                }));
        col()
            .gap_4()
            .p_5()
            .rounded_lg()
            .bg(Surfaces::new(cx).card)
            .border_1()
            .border_color(cx.theme().border)
            .child(heading(if editing { "编辑 Bot" } else { "新建 Bot" }))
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
                col().gap_1p5().child(hint("任务指令", cx)).child(
                    Textarea::new(&self.bot_editor.prompt)
                        .h(px(136.))
                        .aria_label("Bot 任务指令")
                        .disabled(busy),
                ),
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
