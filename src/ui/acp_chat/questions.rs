use super::*;
use crate::question::{AnswerValue, FieldKind, OtherOption, QuestionField};
use gpui::{
    base::{Tab as BaseTab, Tabs as BaseTabs},
    component::{checkbox::Checkbox, radio::Radio},
};

pub(super) struct QuestionCard {
    pub(super) token: Uuid,
    question: Arc<Question>,
    fields: Vec<FieldState>,
    active: usize,
    scroll: ScrollHandle,
}

#[derive(Default)]
struct FieldState {
    selected: Vec<usize>,
    input: Option<Entity<InputState>>,
    error: Option<String>,
}

impl QuestionCard {
    pub(super) fn new(
        token: Uuid,
        question: Arc<Question>,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let fields = question
            .fields
            .iter()
            .map(|field| {
                let mut state = FieldState::default();
                let input = match &field.kind {
                    FieldKind::Choice {
                        options,
                        other,
                        default,
                        ..
                    } => {
                        state.selected = options
                            .iter()
                            .enumerate()
                            .filter(|(_, option)| default.contains(&option.value))
                            .map(|(index, _)| index)
                            .collect();
                        if let Some(other) = other {
                            if state.selected.is_empty() && !other.default.is_empty() {
                                state.selected.push(options.len());
                            }
                            Some((other.default.clone(), other.secret, Some("输入自定义答案…")))
                        } else {
                            None
                        }
                    }
                    FieldKind::Text {
                        secret, default, ..
                    } => Some((default.clone(), *secret, None)),
                    FieldKind::Integer { default, .. } => Some((
                        default.map(|value| value.to_string()).unwrap_or_default(),
                        false,
                        None,
                    )),
                    FieldKind::Number { default, .. } => Some((
                        default.map(|value| value.to_string()).unwrap_or_default(),
                        false,
                        None,
                    )),
                    FieldKind::Toggle { default } => {
                        state.selected = default
                            .map(|value| usize::from(!value))
                            .into_iter()
                            .collect();
                        None
                    }
                };
                state.input = input.map(|(default, secret, placeholder)| {
                    let entity = cx.new(|cx| {
                        let mut input =
                            InputState::new(w, cx).default_value(default).masked(secret);
                        if let Some(placeholder) = placeholder {
                            input = input.placeholder(placeholder);
                        }
                        input
                    });
                    cx.subscribe_in(&entity, w, |_, _, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            cx.notify();
                        }
                    })
                    .detach();
                    entity
                });
                state
            })
            .collect();
        Self {
            token,
            question,
            fields,
            active: 0,
            scroll: ScrollHandle::new(),
        }
    }

    pub(super) fn set_active(&mut self, index: usize, cx: &mut Context<Workspace>) {
        if let Some(clamped) = clamp_active_index(index, self.question.fields.len())
            && self.active != clamped
        {
            self.active = clamped;
            self.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    pub(super) fn select(
        &mut self,
        index: usize,
        option: usize,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let field = &self.question.fields[index];
        let state = &mut self.fields[index];
        state.error = None;
        if matches!(field.kind, FieldKind::Choice { multiple: true, .. }) {
            if let Some(index) = state
                .selected
                .iter()
                .position(|selected| *selected == option)
            {
                state.selected.remove(index);
            } else {
                state.selected.push(option);
            }
        } else {
            state.selected.clear();
            state.selected.push(option);
        }
        if matches!(&field.kind, FieldKind::Choice { options, other: Some(_), .. } if option == options.len())
            && state.selected.contains(&option)
            && let Some(input) = &state.input
        {
            input.focus_handle(cx).focus(w, cx);
            self.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    pub(super) fn answer(&mut self, cx: &mut Context<Workspace>) -> Option<Answer> {
        let mut content = Vec::new();
        let mut first_error = None;
        for (index, (field, state)) in self
            .question
            .fields
            .iter()
            .zip(&mut self.fields)
            .enumerate()
        {
            state.error = match state.answer(field, cx) {
                Ok(_) if !state.is_answered(field, cx) => {
                    first_error.get_or_insert(index);
                    Some(state.missing_answer_error(field).to_owned())
                }
                Ok(values) => {
                    content.extend(values);
                    None
                }
                Err(error) => {
                    first_error.get_or_insert(index);
                    Some(error)
                }
            };
        }
        if let Some(index) = first_error {
            self.active = index;
            self.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
            return None;
        }
        Some(Answer::Submit(content))
    }
}

fn clamp_active_index(index: usize, count: usize) -> Option<usize> {
    (count > 0).then(|| index.min(count - 1))
}

fn can_submit_question(answered_count: usize, total: usize) -> bool {
    answered_count == total
}

fn tab_label_fallback(label: &str, index: usize) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        format!("问题 {}", index + 1)
    } else {
        trimmed.to_owned()
    }
}

impl FieldState {
    fn is_answered(&self, field: &QuestionField, cx: &App) -> bool {
        let input = || {
            self.input
                .as_ref()
                .expect("question input")
                .read(cx)
                .value()
        };
        match &field.kind {
            FieldKind::Choice {
                options,
                multiple: true,
                other,
                ..
            } => {
                let other_index = options.len();
                let has_standard = self.selected.iter().any(|&index| index < other_index);
                let has_other = other.is_some()
                    && self.selected.contains(&other_index)
                    && !input().trim().is_empty();
                has_standard || has_other
            }
            FieldKind::Choice { options, other, .. } => match self.selected.first().copied() {
                Some(index) if index == options.len() && other.is_some() => {
                    !input().trim().is_empty()
                }
                Some(_) => true,
                None => false,
            },
            FieldKind::Text { note, .. } => {
                let value = input();
                !value.is_empty() && (!*note || !value.trim().is_empty())
            }
            FieldKind::Integer { .. } | FieldKind::Number { .. } => !input().trim().is_empty(),
            FieldKind::Toggle { .. } => !self.selected.is_empty(),
        }
    }

    fn missing_answer_error(&self, field: &QuestionField) -> &'static str {
        if self.input.is_some() && !matches!(field.kind, FieldKind::Choice { .. }) {
            "请输入答案"
        } else {
            "请选择答案"
        }
    }

    fn answer(
        &self,
        field: &QuestionField,
        cx: &App,
    ) -> Result<Vec<(String, AnswerValue)>, String> {
        let input = || {
            self.input
                .as_ref()
                .expect("question input")
                .read(cx)
                .value()
        };
        let build_other_answer = |other: &OtherOption| -> Result<(String, AnswerValue), String> {
            let value = input();
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err("请输入其他答案".into());
            }
            let count = trimmed.chars().count() as u64;
            check_range(
                count,
                other.min.map(u64::from),
                other.max.map(u64::from),
                "字符数",
            )?;
            Ok(match &other.field_id {
                Some(field_id) => (field_id.clone(), AnswerValue::Text(trimmed.to_owned())),
                None => (field.id.clone(), AnswerValue::Note(trimmed.to_owned())),
            })
        };
        let entries = match &field.kind {
            FieldKind::Choice {
                options,
                multiple: true,
                other,
                min,
                max,
                ..
            } => {
                let other_index = options.len();
                let other_selected = other.is_some() && self.selected.contains(&other_index);
                let selected_values: Vec<String> = options
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| self.selected.contains(index))
                    .map(|(_, option)| option.value.clone())
                    .collect();
                let other_entry = if let (true, Some(other)) = (other_selected, other) {
                    Some(build_other_answer(other)?)
                } else {
                    None
                };
                let count = (selected_values.len() + usize::from(other_entry.is_some())) as u64;
                if count == 0 && !field.required {
                    return Ok(Vec::new());
                }
                if let Some(min) = min.filter(|&min| count < min) {
                    return Err(format!("请至少选择 {min} 项"));
                }
                if let Some(max) = max.filter(|&max| count > max) {
                    return Err(format!("最多可选择 {max} 项"));
                }
                let mut entries = Vec::new();
                if !selected_values.is_empty() {
                    entries.push((field.id.clone(), AnswerValue::Many(selected_values)));
                }
                if let Some(entry) = other_entry {
                    entries.push(entry);
                }
                entries
            }
            FieldKind::Choice { options, other, .. } => match self.selected.first().copied() {
                Some(index) if index == options.len() => {
                    if let Some(other) = other {
                        vec![build_other_answer(other)?]
                    } else {
                        Vec::new()
                    }
                }
                Some(index) => vec![(
                    field.id.clone(),
                    AnswerValue::Text(options[index].value.clone()),
                )],
                None => Vec::new(),
            },
            FieldKind::Text { min, max, note, .. } => {
                let value = input();
                if value.is_empty() || (*note && value.trim().is_empty()) {
                    Vec::new()
                } else {
                    let count = value.chars().count() as u64;
                    check_range(count, min.map(u64::from), max.map(u64::from), "字符数")?;
                    let answer = if *note {
                        AnswerValue::Note(value.trim().into())
                    } else {
                        AnswerValue::Text(value.to_string())
                    };
                    vec![(field.id.clone(), answer)]
                }
            }
            FieldKind::Integer { min, max, .. } => {
                let value = input();
                if value.trim().is_empty() {
                    Vec::new()
                } else {
                    let integer = value
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| "请输入有效的整数")?;
                    check_range(integer, *min, *max, "数值")?;
                    vec![(field.id.clone(), AnswerValue::Integer(integer))]
                }
            }
            FieldKind::Number { min, max, .. } => {
                let value = input();
                if value.trim().is_empty() {
                    Vec::new()
                } else {
                    let number = value
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .ok_or("请输入有效的数字")?;
                    check_range(number, *min, *max, "数值")?;
                    vec![(field.id.clone(), AnswerValue::Number(number))]
                }
            }
            FieldKind::Toggle { .. } => self
                .selected
                .first()
                .map(|value| (field.id.clone(), AnswerValue::Bool(*value == 0)))
                .into_iter()
                .collect(),
        };
        if entries.is_empty() && field.required {
            return Err(self.missing_answer_error(field).into());
        }
        Ok(entries)
    }
}

