use super::*;
use crate::store::{Batch, Completion, TaskState};
use gpui::assets::IconName as Asset;
use side_chat::CollaborationView;

struct TaskRow<'a> {
    session: Option<&'a Conversation>,
    model: Option<String>,
    status: &'static str,
    summary: Option<String>,
}

impl TaskRow<'_> {
    fn model_status(&self, line: Div, surfaces: &Surfaces, cx: &App) -> Div {
        task_model_status(line, self.model.as_deref(), self.status, surfaces, cx)
    }

    fn render(
        &self,
        id: impl Into<ElementId>,
        single: bool,
        expanded: bool,
        surfaces: &Surfaces,
        cx: &Context<Workspace>,
    ) -> Stateful<Div> {
        let name = self
            .session
            .map_or(t("Session removed", "会话已移除"), |s| s.name.as_str());
        let line = row()
            .min_w_0()
            .gap_2()
            .text_sm()
            .when_some(self.session, |line, s| {
                line.child(agent_icon(s.agent, cx).with_size(px(14.)))
            })
            .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
            .when(!single, |line| self.model_status(line, surfaces, cx));
        let mut view = col()
            .id(id)
            .min_w_0()
            .w_full()
            .flex_shrink_0()
            .gap_1()
            .px_1p5()
            .py_1()
            .rounded(px(7.))
            .aria_label(format!("{name} · {}", self.status))
            .child(line);
        if !expanded && let Some(text) = &self.summary {
            view = view.child(
                div()
                    .min_w_0()
                    .pl_5()
                    .text_xs()
                    .text_color(surfaces.sub)
                    .truncate()
                    .child(transcript::single_line_title(text)),
            );
        }
        if let Some(session) = self.session.filter(|s| !s.archived || s.side_chat) {
            let slug = session.slug.clone();
            let archived = session.archived;
            let action = if archived {
                t("Restore & open on right", "恢复并在右侧打开")
            } else if session.side_chat {
                t("Open collaboration on right", "在右侧打开协作")
            } else {
                t("Open session", "打开会话")
            };
            let mut tip = format!("{action} · {name}");
            if let Some(model) = &self.model {
                tip.push_str(&format!("\n{model}"));
            }
            if let Some(summary) = &self.summary
                && !expanded
            {
                tip.push_str(&format!("\n\n{summary}"));
            }
            view = view
                .role(Role::Button)
                .cursor_pointer()
                .hover(|d| d.bg(surfaces.over))
                .tooltip(move |w, cx| wrapped_tooltip(tip.clone(), w, cx))
                .on_click(cx.listener(move |s, _, w, cx| {
                    if archived {
                        s.click(Click::Run(Command::Archive(slug.clone(), false)), w, cx);
                    } else {
                        s.open_session_target(slug.clone(), w, cx);
                    }
                }));
        }
        view
    }
}

