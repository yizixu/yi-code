use super::*;
use agent_client_protocol::v1::schema::{
    Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus, PlanRemoved, PlanUpdate, PlanUpdateContent,
};
use gpui::{
    StyleRefinement,
    assets::IconName,
    component::{
        clipboard::Clipboard,
        text::{TextView, TextViewStyle},
    },
};
use std::path::PathBuf;

const DEFAULT_PLAN_ID: &str = "__default__";
const PLAN_LIST_MAX_HEIGHT: f32 = 210.;
const PLAN_MARKDOWN_MAX_HEIGHT: f32 = 220.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PlanContent {
    Checklist(Vec<PlanEntry>),
    Markdown {
        content: String,
        path: Option<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StoredPlan {
    pub(super) id: String,
    pub(super) explanation: Option<String>,
    pub(super) content: PlanContent,
}

#[derive(Default)]
pub(super) struct PlanState {
    plans: Vec<StoredPlan>,
    active: usize,
    expanded: bool,
    user_toggled: bool,
    dismissed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChecklistStats {
    total: usize,
    completed: usize,
    in_progress: usize,
}

impl ChecklistStats {
    fn from_entries(entries: &[PlanEntry]) -> Self {
        let mut completed = 0usize;
        let mut in_progress = 0usize;
        for entry in entries {
            match entry.status {
                PlanEntryStatus::Completed => completed += 1,
                PlanEntryStatus::InProgress => in_progress += 1,
                _ => {}
            }
        }
        Self {
            total: entries.len(),
            completed,
            in_progress,
        }
    }

    fn all_done(self) -> bool {
        self.total > 0 && self.completed == self.total
    }

    fn progress_ratio(self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        let exact = (self.completed as f32 / self.total as f32).clamp(0.0, 1.0);
        if self.completed == 0 && self.in_progress > 0 {
            0.06
        } else {
            exact
        }
    }
}

impl StoredPlan {
    fn is_all_done(&self) -> bool {
        match &self.content {
            PlanContent::Checklist(entries) => ChecklistStats::from_entries(entries).all_done(),
            PlanContent::Markdown { .. } => false,
        }
    }

    fn tab_label(&self, index: usize) -> String {
        match &self.content {
            PlanContent::Checklist(_) => {
                if self.id == DEFAULT_PLAN_ID {
                    "任务清单".into()
                } else {
                    self.id.clone()
                }
            }
            PlanContent::Markdown { content, path } => markdown_title(content, path.as_deref())
                .unwrap_or_else(|| {
                    if self.id.is_empty() || self.id == DEFAULT_PLAN_ID {
                        format!("计划文档 {}", index + 1)
                    } else {
                        self.id.clone()
                    }
                }),
        }
    }

    fn collapsed_summary(&self) -> String {
        match &self.content {
            PlanContent::Checklist(entries) => {
                if let Some(active) = entries
                    .iter()
                    .find(|entry| entry.status == PlanEntryStatus::InProgress)
                {
                    return active.content.clone();
                }
                let stats = ChecklistStats::from_entries(entries);
                if stats.all_done() {
                    return format!("全部 {} 项任务已完成", stats.total);
                }
                if let Some(next) = entries
                    .iter()
                    .find(|entry| entry.status != PlanEntryStatus::Completed)
                {
                    return next.content.clone();
                }
                "任务计划".into()
            }
            PlanContent::Markdown { content, path } => {
                markdown_title(content, path.as_deref()).unwrap_or_else(|| "查看执行计划".into())
            }
        }
    }
}

fn markdown_title(content: &str, path: Option<&std::path::Path>) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('#') {
            let heading = rest.trim_start_matches('#').trim();
            if !heading.is_empty() {
                return Some(heading.to_owned());
            }
        }
    }
    path.and_then(|p| p.file_name())
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

fn meta_explanation(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<String> {
    meta.and_then(|m| m.get("explanation"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl PlanState {
    pub(super) fn is_visible(&self) -> bool {
        !self.dismissed && !self.plans.is_empty()
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn toggle(&mut self) {
        self.expanded = !self.expanded;
        self.user_toggled = true;
    }

    pub(super) fn select(&mut self, index: usize) {
        if index < self.plans.len() {
            self.active = index;
            self.expanded = true;
            self.user_toggled = true;
        }
    }

    pub(super) fn dismiss(&mut self) {
        self.dismissed = true;
    }

    pub(super) fn apply_plan(&mut self, plan: Plan) {
        let explanation = meta_explanation(plan.meta.as_ref());
        if plan.entries.is_empty() {
            self.remove_by_id(DEFAULT_PLAN_ID);
            return;
        }
        self.upsert(StoredPlan {
            id: DEFAULT_PLAN_ID.to_owned(),
            explanation,
            content: PlanContent::Checklist(plan.entries),
        });
    }

    pub(super) fn apply_plan_update(&mut self, update: PlanUpdate) {
        let outer_explanation = meta_explanation(update.meta.as_ref());
        match update.plan {
            PlanUpdateContent::Items(items) => {
                let id = items.plan_id.0.to_string();
                if items.entries.is_empty() {
                    self.remove_by_id(&id);
                    return;
                }
                let explanation = meta_explanation(items.meta.as_ref()).or(outer_explanation);
                self.upsert(StoredPlan {
                    id,
                    explanation,
                    content: PlanContent::Checklist(items.entries),
                });
            }
            PlanUpdateContent::Markdown(md) => {
                let id = md.plan_id.0.to_string();
                if md.content.trim().is_empty() {
                    self.remove_by_id(&id);
                    return;
                }
                let explanation = meta_explanation(md.meta.as_ref()).or(outer_explanation);
                self.upsert(StoredPlan {
                    id,
                    explanation,
                    content: PlanContent::Markdown {
                        content: md.content,
                        path: md.path,
                    },
                });
            }
            _ => {}
        }
    }

    pub(super) fn apply_plan_removed(&mut self, removed: PlanRemoved) {
        self.remove_by_id(removed.plan_id.0.as_ref());
    }

    fn upsert(&mut self, next: StoredPlan) {
        let next_all_done = next.is_all_done();
        let existing_pos = self.plans.iter().position(|plan| plan.id == next.id);
        let (was_new, was_all_done) = match existing_pos {
            Some(index) => {
                let prev_done = self.plans[index].is_all_done();
                self.plans[index] = next;
                self.active = index;
                (false, prev_done)
            }
            None => {
                self.plans.push(next);
                self.active = self.plans.len() - 1;
                (true, false)
            }
        };
        self.dismissed = false;
        if next_all_done && !was_all_done {
            self.expanded = false;
            self.user_toggled = false;
        } else if !next_all_done {
            if was_new || was_all_done {
                self.expanded = true;
                self.user_toggled = false;
            } else if !self.user_toggled {
                self.expanded = true;
            }
        }
    }

    fn remove_by_id(&mut self, id: &str) {
        let Some(index) = self.plans.iter().position(|plan| plan.id == id) else {
            return;
        };
        self.plans.remove(index);
        if self.plans.is_empty() {
            self.active = 0;
            self.expanded = false;
            self.user_toggled = false;
            self.dismissed = false;
        } else if self.active >= self.plans.len() {
            self.active = self.plans.len() - 1;
        }
    }

    fn active_plan(&self) -> Option<&StoredPlan> {
        self.plans.get(self.active).or_else(|| self.plans.first())
    }
}

impl Workspace {
    pub(super) fn plan_card(
        &self,
        chat: &Chat,
        task: &Conversation,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !chat.plan.is_visible() {
            return None;
        }
        let active_plan = chat.plan.active_plan()?;
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let expanded = chat.plan.expanded;
        let slug = task.slug.clone();

        let checklist_stats = match &active_plan.content {
            PlanContent::Checklist(entries) => Some(ChecklistStats::from_entries(entries)),
            PlanContent::Markdown { .. } => None,
        };
        let all_done = checklist_stats.is_some_and(ChecklistStats::all_done);
        let has_in_progress = checklist_stats.is_some_and(|s| s.in_progress > 0);

        let summary_text = active_plan.collapsed_summary();
        let summary_tip = summary_text.clone();

        let status_icon = if all_done {
            row()
                .size(px(20.))
                .rounded(px(7.))
                .flex_shrink_0()
                .justify_center()
                .bg(surfaces.positive.opacity(0.14))
                .child(
                    Icon::new(IconName::CircleCheck)
                        .with_size(px(12.))
                        .text_color(surfaces.positive),
                )
        } else {
            row()
                .size(px(20.))
                .rounded(px(7.))
                .flex_shrink_0()
                .justify_center()
                .bg(theme.primary.opacity(0.12))
                .child(
                    Icon::new(IconName::ClipboardList)
                        .with_size(px(12.))
                        .text_color(theme.primary),
                )
        };

        let badge = match (&active_plan.content, checklist_stats) {
            (PlanContent::Checklist(_), Some(stats)) => {
                let (bg, fg) = if all_done {
                    (surfaces.positive.opacity(0.14), surfaces.positive)
                } else if has_in_progress {
                    (theme.primary.opacity(0.12), theme.primary)
                } else {
                    (surfaces.over, theme.muted_foreground)
                };
                let pill_text = format!("{} / {}", stats.completed, stats.total);
                div()
                    .id(SharedString::from(format!("plan-count-{}", task.slug)))
                    .flex_shrink_0()
                    .px_2()
                    .py(px(1.5))
                    .rounded_full()
                    .bg(bg)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .child(pill_text)
                    .tooltip(move |w, cx| {
                        let msg = if stats.all_done() {
                            format!("已完成全部 {} 项任务", stats.total)
                        } else if stats.in_progress > 0 {
                            format!(
                                "已完成 {} / {} 项，{} 项进行中",
                                stats.completed, stats.total, stats.in_progress
                            )
                        } else {
                            format!("已完成 {} / {} 项", stats.completed, stats.total)
                        };
                        Tooltip::new(msg).build(w, cx)
                    })
            }
            (PlanContent::Markdown { path, .. }, _) => {
                let label_text = path
                    .as_deref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.is_empty())
                    .unwrap_or("计划文档")
                    .to_owned();
                let full_tip = path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "执行计划文档".into());
                div()
                    .id(SharedString::from(format!("plan-doc-badge-{}", task.slug)))
                    .flex_shrink_0()
                    .max_w(px(140.))
                    .px_2()
                    .py(px(1.5))
                    .rounded_full()
                    .bg(theme.primary.opacity(0.12))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.primary)
                    .truncate()
                    .child(label_text)
                    .tooltip(move |w, cx| Tooltip::new(full_tip.clone()).build(w, cx))
            }
            _ => div().id(SharedString::from(format!("plan-empty-{}", task.slug))),
        };

        let toggle_slug = slug.clone();
        let chevron_slug = slug.clone();
        let dismiss_slug = slug.clone();

        let header = row()
            .w_full()
            .gap_1p5()
            .items_center()
            .child(
                row()
                    .id(SharedString::from(format!(
                        "plan-toggle-area-{}",
                        task.slug
                    )))
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .py(px(1.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.click(
                            Click::Chat(ChatAction::TogglePlan(toggle_slug.clone())),
                            w,
                            cx,
                        );
                    }))
                    .child(status_icon)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("任务计划"),
                    )
                    .when(!expanded, |d| {
                        let summary_color = if all_done {
                            surfaces.positive
                        } else if has_in_progress {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        };
                        d.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("·"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("plan-summary-{}", task.slug)))
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(summary_color)
                                .truncate()
                                .child(summary_text)
                                .tooltip(move |w, cx| {
                                    Tooltip::new(summary_tip.clone()).build(w, cx)
                                }),
                        )
                    })
                    .when(expanded, |d| {
                        d.when_some(active_plan.explanation.as_ref(), |d, explanation| {
                            let tip = explanation.clone();
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("·"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "plan-explanation-{}",
                                        task.slug
                                    )))
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(explanation.clone())
                                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx)),
                            )
                        })
                    }),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .child(badge)
                    .child(
                        Button::new(SharedString::from(format!("plan-chevron-{}", task.slug)))
                            .ghost()
                            .icon(if expanded {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px(22.))
                            .rounded_md()
                            .accessibility_label(if expanded {
                                "收起任务计划"
                            } else {
                                "展开任务计划"
                            })
                            .tooltip(if expanded {
                                "收起任务计划"
                            } else {
                                "展开任务计划"
                            })
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(
                                    Click::Chat(ChatAction::TogglePlan(chevron_slug.clone())),
                                    w,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("plan-dismiss-{}", task.slug)))
                            .ghost()
                            .icon(IconName::X)
                            .size(px(22.))
                            .rounded_md()
                            .accessibility_label("隐藏任务卡片")
                            .tooltip("隐藏任务卡片（下次更新时自动重新显示）")
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(
                                    Click::Chat(ChatAction::DismissPlan(dismiss_slug.clone())),
                                    w,
                                    cx,
                                );
                            })),
                    ),
            );

        let progress_bar = checklist_stats.map(|stats| {
            let ratio = stats.progress_ratio();
            let fill_color = if all_done {
                surfaces.positive
            } else if stats.completed == 0 && stats.in_progress > 0 {
                theme.primary.opacity(0.75)
            } else {
                theme.primary
            };
            div()
                .w_full()
                .h(px(3.))
                .rounded_full()
                .bg(surfaces.over)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(fill_color)
                        .w(relative(ratio)),
                )
        });

        let plan_switcher = (expanded && chat.plan.plans.len() > 1).then(|| {
            row()
                .w_full()
                .gap_1()
                .flex_wrap()
                .children(chat.plan.plans.iter().enumerate().map(|(index, plan)| {
                    let is_active = index == chat.plan.active;
                    let tab_label = plan.tab_label(index);
                    let tip = tab_label.clone();
                    let select_slug = slug.clone();
                    div()
                        .id(SharedString::from(format!(
                            "plan-tab-{}-{index}",
                            task.slug
                        )))
                        .max_w(px(160.))
                        .px_2()
                        .py(px(2.))
                        .rounded_full()
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(if is_active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .bg(if is_active {
                            theme.primary.opacity(0.14)
                        } else {
                            surfaces.over
                        })
                        .text_color(if is_active {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        })
                        .hover(|s| s.bg(surfaces.over).text_color(theme.foreground))
                        .truncate()
                        .child(tab_label)
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(
                                Click::Chat(ChatAction::SelectPlan(select_slug.clone(), index)),
                                w,
                                cx,
                            );
                        }))
                }))
        });

        let body = expanded.then(|| match &active_plan.content {
            PlanContent::Checklist(entries) => {
                let list = col()
                    .id(SharedString::from(format!("plan-entries-{}", task.slug)))
                    .gap_0p5()
                    .children(entries.iter().enumerate().map(|(index, entry)| {
                        let is_completed = entry.status == PlanEntryStatus::Completed;
                        let is_in_progress = entry.status == PlanEntryStatus::InProgress;
                        let is_high = entry.priority == PlanEntryPriority::High && !is_completed;

                        let icon = div()
                            .h(px(18.))
                            .w(px(14.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .child(if is_completed {
                                Icon::new(IconName::CircleCheck)
                                    .with_size(px(13.))
                                    .text_color(surfaces.positive)
                                    .into_any_element()
                            } else if is_in_progress {
                                Icon::new(IconName::LoaderCircle)
                                    .with_size(px(13.))
                                    .text_color(theme.primary)
                                    .into_any_element()
                            } else {
                                div()
                                    .size(px(11.))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(theme.muted_foreground.opacity(0.45))
                                    .into_any_element()
                            });

                        let text_el = div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .line_height(px(18.))
                            .when(is_completed, |d| {
                                d.text_color(theme.muted_foreground).line_through()
                            })
                            .when(is_in_progress, |d| {
                                d.text_color(theme.foreground)
                                    .font_weight(FontWeight::MEDIUM)
                            })
                            .when(!is_completed && !is_in_progress, |d| {
                                d.text_color(surfaces.soft)
                            })
                            .child(entry.content.clone());

                        row()
                            .id(SharedString::from(format!(
                                "plan-entry-{}-{index}",
                                task.slug
                            )))
                            .w_full()
                            .items_start()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded(px(9.))
                            .when(is_in_progress, |d| d.bg(theme.primary.opacity(0.08)))
                            .child(icon)
                            .child(text_el)
                            .when(is_high, |d| {
                                d.child(
                                    div()
                                        .h(px(18.))
                                        .flex()
                                        .items_center()
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .h(px(16.))
                                                .px_1p5()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .rounded_full()
                                                .bg(theme.primary.opacity(0.14))
                                                .text_size(px(10.))
                                                .line_height(px(10.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.primary)
                                                .child("高"),
                                        ),
                                )
                            })
                    }));
                col()
                    .w_full()
                    .gap_1p5()
                    .child(div().w_full().h(px(1.)).bg(surfaces.line))
                    .child(scroll_edges::VerticalScroll::new(list).max_h(px(PLAN_LIST_MAX_HEIGHT)))
            }
            PlanContent::Markdown { content, path } => {
                let md_id =
                    SharedString::from(format!("plan-markdown-{}-{}", task.slug, chat.plan.active));
                let md_view = render_plan_markdown(md_id, content.clone(), &surfaces);
                col()
                    .w_full()
                    .gap_1p5()
                    .child(div().w_full().h(px(1.)).bg(surfaces.line))
                    .when_some(path.as_ref(), |d, path| {
                        let path_text = path.display().to_string();
                        let tip = path_text.clone();
                        d.child(
                            row()
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .px_1()
                                .child(
                                    Icon::new(IconName::FileText)
                                        .with_size(px(12.))
                                        .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "plan-md-path-{}",
                                            task.slug
                                        )))
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(path_text)
                                        .tooltip(move |w, cx| {
                                            Tooltip::new(tip.clone()).build(w, cx)
                                        }),
                                ),
                        )
                    })
                    .child(
                        scroll_edges::VerticalScroll::new(
                            div()
                                .id(SharedString::from(format!("plan-md-scroll-{}", task.slug)))
                                .px_1()
                                .py_0p5()
                                .child(md_view),
                        )
                        .max_h(px(PLAN_MARKDOWN_MAX_HEIGHT)),
                    )
            }
        });

        Some(
            col()
                .id(SharedString::from(format!("task-plan-card-{}", task.slug)))
                .role(Role::Group)
                .aria_label("任务计划")
                .flex_shrink_0()
                .bg(surfaces.card)
                .border_1()
                .border_color(if all_done {
                    surfaces.positive.opacity(0.32)
                } else {
                    surfaces.accent_edge
                })
                .rounded(px(18.))
                .px_3p5()
                .py_2p5()
                .gap_1p5()
                .child(header)
                .when_some(progress_bar, |d, bar| d.child(bar))
                .when_some(plan_switcher, |d, switcher| d.child(switcher))
                .when_some(body, |d, body| d.child(body)),
        )
    }
}

