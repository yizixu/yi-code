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
const PLAN_LIST_MAX_HEIGHT: f32 = 320.;
const PLAN_MARKDOWN_MAX_HEIGHT: f32 = 360.;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum PlanContent {
    Checklist(Vec<PlanEntry>),
    Markdown {
        content: String,
        path: Option<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct StoredPlan {
    pub(super) id: String,
    pub(super) explanation: Option<String>,
    pub(super) content: PlanContent,
}

#[derive(Default)]
pub(super) struct PlanState {
    pub(super) plans: Vec<StoredPlan>,
    pub(super) anchor_entry: Option<usize>,
    pub(super) revision: u64,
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
        self.completed as f32 / self.total.max(1) as f32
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

pub(super) fn steps_plan(input: &serde_json::Value) -> Option<Plan> {
    let decoded;
    let input = if let Some(text) = input.as_str() {
        decoded = serde_json::from_str::<serde_json::Value>(text).ok()?;
        &decoded
    } else {
        input
    };
    let steps = input.get("steps")?.as_array()?;
    let mut entries = Vec::with_capacity(steps.len());
    for step in steps {
        let title = step.get("title")?.as_str()?.trim();
        if title.is_empty() {
            return None;
        }
        let status = match step.get("status").and_then(serde_json::Value::as_str) {
            Some("done" | "completed") => PlanEntryStatus::Completed,
            Some("in_progress") => PlanEntryStatus::InProgress,
            _ => PlanEntryStatus::Pending,
        };
        entries.push(PlanEntry::new(title, PlanEntryPriority::Medium, status));
    }
    Some(Plan::new(entries))
}

impl PlanState {
    pub(super) fn is_visible(&self) -> bool {
        !self.dismissed && !self.plans.is_empty()
    }

    pub(super) fn clear(&mut self) {
        let next_revision = self.revision.wrapping_add(1);
        *self = Self::default();
        self.revision = next_revision;
    }

    #[cfg(test)]
    pub(super) fn restore_plans(&mut self, plans: Vec<StoredPlan>) {
        self.restore_plans_at(plans, None);
    }

    pub(super) fn restore_plans_at(&mut self, plans: Vec<StoredPlan>, anchor_entry: Option<usize>) {
        self.clear();
        if plans.is_empty() {
            return;
        }
        self.plans = plans;
        self.anchor_entry = anchor_entry;
        self.active = self.plans.len().saturating_sub(1);
        self.expanded = self.active_plan().is_some_and(|plan| !plan.is_all_done());
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn toggle(&mut self) {
        self.expanded = !self.expanded;
        self.user_toggled = true;
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn select(&mut self, index: usize) {
        if index < self.plans.len() {
            self.active = index;
            self.expanded = true;
            self.user_toggled = true;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(super) fn dismiss(&mut self) {
        self.dismissed = true;
        self.revision = self.revision.wrapping_add(1);
    }

    #[cfg(test)]
    pub(super) fn apply_plan(&mut self, plan: Plan) {
        self.apply_plan_at(plan, None);
    }

    pub(super) fn apply_plan_at(&mut self, plan: Plan, anchor_entry: Option<usize>) {
        let explanation = meta_explanation(plan.meta.as_ref());
        if plan.entries.is_empty() {
            self.remove_by_id(DEFAULT_PLAN_ID);
            return;
        }
        self.upsert(
            StoredPlan {
                id: DEFAULT_PLAN_ID.to_owned(),
                explanation,
                content: PlanContent::Checklist(plan.entries),
            },
            anchor_entry,
        );
    }

    #[cfg(test)]
    pub(super) fn apply_plan_update(&mut self, update: PlanUpdate) {
        self.apply_plan_update_at(update, None);
    }

    pub(super) fn apply_plan_update_at(&mut self, update: PlanUpdate, anchor_entry: Option<usize>) {
        let outer_explanation = meta_explanation(update.meta.as_ref());
        match update.plan {
            PlanUpdateContent::Items(items) => {
                let id = items.plan_id.0.to_string();
                if items.entries.is_empty() {
                    self.remove_by_id(&id);
                    return;
                }
                let explanation = meta_explanation(items.meta.as_ref()).or(outer_explanation);
                self.upsert(
                    StoredPlan {
                        id,
                        explanation,
                        content: PlanContent::Checklist(items.entries),
                    },
                    anchor_entry,
                );
            }
            PlanUpdateContent::Markdown(md) => {
                let id = md.plan_id.0.to_string();
                if md.content.trim().is_empty() {
                    self.remove_by_id(&id);
                    return;
                }
                let explanation = meta_explanation(md.meta.as_ref()).or(outer_explanation);
                self.upsert(
                    StoredPlan {
                        id,
                        explanation,
                        content: PlanContent::Markdown {
                            content: md.content,
                            path: md.path,
                        },
                    },
                    anchor_entry,
                );
            }
            _ => {}
        }
    }

    pub(super) fn apply_plan_removed(&mut self, removed: PlanRemoved) {
        self.remove_by_id(removed.plan_id.0.as_ref());
    }

    fn upsert(&mut self, next: StoredPlan, anchor_entry: Option<usize>) {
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
        if let Some(anchor) = anchor_entry {
            self.anchor_entry = Some(anchor);
        }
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
        self.revision = self.revision.wrapping_add(1);
    }

    fn remove_by_id(&mut self, id: &str) {
        let Some(index) = self.plans.iter().position(|plan| plan.id == id) else {
            return;
        };
        self.plans.remove(index);
        if self.plans.is_empty() {
            self.active = 0;
            self.anchor_entry = None;
            self.expanded = false;
            self.user_toggled = false;
            self.dismissed = false;
        } else if self.active >= self.plans.len() {
            self.active = self.plans.len() - 1;
        }
        self.revision = self.revision.wrapping_add(1);
    }

    fn active_plan(&self) -> Option<&StoredPlan> {
        self.plans.get(self.active).or_else(|| self.plans.first())
    }
}

pub(super) fn should_render_plan_card(chat: &Chat) -> bool {
    chat.plan.is_visible()
        && (!chat.phase.is_opening()
            || matches!(chat.phase, Phase::LoadingConfig | Phase::Saving)
            || chat.showing_cache)
}

impl Workspace {
    pub(super) fn plan_card(
        &self,
        chat: &Chat,
        slug: &str,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !should_render_plan_card(chat) {
            return None;
        }
        let active_plan = chat.plan.active_plan()?;
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let expanded = chat.plan.expanded;
        let slug = slug.to_owned();

        let checklist_stats = match &active_plan.content {
            PlanContent::Checklist(entries) => Some(ChecklistStats::from_entries(entries)),
            PlanContent::Markdown { .. } => None,
        };
        let all_done = checklist_stats.is_some_and(ChecklistStats::all_done);
        let accent = if all_done {
            surfaces.positive
        } else {
            theme.ring
        };
        let icon = if all_done {
            IconName::CircleCheck
        } else {
            IconName::ClipboardList
        };
        let summary = if expanded {
            active_plan.explanation.clone()
        } else {
            Some(active_plan.collapsed_summary())
        };

        let badge = match (&active_plan.content, checklist_stats) {
            (PlanContent::Checklist(_), Some(stats)) => {
                let pill_text = format!("{} / {}", stats.completed, stats.total);
                let progress = SharedString::from(format!("任务进度 · {pill_text}"));
                row()
                    .id(SharedString::from(format!("plan-count-{slug}")))
                    .role(Role::Label)
                    .aria_value(progress.clone())
                    .aria_label(progress)
                    .flex_shrink_0()
                    .gap_2()
                    .text_xs()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(if all_done { accent } else { surfaces.sub })
                    .child(
                        div()
                            .relative()
                            .w(px(60.))
                            .h(px(4.))
                            .rounded_full()
                            .bg(surfaces.line)
                            .child(
                                div()
                                    .relative()
                                    .h_full()
                                    .rounded_full()
                                    .bg(accent)
                                    .when(all_done, |bar| {
                                        bar.child(effects::progress_sheen(
                                            SharedString::from(format!("plan-sheen-done-{slug}")),
                                            gpui::white(),
                                            true,
                                        ))
                                    })
                                    .when(
                                        stats.in_progress > 0 && !all_done && stats.completed > 0,
                                        |bar| {
                                            bar.child(effects::progress_sheen(
                                                SharedString::from(format!(
                                                    "plan-sheen-live-{slug}"
                                                )),
                                                gpui::white().opacity(0.9),
                                                false,
                                            ))
                                        },
                                    )
                                    .with_spring(
                                        SharedString::from(format!("plan-progress-{slug}")),
                                        SpringAnimation::new(SpringConfig::new(240.0, 28.0, 1.0))
                                            .to(stats.progress_ratio())
                                            .with_epsilon(0.002),
                                        |bar, ratio| bar.w(relative(ratio.clamp(0., 1.))),
                                    ),
                            )
                            .when(
                                stats.in_progress > 0 && !all_done && stats.completed == 0,
                                |track| {
                                    track.child(effects::progress_sheen(
                                        SharedString::from(format!("plan-sheen-track-{slug}")),
                                        accent.opacity(0.7),
                                        false,
                                    ))
                                },
                            ),
                    )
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
                    .id(SharedString::from(format!("plan-doc-badge-{slug}")))
                    .max_w(px(140.))
                    .min_w_0()
                    .text_xs()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(surfaces.sub)
                    .truncate()
                    .child(label_text)
                    .tooltip(move |w, cx| Tooltip::new(full_tip.clone()).build(w, cx))
            }
            _ => div().id(SharedString::from(format!("plan-empty-{slug}"))),
        };

        let toggle_slug = slug.clone();
        let chevron_slug = slug.clone();
        let dismiss_slug = slug.clone();

        let header = panel_header(icon, accent)
            .child(
                row()
                    .id(SharedString::from(format!("plan-toggle-area-{slug}")))
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .h(px(26.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.click(
                            Click::Chat(ChatAction::TogglePlan(toggle_slug.clone())),
                            w,
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(theme.foreground)
                            .child("任务计划"),
                    )
                    .child(badge)
                    .when_some(summary, |d, text| {
                        let tip = text.clone();
                        d.child(
                            label(SharedString::from(format!("plan-summary-{slug}")), text)
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_weight(FontWeight::NORMAL)
                                .text_color(surfaces.sub)
                                .truncate()
                                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx)),
                        )
                    }),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("plan-chevron-{slug}")))
                            .ghost()
                            .icon(if expanded {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px(26.))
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
                        Button::new(SharedString::from(format!("plan-dismiss-{slug}")))
                            .ghost()
                            .icon(IconName::X)
                            .size(px(26.))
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
                        .id(SharedString::from(format!("plan-tab-{slug}-{index}")))
                        .max_w(px(160.))
                        .px_2()
                        .py_1()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(if is_active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .bg(if is_active {
                            surfaces.tint
                        } else {
                            surfaces.over
                        })
                        .text_color(if is_active {
                            theme.foreground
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
                    .id(SharedString::from(format!("plan-entries-{slug}")))
                    .children(entries.iter().enumerate().map(|(index, entry)| {
                        let is_completed = entry.status == PlanEntryStatus::Completed;
                        let is_in_progress = entry.status == PlanEntryStatus::InProgress;
                        let is_high = entry.priority == PlanEntryPriority::High && !is_completed;
                        let (status, icon, color) = match entry.status {
                            PlanEntryStatus::Completed => {
                                ("已完成", IconName::CircleCheck, surfaces.positive)
                            }
                            PlanEntryStatus::InProgress => {
                                ("进行中", IconName::CircleDot, theme.ring)
                            }
                            _ => ("待处理", IconName::Circle, surfaces.mut_fg),
                        };
                        let accessible =
                            SharedString::from(format!("{status} · {}", entry.content));

                        let text_el = div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .line_height(px(20.))
                            .when(is_completed, |d| d.text_color(surfaces.mut_fg))
                            .when(is_in_progress, |d| {
                                d.text_color(theme.foreground)
                                    .font_weight(FontWeight::MEDIUM)
                            })
                            .when(!is_completed && !is_in_progress, |d| {
                                d.text_color(surfaces.soft)
                            })
                            .child(entry.content.clone());

                        row()
                            .id(SharedString::from(format!("plan-entry-{slug}-{index}")))
                            .role(Role::Label)
                            .aria_value(accessible.clone())
                            .aria_label(accessible)
                            .w_full()
                            .items_start()
                            .gap_2()
                            .px_1p5()
                            .py_1p5()
                            .rounded(px(8.))
                            .when(is_in_progress, |d| d.bg(surfaces.tint))
                            .child(
                                row()
                                    .h(px(20.))
                                    .flex_shrink_0()
                                    .child(Icon::new(icon).with_size(px(16.)).text_color(color)),
                            )
                            .child(text_el)
                            .when(is_high, |d| {
                                d.child(
                                    row()
                                        .h(px(20.))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(surfaces.warning)
                                        .child("高优先级"),
                                )
                            })
                    }));
                col()
                    .w_full()
                    .child(scroll_edges::VerticalScroll::new(list).max_h(px(PLAN_LIST_MAX_HEIGHT)))
            }
            PlanContent::Markdown { content, path } => {
                let md_id =
                    SharedString::from(format!("plan-markdown-{slug}-{}", chat.plan.active));
                let md_view = render_plan_markdown(md_id, content.clone(), &surfaces, cx);
                col()
                    .w_full()
                    .gap_1p5()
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
                                        .id(SharedString::from(format!("plan-md-path-{slug}")))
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
                                .id(SharedString::from(format!("plan-md-scroll-{slug}")))
                                .px_1()
                                .py_0p5()
                                .child(md_view),
                        )
                        .max_h(px(PLAN_MARKDOWN_MAX_HEIGHT)),
                    )
            }
        });

        Some(
            composer_panel(&surfaces, cx)
                .id(SharedString::from(format!("task-plan-card-{slug}")))
                .role(Role::Group)
                .aria_label("任务计划")
                .flex_shrink_0()
                .child(header)
                .when_some(plan_switcher, |d, switcher| d.child(switcher))
                .when_some(body, |d, body| d.child(body)),
        )
    }
}

fn render_plan_markdown(
    id: impl Into<ElementId>,
    text: String,
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    div()
        .w_full()
        .min_w_0()
        .text_xs()
        .line_height(rems(1.5))
        .text_color(surfaces.soft)
        .child(crate::ui::appearance::markdown_accent(
            TextView::markdown(id, super::transcript::delimit_bare_urls(&text).into_owned())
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
                        .table(StyleRefinement::default().bg(surfaces.over))
                        .table_head(crate::ui::appearance::markdown_table_head_style(cx)),
                )
                .scrollable(false)
                .selectable(true)
                .code_block_actions(|block, _, _| {
                    Clipboard::new("copy-plan-code").value(block.code()).small()
                }),
            cx,
        ))
}

#[cfg(test)]
mod tests {
    use super::{
        Chat, Phase, Plan, PlanContent, PlanEntry, PlanEntryPriority, PlanEntryStatus, PlanRemoved,
        PlanState, PlanUpdate, PlanUpdateContent, SessionUpdate, should_render_plan_card,
    };
    use agent_client_protocol::v1::schema::{
        ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
    };
    use serde_json::json;

    fn entry(text: &str, status: PlanEntryStatus) -> PlanEntry {
        PlanEntry::new(text, PlanEntryPriority::Medium, status)
    }

    #[test]
    fn update_steps_tracks_the_checklist_across_partial_calls_and_replay() {
        let mut chat = Chat::default();
        let input = json!({"steps": [
            {"title":"构建引擎", "status":"done"},
            {"title":"接入侧栏", "status":"in_progress"},
            {"title":"验收", "status":"pending"}
        ]});
        chat.update(SessionUpdate::ToolCall(
            ToolCall::new("first", "Run update_steps")
                .status(ToolCallStatus::InProgress)
                .raw_input(input),
        ));
        let complete = ToolCallUpdate::new(
            "first",
            ToolCallUpdateFields::new()
                .title("更新成功")
                .status(ToolCallStatus::Completed),
        );
        chat.update(SessionUpdate::ToolCallUpdate(complete.clone()));
        let plan = chat.plan.active_plan().unwrap();
        assert_eq!(
            plan.content,
            PlanContent::Checklist(vec![
                entry("构建引擎", PlanEntryStatus::Completed),
                entry("接入侧栏", PlanEntryStatus::InProgress),
                entry("验收", PlanEntryStatus::Pending),
            ])
        );
        assert!(chat.plan.expanded);
        assert_eq!(plan.collapsed_summary(), "接入侧栏");
        chat.plan.dismiss();
        chat.update(SessionUpdate::ToolCallUpdate(complete.clone()));
        assert!(!chat.plan.is_visible());

        chat.update(SessionUpdate::ToolCall(
            ToolCall::new("last", "更新步骤")
                .name("update_steps")
                .status(ToolCallStatus::Completed)
                .raw_input(json!(r#"{"steps":[{"title":"验收","status":"done"}]}"#)),
        ));
        chat.update(SessionUpdate::ToolCallUpdate(complete));
        assert_eq!(chat.plan.plans.len(), 1);
        assert!(chat.plan.is_visible());
        assert!(!chat.plan.expanded);
        assert_eq!(
            chat.plan.active_plan().unwrap().collapsed_summary(),
            "全部 1 项任务已完成"
        );
        chat.update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            "last",
            ToolCallUpdateFields::new().raw_input(json!({"steps":[]})),
        )));
        assert!(!chat.plan.is_visible());
    }

    #[test]
    fn invalid_or_failed_step_calls_do_not_replace_a_native_plan() {
        let mut chat = Chat::default();
        chat.update(SessionUpdate::Plan(Plan::new(vec![entry(
            "已有任务",
            PlanEntryStatus::InProgress,
        )])));
        for call in [
            ToolCall::new("other", "Run update_steps")
                .name("other")
                .status(ToolCallStatus::Completed)
                .raw_input(json!({"steps":[]})),
            ToolCall::new("failed", "Run update_steps")
                .status(ToolCallStatus::Failed)
                .raw_input(json!({"steps":[]})),
            ToolCall::new("partial", "Run update_steps")
                .status(ToolCallStatus::Completed)
                .raw_input(json!({"steps":[{"status":"done"}]})),
        ] {
            chat.update(SessionUpdate::ToolCall(call));
            assert_eq!(
                chat.plan.active_plan().unwrap().collapsed_summary(),
                "已有任务"
            );
        }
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

    #[test]
    fn plan_card_stays_hidden_while_connecting_history_replays() {
        let mut chat = Chat {
            phase: Phase::Connecting,
            ..Chat::default()
        };
        chat.update(SessionUpdate::Plan(Plan::new(vec![entry(
            "历史任务 1",
            PlanEntryStatus::InProgress,
        )])));
        assert!(chat.plan.is_visible());
        assert!(chat.plan.expanded);
        assert!(!should_render_plan_card(&chat));

        chat.update(SessionUpdate::Plan(Plan::new(vec![entry(
            "历史任务 1",
            PlanEntryStatus::Completed,
        )])));
        assert!(!chat.plan.expanded);
        assert!(!should_render_plan_card(&chat));

        chat.phase = Phase::LoadingConfig;
        assert!(should_render_plan_card(&chat));

        chat.phase = Phase::Idle;
        assert!(should_render_plan_card(&chat));
        assert!(!chat.plan.expanded);
    }

    #[test]
    fn inline_plan_row_anchors_to_its_turn_moves_on_update_and_removes_on_dismiss() {
        use crate::ui::acp_chat::{Entry, RoleInChat};

        let mut chat = Chat {
            phase: Phase::Idle,
            ..Chat::default()
        };

        // Turn 1: user prompt + plan + agent reply
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "第一轮".into(),
            None,
        ));
        chat.update(SessionUpdate::Plan(Plan::new(vec![
            entry("步骤一", PlanEntryStatus::InProgress),
            entry("步骤二", PlanEntryStatus::Pending),
        ])));
        chat.sync_transcript();
        assert_eq!(chat.plan.anchor_entry, Some(1));
        assert_eq!(chat.transcript.plan_row_index(), Some(1));
        assert_eq!(chat.transcript.list.item_count(), 2);

        // Agent reply in Turn 1 appends after the inline plan card
        chat.entries.push(Entry::Message(
            RoleInChat::Agent,
            None,
            "第一轮回复".into(),
            None,
        ));
        chat.sync_transcript();
        assert_eq!(chat.transcript.plan_row_index(), Some(1));
        assert_eq!(chat.transcript.list.item_count(), 3);

        // Turn 2 without plan updates: new messages append below, so Turn 1's plan scrolls up with Turn 1
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "第二轮".into(),
            None,
        ));
        chat.entries.push(Entry::Message(
            RoleInChat::Agent,
            None,
            "第二轮回复".into(),
            None,
        ));
        chat.sync_transcript();
        assert_eq!(chat.transcript.plan_row_index(), Some(1));
        assert_eq!(chat.transcript.list.item_count(), 5);

        // Turn 3 updates the plan: the single inline plan row moves down to Turn 3
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            "第三轮".into(),
            None,
        ));
        chat.update(SessionUpdate::Plan(Plan::new(vec![
            entry("步骤一", PlanEntryStatus::Completed),
            entry("步骤二", PlanEntryStatus::Completed),
        ])));
        chat.sync_transcript();
        assert_eq!(chat.plan.anchor_entry, Some(5));
        assert_eq!(chat.transcript.plan_row_index(), Some(5));
        assert_eq!(chat.transcript.list.item_count(), 6);

        // Toggle expand/collapse bumps revision and keeps row count stable
        let rev_before = chat.plan.revision;
        chat.plan.toggle();
        chat.sync_transcript();
        assert!(chat.plan.revision > rev_before);
        assert_eq!(chat.transcript.plan_row_index(), Some(5));
        assert_eq!(chat.transcript.list.item_count(), 6);

        // Dismiss removes the inline plan row cleanly
        chat.plan.dismiss();
        chat.sync_transcript();
        assert_eq!(chat.transcript.plan_row_index(), None);
        assert_eq!(chat.transcript.list.item_count(), 5);
    }
}