fn collaboration_header(tasks: &[TaskRow<'_>], surfaces: &Surfaces, cx: &App) -> Div {
    let header = panel_header(Asset::Network, cx.theme().ring)
        .child(label("helper-title", t("Helper sessions", "协助会话")).flex_shrink_0());
    match tasks {
        [task] => task.model_status(header.child(div().flex_1()), surfaces, cx),
        tasks => header.child(format!("× {}", tasks.len())),
    }
}

impl Chats {
    pub(in crate::ui) fn collaboration_targets(&self, source: Option<&str>) -> HashSet<&str> {
        let Ok(queues) = &self.queues else {
            return HashSet::new();
        };
        queues
            .batches()
            .iter()
            .filter(|batch| source.is_none_or(|id| id == batch.source))
            .flat_map(|batch| &batch.tasks)
            .filter(|task| task.result.is_none())
            .map(|task| task.session_id.as_str())
            .collect()
    }
}

impl Workspace {
    pub(in crate::ui) fn collaboration_identity(&self, session: &Conversation) -> String {
        let chat = self.chats.tasks.get(&session.slug);
        let bot = session
            .bot_id
            .and_then(|id| self.view.library.global_bot(id));
        let mut label = bot.map_or_else(|| session.agent.name().to_owned(), |bot| bot.name.clone());
        if let Some(model) = chat.and_then(|c| c.models.as_ref()) {
            label.push_str(" · ");
            label.push_str(model.current_name());
        } else if bot.is_some() {
            label.push_str(" · ");
            label.push_str(session.agent.name());
        }
        if let Some(turn) = chat.and_then(|c| c.active_turn.as_ref()) {
            label.push_str(" · ");
            label.push_str(&transcript::compact_elapsed_label(
                turn.started_at.elapsed(),
            ));
        }
        label
    }

    pub(super) fn collaboration_origin(
        &self,
        task: &Conversation,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let (_, _, parent) = self
            .view
            .library
            .session_workspace(task.helper_for.as_deref()?)?;
        let title = tf!("Back to origin · {}", "返回发起会话 · {}", parent.name);
        Some(
            row().px_3().py_1().min_w_0().child(
                self.button(
                    "return-to-origin",
                    short(&title, 32),
                    Click::Run(Command::SelectSession(parent.slug.clone())),
                    parent.archived || self.is_processing(),
                    cx,
                )
                .small()
                .ghost()
                .icon(Asset::ArrowLeft)
                .tooltip(title),
            ),
        )
    }

    fn collaboration_task(
        &self,
        slug: &str,
        message: Option<Uuid>,
        result: Option<&Completion>,
    ) -> TaskRow<'_> {
        let session = self.view.library.session_workspace(slug).map(|(_, _, s)| s);
        let status = if let Some(result) = result {
            match result.state {
                TaskState::Completed => t("Completed", "已完成"),
                TaskState::Failed => t("Failed", "失败"),
                TaskState::Cancelled => t("Cancelled", "已取消"),
                TaskState::Interrupted => t("Interrupted", "已中断"),
                TaskState::Running => t("Running", "运行中"),
                TaskState::Queued => t("Queued", "排队中"),
            }
        } else if self
            .chats
            .queues
            .as_ref()
            .ok()
            .and_then(|q| q.get(slug))
            .is_some_and(|q| q.iter().any(|m| Some(m.id) == message))
        {
            t("Queued", "排队中")
        } else {
            match session {
                Some(s) if s.archived => t("Archived", "已归档"),
                Some(s) => self.chats.session_status(s).label(),
                None => t("Removed", "已移除"),
            }
        };
        let model = match result {
            Some(r) => r.model.clone(),
            None => session.map(|s| self.collaboration_identity(s)),
        };
        TaskRow {
            session,
            model,
            status,
            summary: result
                .filter(|r| !r.summary.is_empty())
                .map(|r| r.summary.clone()),
        }
    }

    fn collaboration_tasks(&self, batch: &Batch) -> Vec<TaskRow<'_>> {
        batch
            .tasks
            .iter()
            .map(|task| {
                self.collaboration_task(
                    &task.session_id,
                    Some(task.message_id),
                    task.result.as_ref(),
                )
            })
            .collect()
    }

    pub(super) fn helper_card(
        &self,
        helpers: &[(&str, Option<Uuid>)],
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let tasks: Vec<_> = helpers
            .iter()
            .map(|&(slug, message)| {
                let result = message.and_then(|id| {
                    let chat = self.chats.tasks.get(slug)?;
                    chat.core
                        .replies
                        .completion(id, chat.models.as_ref().map(|m| m.current_name()))
                });
                self.collaboration_task(slug, message, result.as_ref())
            })
            .collect();
        let mut card =
            composer_panel(surfaces, cx).child(collaboration_header(&tasks, surfaces, cx));
        for (i, task) in tasks.iter().enumerate() {
            card = card.child(task.render(("helper", i), tasks.len() == 1, false, surfaces, cx));
        }
        card
    }

    pub(super) fn live_collaboration_card(
        &self,
        source: &str,
        id: Uuid,
        collapsed: bool,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let queues = self.chats.queues.as_ref().ok()?;
        let queued;
        let batch = if let Some(batch) = queues.batches().iter().find(|b| b.id == id) {
            batch
        } else {
            let message = queues
                .get(source)?
                .iter()
                .find(|m| m.id == id && m.notification)?;
            queued = Batch::from_notification(source, &message.text)?;
            &queued
        };
        let tasks = self.collaboration_tasks(batch);
        let total = tasks.len();
        let done = batch.tasks.iter().filter(|t| t.result.is_some()).count();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let slug = source.to_owned();
        let header = collaboration_header(&tasks, &surfaces, cx)
            .when(total > 1, |d| {
                d.child(hint(format!("{done} / {total}"), cx).text_xs())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .max_w(px(90.))
                            .h(px(4.))
                            .rounded_full()
                            .bg(surfaces.line)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(cx.theme().ring)
                                    .w(relative(done as f32 / total as f32)),
                            ),
                    )
                    .child(div().flex_1())
            })
            .child(
                Button::new("show-collaborations")
                    .ghost()
                    .xsmall()
                    .when(total > 1, |b| b.label(t("View collaborations", "查看协作")))
                    .tooltip(t("View collaborations", "查看协作"))
                    .icon(Asset::ArrowUpRight)
                    .accessibility_label(t("View collaborations", "查看协作"))
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.open_collaboration(CollaborationView::Current, w, cx)
                    })),
            )
            .child(
                Button::new("toggle-collaborations")
                    .ghost()
                    .size(px(26.))
                    .icon(if collapsed {
                        Asset::ChevronDown
                    } else {
                        Asset::ChevronUp
                    })
                    .accessibility_label(if collapsed {
                        t("Expand collaboration tasks", "展开协作任务")
                    } else {
                        t("Collapse collaboration tasks", "收起协作任务")
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(chat) = s.chats.tasks.get_mut(&slug) {
                            chat.transcript.toggle_card(id);
                            cx.notify();
                        }
                    })),
            );
        Some(
            composer_panel(&surfaces, cx)
                .id("live-collaborations")
                .role(Role::Group)
                .aria_label(tf!(
                    "Collaboration tasks · {done} / {total}",
                    "协作任务 · {done} / {total}"
                ))
                .flex_shrink_0()
                .child(header)
                .when(!collapsed, |d| {
                    d.when_some(batch.name.as_ref(), |d, name| {
                        let mode = if batch.closed {
                            t("Auto-summarize", "自动汇总")
                        } else {
                            t("Awaiting batch close", "等待收批")
                        };
                        d.child(
                            label("batch-name", format!("{name} · {mode}"))
                                .text_color(surfaces.sub)
                                .truncate()
                                .px_1p5()
                                .text_xs(),
                        )
                    })
                    .children(tasks.iter().enumerate().map(|(i, task)| {
                        task.render(("live", i), total == 1, false, &surfaces, cx)
                    }))
                }),
        )
    }

    pub(super) fn collaboration_result_card(
        &self,
        batch: &Batch,
        index: usize,
        chat: &Chat,
        cx: &Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let tasks = self.collaboration_tasks(batch);
        let has_archive = tasks
            .iter()
            .any(|task| task.session.is_some_and(|s| s.archived && s.side_chat));
        let expanded = chat.activity_expanded.get(&index).copied().unwrap_or(false);
        let toggle = Click::Chat(ChatAction::ToggleActivity(
            batch.source.clone(),
            chat.generation,
            index,
            !expanded,
        ));
        let count = tf!("{} returned", "{} 项已回传", tasks.len());
        let footer = row()
            .gap_2()
            .min_w_0()
            .px_1p5()
            .child(
                transcript::activity_button(("toggle-results", index))
                    .w_auto()
                    .accessibility_label(count.clone())
                    .child(
                        row()
                            .gap_2()
                            .text_sm()
                            .text_color(surfaces.soft)
                            .child(Icon::new(Asset::Inbox).with_size(px(15.)))
                            .child(count)
                            .child(transcript::activity_chevron(
                                if expanded { 1. } else { 0. },
                                cx,
                            )),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.click(toggle.clone(), w, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(surfaces.sub)
                    .children(batch.name.clone()),
            )
            .when(has_archive, |d| {
                d.child(
                    Button::new(("view-collaboration-results", index))
                        .ghost()
                        .xsmall()
                        .label(t("View archive", "查看归档"))
                        .accessibility_label(t("View collaboration archive", "查看协作归档"))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.open_collaboration(CollaborationView::Archived, w, cx);
                        })),
                )
            });
        let mut card =
            composer_panel(&surfaces, cx).child(collaboration_header(&tasks, &surfaces, cx));
        for (i, task) in tasks.iter().enumerate() {
            card =
                card.child(task.render(("result", i), tasks.len() == 1, expanded, &surfaces, cx));
        }
        card = card.child(footer);
        if expanded {
            for (i, task) in tasks.iter().enumerate() {
                let text = task.summary.as_deref().unwrap_or(task.status);
                let result = row()
                    .min_w_0()
                    .items_start()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .text_sm()
                            .when(tasks.len() > 1, |d| {
                                d.child(
                                    div().truncate().text_xs().text_color(surfaces.sub).child(
                                        task.session
                                            .map_or(t("Session removed", "会话已移除"), |s| {
                                                s.name.as_str()
                                            })
                                            .to_owned(),
                                    ),
                                )
                            })
                            .child(text.to_owned()),
                    )
                    .child(details::copy_icon_button(
                        ("copy-collaboration", i),
                        text.to_owned(),
                        t("Copy returned content", "复制回传内容"),
                    ));
                card = card.child(transcript::activity_branch(
                    result,
                    i + 1 == tasks.len(),
                    cx,
                ));
            }
        }
        card
    }
}