fn render_plan_markdown(id: impl Into<ElementId>, text: String, surfaces: &Surfaces) -> Div {
    div()
        .w_full()
        .min_w_0()
        .text_xs()
        .line_height(rems(1.5))
        .text_color(surfaces.soft)
        .child(
            TextView::markdown(id, text)
                .markdown_extensions(crate::ui::math::extensions())
                .style(
                    TextViewStyle::default()
                        .paragraph_gap(rems(0.45))
                        .code_block(
                            StyleRefinement::default()
                                .pl_2p5()
                                .pr_8()
                                .py_2()
                                .rounded(px(8.))
                                .bg(surfaces.over)
                                .border_1()
                                .border_color(surfaces.line)
                                .text_xs()
                                .line_height(rems(1.45)),
                        )
                        .table(StyleRefinement::default().bg(surfaces.over)),
                )
                .scrollable(false)
                .selectable(true)
                .code_block_actions(|block, _, _| {
                    Clipboard::new("copy-plan-code").value(block.code()).small()
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus, PlanRemoved, PlanState, PlanUpdate,
        PlanUpdateContent,
    };

    fn entry(text: &str, status: PlanEntryStatus) -> PlanEntry {
        PlanEntry::new(text, PlanEntryPriority::Medium, status)
    }

    #[test]
    fn checklist_lifecycle_auto_expands_and_auto_collapses_on_completion() {
        let mut state = PlanState::default();
        assert!(!state.is_visible());

        // Initial plan expands automatically
        state.apply_plan(Plan::new(vec![
            entry("检查协议", PlanEntryStatus::InProgress),
            entry("实现卡片", PlanEntryStatus::Pending),
        ]));
        assert!(state.is_visible());
        assert!(state.expanded);
        assert_eq!(state.active_plan().unwrap().collapsed_summary(), "检查协议");

        // User collapses manually; intermediate updates keep collapsed preference
        state.toggle();
        assert!(!state.expanded);
        state.apply_plan(Plan::new(vec![
            entry("检查协议", PlanEntryStatus::Completed),
            entry("实现卡片", PlanEntryStatus::InProgress),
        ]));
        assert!(!state.expanded);
        assert_eq!(state.active_plan().unwrap().collapsed_summary(), "实现卡片");

        // Dismiss hides card, next plan update resurfaces it
        state.dismiss();
        assert!(!state.is_visible());
        state.apply_plan(Plan::new(vec![
            entry("检查协议", PlanEntryStatus::Completed),
            entry("实现卡片", PlanEntryStatus::Completed),
        ]));
        assert!(state.is_visible());
        assert!(!state.expanded);
        assert_eq!(
            state.active_plan().unwrap().collapsed_summary(),
            "全部 2 项任务已完成"
        );

        // New incomplete plan re-expands automatically
        state.apply_plan(Plan::new(vec![entry(
            "下一轮任务",
            PlanEntryStatus::Pending,
        )]));
        assert!(state.expanded);
    }

    #[test]
    fn empty_plan_and_plan_removed_clean_up_state() {
        let mut state = PlanState::default();
        state.apply_plan(Plan::new(vec![entry("A", PlanEntryStatus::Pending)]));
        assert!(state.is_visible());
        state.apply_plan(Plan::new(vec![]));
        assert!(!state.is_visible());

        state.apply_plan_update(PlanUpdate::new(PlanUpdateContent::markdown(
            "plan-md",
            "# 重构方案\n\n1. 第一步",
        )));
        assert!(state.is_visible());
        assert_eq!(state.active_plan().unwrap().collapsed_summary(), "重构方案");

        state.apply_plan_removed(PlanRemoved::new("plan-md"));
        assert!(!state.is_visible());
    }
}