fn check_range<T: PartialOrd + std::fmt::Display>(
    value: T,
    min: Option<T>,
    max: Option<T>,
    label: &str,
) -> Result<(), String> {
    if let Some(min) = min.filter(|min| &value < min) {
        return Err(format!("{label}不能小于 {min}"));
    }
    if let Some(max) = max.filter(|max| &value > max) {
        return Err(format!("{label}不能大于 {max}"));
    }
    Ok(())
}

impl Workspace {
    pub(super) fn question_card(
        &self,
        card: &QuestionCard,
        chat: &Chat,
        task: &Conversation,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let answer = |skip| {
            Click::Chat(ChatAction::SubmitAnswer(
                task.slug.clone(),
                chat.generation,
                card.token,
                skip,
            ))
        };
        let select_tab = |index| {
            Click::Chat(ChatAction::SelectQuestionTab(
                task.slug.clone(),
                chat.generation,
                card.token,
                index,
            ))
        };
        let title = if card.question.source.is_empty() {
            "智能体提问".to_owned()
        } else {
            format!("提问 · {}", card.question.source)
        };
        let total = card.question.fields.len();
        let active = clamp_active_index(card.active, total).unwrap_or(0);
        let answered_count = card
            .question
            .fields
            .iter()
            .zip(&card.fields)
            .filter(|(field, state)| state.is_answered(field, cx))
            .count();
        let can_submit = can_submit_question(answered_count, total);
        let hover_bg = surfaces.over;
        let hover_fg = theme.foreground;

        let tabs_bar = (total > 1).then(|| {
            let tabs = BaseTabs::new(SharedString::from(format!("question-tabs-{}", card.token)))
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .children(
                    card.question
                        .fields
                        .iter()
                        .zip(&card.fields)
                        .enumerate()
                        .map(|(index, (field, state))| {
                            let is_active = index == active;
                            let answered = state.is_answered(field, cx);
                            let has_error = state.error.is_some();
                            let tab_title = tab_label_fallback(&field.label, index);
                            let status_hint = if has_error {
                                "（有待修正）"
                            } else if answered {
                                "（已作答）"
                            } else if field.required {
                                "（必填）"
                            } else {
                                "（可选）"
                            };
                            let tooltip_text =
                                format!("{}. {}{}", index + 1, tab_title, status_hint);
                            let badge = if has_error {
                                row()
                                    .size(px(16.))
                                    .justify_center()
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(theme.danger)
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.danger_foreground)
                                    .child("!")
                            } else if answered {
                                row()
                                    .size(px(16.))
                                    .justify_center()
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(surfaces.positive.opacity(0.16))
                                    .child(
                                        Icon::new(IconName::Check)
                                            .with_size(px(10.))
                                            .text_color(surfaces.positive),
                                    )
                            } else {
                                row()
                                    .size(px(16.))
                                    .justify_center()
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(if is_active {
                                        theme.primary.opacity(0.16)
                                    } else {
                                        surfaces.over
                                    })
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_active {
                                        theme.primary
                                    } else {
                                        surfaces.sub
                                    })
                                    .child(format!("{}", index + 1))
                            };
                            let tab_action = select_tab(index);
                            BaseTab::new(("question-tab", index))
                                .selected(is_active)
                                .set_position(index + 1, total)
                                .accessibility_label(tooltip_text.clone())
                                .tooltip(move |w, cx| {
                                    Tooltip::new(tooltip_text.clone()).build(w, cx)
                                })
                                .flex_shrink_0()
                                .h(px(28.))
                                .px_2()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .rounded(px(7.))
                                .border_1()
                                .text_xs()
                                .line_height(relative(1.45))
                                .cursor_pointer()
                                .when(is_active, |t| {
                                    t.bg(if has_error {
                                        surfaces.inspect_active_bg
                                    } else {
                                        surfaces.tint
                                    })
                                    .border_color(if has_error {
                                        theme.danger.opacity(0.65)
                                    } else {
                                        surfaces.accent_edge
                                    })
                                    .text_color(theme.foreground)
                                    .font_weight(FontWeight::MEDIUM)
                                })
                                .when(!is_active, |t| {
                                    t.bg(transparent_black())
                                        .border_color(if has_error {
                                            theme.danger.opacity(0.45)
                                        } else {
                                            transparent_black()
                                        })
                                        .text_color(if has_error {
                                            theme.danger
                                        } else {
                                            surfaces.sub
                                        })
                                        .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
                                })
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(tab_action.clone(), w, cx)
                                }))
                                .child(badge)
                                .child(
                                    div()
                                        .max_w(px(140.))
                                        .truncate()
                                        .whitespace_nowrap()
                                        .child(tab_title),
                                )
                                .when(field.required && !answered && !has_error, |t| {
                                    t.child(div().text_color(theme.danger).child("*"))
                                })
                        }),
                );
            div()
                .id(SharedString::from(format!(
                    "question-tabs-wrap-{}",
                    card.token
                )))
                .w_full()
                .flex_shrink_0()
                .overflow_x_scroll()
                .rounded(px(9.))
                .border_1()
                .border_color(surfaces.line)
                .bg(surfaces.inset)
                .p(px(3.))
                .child(tabs)
        });

        let active_field_view = if let (Some(field), Some(state)) =
            (card.question.fields.get(active), card.fields.get(active))
        {
            col()
                .id(("question-field", active))
                .gap_1p5()
                .min_w_0()
                .child(
                    row()
                        .items_start()
                        .gap_1p5()
                        .child(
                            label("question-label", field.label.clone())
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .min_w_0(),
                        )
                        .when(field.required, |d| {
                            d.child(
                                label("question-required", "必填")
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .flex_shrink_0(),
                            )
                        }),
                )
                .when_some(field.description.clone(), |d, description| {
                    d.child(
                        label("question-description", description)
                            .text_sm()
                            .text_color(theme.muted_foreground),
                    )
                })
                .child(self.question_field(card, chat, task, active, field, state, cx))
                .when_some(state.error.clone(), |d, error| {
                    d.child(
                        label("question-error", error)
                            .text_xs()
                            .text_color(theme.danger),
                    )
                })
        } else {
            col()
                .id("question-empty-message")
                .child(label("question-message", card.question.message.clone()).text_sm())
        };

        let footer = if total > 1 {
            let has_prev = active > 0;
            let has_next = active + 1 < total;
            let next_btn = self.button(
                "next-question",
                "下一题",
                select_tab(active + 1),
                self.is_processing(),
                cx,
            );
            let next_btn = if can_submit {
                next_btn.ghost()
            } else {
                next_btn.primary()
            };
            let submit_btn = self
                .button(
                    "submit-answer",
                    "提交答案",
                    answer(false),
                    self.is_processing(),
                    cx,
                )
                .primary();
            panel_footer()
                .child(
                    hint(
                        format!(
                            "第 {} / {} 题 · 已答 {}/{}",
                            active + 1,
                            total,
                            answered_count,
                            total
                        ),
                        cx,
                    )
                    .flex_1()
                    .min_w_0(),
                )
                .child(
                    self.button(
                        "skip-question",
                        "跳过",
                        answer(true),
                        self.is_processing(),
                        cx,
                    )
                    .ghost(),
                )
                .when(has_prev, |d| {
                    d.child(
                        self.button(
                            "prev-question",
                            "上一题",
                            select_tab(active - 1),
                            self.is_processing(),
                            cx,
                        )
                        .ghost(),
                    )
                })
                .when(has_next, |d| d.child(next_btn))
                .when(can_submit, |d| d.child(submit_btn))
        } else {
            panel_footer()
                .justify_end()
                .child(
                    self.button(
                        "skip-question",
                        "跳过",
                        answer(true),
                        self.is_processing(),
                        cx,
                    )
                    .ghost(),
                )
                .when(can_submit, |d| {
                    d.child(
                        self.button(
                            "submit-answer",
                            "提交答案",
                            answer(false),
                            self.is_processing(),
                            cx,
                        )
                        .primary(),
                    )
                })
        };

        let dark = cx.theme().is_dark();
        let base_border = composer_glass_border(&surfaces, theme.ring, 0., dark);
        let card_panel = composer_panel(&surfaces, cx)
            .id(SharedString::from(format!("question-{}", card.token)))
            .role(Role::Group)
            .aria_label(title.clone())
            .min_h_0()
            .max_h(px(420.))
            .overflow_hidden()
            .child(
                panel_header(gpui::assets::IconName::CircleQuestionMark, theme.ring)
                    .child({
                        let tip = title.clone();
                        label("question-title", title)
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    })
                    .when(chat.core.questions().len() > 1, |d| {
                        d.child(hint(
                            format!("{} 组待回答", chat.core.questions().len()),
                            cx,
                        ))
                    }),
            )
            .when(total > 0 && !card.question.message.is_empty(), |d| {
                d.child(
                    label("question-message", card.question.message.clone())
                        .px_1p5()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .flex_shrink_0(),
                )
            })
            .when_some(tabs_bar, |d, bar| d.child(bar))
            .child(
                scroll_edges::VerticalScroll::new(
                    col()
                        .id("question-body")
                        .debug_selector(|| "question-body-viewport".into())
                        .px_2()
                        .pt_1p5()
                        .pb_2()
                        .child(active_field_view),
                )
                .track_scroll(&card.scroll)
                .scrollbar(),
            )
            .child(footer);

        effects::rise_in(
            div().w_full().min_h_0().child(effects::attention_card(
                card_panel,
                SharedString::from(format!("question-glow-{}", card.token)),
                base_border,
                theme.ring,
                effects::glass_card_shadow(dark),
                dark,
            )),
            SharedString::from(format!("question-enter-{}", card.token)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn question_field(
        &self,
        card: &QuestionCard,
        chat: &Chat,
        task: &Conversation,
        index: usize,
        field: &QuestionField,
        state: &FieldState,
        cx: &Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let input = |name: String| {
            Input::new(state.input.as_ref().expect("question input"))
                .aria_label(name)
                .disabled(self.is_processing())
        };
        let choice = |option, title: String, description: Option<&str>, multiple| {
            let selected = state.selected.contains(&option);
            let action = ChatAction::SelectAnswer(
                task.slug.clone(),
                chat.generation,
                card.token,
                index,
                option,
            );
            let on_change =
                cx.listener(move |s, _: &bool, w, cx| s.chat_action(action.clone(), w, cx));
            let body = col()
                .gap_0p5()
                .min_w_0()
                .child(div().text_sm().child(title.clone()))
                .when_some(description, |d, description| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(description.to_owned()),
                    )
                });
            let border = if selected {
                theme.primary.opacity(0.55)
            } else {
                theme.border
            };
            let surface = if selected {
                theme.primary.opacity(0.10)
            } else {
                theme.background.opacity(0.22)
            };
            let id = ("question-option", index * 1024 + option);
            if multiple {
                Checkbox::new(id)
                    .checked(selected)
                    .accessibility_label(title)
                    .on_change(on_change)
                    .disabled(self.is_processing())
                    .w_full()
                    .min_h(px(34.))
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(surface)
                    .child(body)
                    .into_any_element()
            } else {
                Radio::new(id)
                    .checked(selected)
                    .accessibility_label(title)
                    .on_change(on_change)
                    .disabled(self.is_processing())
                    .w_full()
                    .min_h(px(34.))
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(surface)
                    .child(body)
                    .into_any_element()
            }
        };
        match &field.kind {
            FieldKind::Choice {
                options,
                multiple,
                other,
                ..
            } => col()
                .gap_1()
                .children(options.iter().enumerate().map(|(option, entry)| {
                    choice(
                        option,
                        entry.label.clone(),
                        entry.description.as_deref(),
                        *multiple,
                    )
                }))
                .when_some(other.as_ref(), |d, other| {
                    let other_index = options.len();
                    let description = other.description.as_deref().or(Some("自定义输入"));
                    d.child(
                        div()
                            .w_full()
                            .debug_selector(|| "question-other-option".into())
                            .child(choice(
                                other_index,
                                other.label.clone(),
                                description,
                                *multiple,
                            )),
                    )
                    .when(state.selected.contains(&other_index), |d| {
                        d.child(
                            div()
                                .w_full()
                                .mt_1p5()
                                .debug_selector(|| "question-custom-input".into())
                                .child(input(format!("{} · {}", other.label, field.label))),
                        )
                    })
                }),
            FieldKind::Toggle { .. } => row()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(choice(0, "是".into(), None, false)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(choice(1, "否".into(), None, false)),
                ),
            _ => col().pt_0p5().child(input(field.label.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{can_submit_question, clamp_active_index, tab_label_fallback};

    #[test]
    fn clamp_active_index_bounds() {
        assert_eq!(clamp_active_index(0, 0), None);
        assert_eq!(clamp_active_index(0, 3), Some(0));
        assert_eq!(clamp_active_index(2, 3), Some(2));
        assert_eq!(clamp_active_index(5, 3), Some(2));
    }

    #[test]
    fn can_submit_only_when_all_questions_answered() {
        assert!(can_submit_question(0, 0));
        assert!(!can_submit_question(0, 1));
        assert!(can_submit_question(1, 1));
        assert!(!can_submit_question(0, 2));
        assert!(!can_submit_question(1, 2));
        assert!(can_submit_question(2, 2));
    }

    #[test]
    fn tab_label_uses_trimmed_label_or_numbered_fallback() {
        assert_eq!(tab_label_fallback("框架选择", 0), "框架选择");
        assert_eq!(tab_label_fallback("  数据库  ", 1), "数据库");
        assert_eq!(tab_label_fallback("   ", 2), "问题 3");
    }
}
