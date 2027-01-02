use super::*;
use crate::question::{AnswerValue, FieldKind, QuestionField};
use gpui::{
    base::{Radio as BaseRadio, Tab as BaseTab, Tabs as BaseTabs},
    component::checkbox::Checkbox,
    rems,
};

#[derive(Clone, Copy)]
pub(in crate::ui) enum QuestionAction {
    Tab(usize),
    Select(usize, usize),
    Submit,
    Decline,
}

pub(in crate::ui) struct QuestionCard {
    pub(in crate::ui) token: Uuid,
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
    pub(in crate::ui) fn new<T: 'static>(
        token: Uuid,
        question: Arc<Question>,
        w: &mut Window,
        cx: &mut Context<T>,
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
                            Some((
                                other.default.clone(),
                                other.secret,
                                Some(t("Enter custom answer…", "输入自定义答案…")),
                            ))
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

    fn set_active<T: 'static>(&mut self, index: usize, cx: &mut Context<T>) {
        if let Some(clamped) = clamp_active_index(index, self.question.fields.len())
            && self.active != clamped
        {
            self.active = clamped;
            self.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    pub(super) fn select<T: 'static>(
        &mut self,
        index: usize,
        option: usize,
        w: &mut Window,
        cx: &mut Context<T>,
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

    pub(in crate::ui) fn handle<T: 'static>(
        &mut self,
        action: QuestionAction,
        w: &mut Window,
        cx: &mut Context<T>,
    ) -> Option<Answer> {
        match action {
            QuestionAction::Tab(index) => self.set_active(index, cx),
            QuestionAction::Select(index, option) => self.select(index, option, w, cx),
            QuestionAction::Submit => return self.answer(cx),
            QuestionAction::Decline => return Some(Answer::Decline),
        }
        None
    }

    fn answer<T: 'static>(&mut self, cx: &mut Context<T>) -> Option<Answer> {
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

fn tab_label_fallback(label: &str, index: usize) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        tf!("Question {}", "问题 {}", index + 1)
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
        use serde_json::json;
        let mut custom = None;
        let value = match &field.kind {
            FieldKind::Choice {
                options,
                multiple,
                other,
                ..
            } => {
                if other.is_some() && self.selected.contains(&options.len()) {
                    custom = Some(json!(input().as_str()));
                }
                let mut selected = self
                    .selected
                    .iter()
                    .filter_map(|&index| options.get(index))
                    .map(|option| option.value.as_str());
                if *multiple {
                    Some(json!(selected.collect::<Vec<_>>()))
                } else {
                    selected.next().map(|value| json!(value))
                }
            }
            FieldKind::Text { .. } => Some(json!(input().as_str())),
            FieldKind::Integer { .. } | FieldKind::Number { .. } if input().trim().is_empty() => {
                None
            }
            FieldKind::Integer { .. } => {
                Some(json!(input().trim().parse::<i64>().map_err(|_| t(
                    "Please enter a valid integer",
                    "请输入有效的整数"
                ))?))
            }
            FieldKind::Number { .. } => Some(json!(
                input()
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| t("Please enter a valid number", "请输入有效的数字"))?
            )),
            FieldKind::Toggle { .. } => self.selected.first().map(|&index| json!(index == 0)),
        };
        field
            .answer_from_json(value.as_ref(), custom.as_ref())
            .map_err(|error| error.to_string())
    }
}

impl QuestionCard {
    pub(in crate::ui) fn panel<T: 'static>(
        &self,
        pending: usize,
        disabled: bool,
        surfaces: &Surfaces,
        cx: &Context<T>,
        on_action: impl Fn(&mut T, QuestionAction, &mut Window, &mut Context<T>) + Clone + 'static,
    ) -> AnyElement {
        let card = self;
        let theme = cx.theme();
        let button = |id: &'static str, label: &'static str, action| {
            let on_action = on_action.clone();
            Button::new(id)
                .label(label)
                .h(px(ACTION_HEIGHT))
                .px_4()
                .rounded(px(8.))
                .font_weight(FontWeight::MEDIUM)
                .disabled(disabled)
                .on_click(cx.listener(move |s, _, w, cx| on_action(s, action, w, cx)))
        };
        let title = if card.question.source.is_empty() {
            t("Agent question", "智能体提问").to_owned()
        } else {
            tf!("Question · {}", "提问 · {}", card.question.source)
        };
        let total = card.question.fields.len();
        let active = clamp_active_index(card.active, total).unwrap_or(0);
        let mut answered_count = 0;
        let mut all_required_answered = true;
        for (field, state) in card.question.fields.iter().zip(&card.fields) {
            if state.is_answered(field, cx) {
                answered_count += 1;
            } else if field.required {
                all_required_answered = false;
            }
        }
        let can_submit = all_required_answered && (total == 0 || answered_count > 0);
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
                                t(" (needs fix)", "（有待修正）")
                            } else if answered {
                                t(" (answered)", "（已作答）")
                            } else if field.required {
                                t(" (required)", "（必填）")
                            } else {
                                t(" (optional)", "（可选）")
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
                            let on_action = on_action.clone();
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
                                    on_action(s, QuestionAction::Tab(index), w, cx)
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
                                label("question-required", t("Required", "必填"))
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
                .child(Self::question_field(
                    active,
                    field,
                    state,
                    disabled,
                    cx,
                    on_action.clone(),
                ))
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
            let prefer_next = has_next && answered_count < total;
            let next_btn = button(
                "next-question",
                t("Next", "下一题"),
                QuestionAction::Tab(active + 1),
            )
            .debug_selector(|| "question-next-btn".into());
            let next_btn = if prefer_next || !can_submit {
                next_btn.primary()
            } else {
                next_btn.ghost()
            };
            let submit_btn = button(
                "submit-answer",
                t("Submit", "提交答案"),
                QuestionAction::Submit,
            )
            .debug_selector(|| "question-submit-btn".into());
            let submit_btn = if prefer_next {
                submit_btn.ghost()
            } else {
                submit_btn.primary()
            };
            panel_footer()
                .child(
                    hint(
                        tf!(
                            "Question {} / {} · {}/{} answered",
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
                .child(button("skip-question", t("Skip", "跳过"), QuestionAction::Decline).ghost())
                .when(has_prev, |d| {
                    d.child(
                        button(
                            "prev-question",
                            t("Previous", "上一题"),
                            QuestionAction::Tab(active - 1),
                        )
                        .ghost(),
                    )
                })
                .when(has_next, |d| d.child(next_btn))
                .when(can_submit, |d| d.child(submit_btn))
        } else {
            panel_footer()
                .justify_end()
                .child(button("skip-question", t("Skip", "跳过"), QuestionAction::Decline).ghost())
                .when(can_submit, |d| {
                    d.child(
                        button(
                            "submit-answer",
                            t("Submit", "提交答案"),
                            QuestionAction::Submit,
                        )
                        .debug_selector(|| "question-submit-btn".into())
                        .primary(),
                    )
                })
        };

        let dark = cx.theme().is_dark();
        let base_border = composer_glass_border(surfaces, theme.ring, 0., dark);
        let card_panel = composer_panel(surfaces, cx)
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
                    .when(pending > 1, |d| {
                        d.child(hint(tf!("{pending} pending", "{pending} 组待回答"), cx))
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
        .into_any_element()
    }

    fn question_field<T: 'static>(
        index: usize,
        field: &QuestionField,
        state: &FieldState,
        disabled: bool,
        cx: &Context<T>,
        on_action: impl Fn(&mut T, QuestionAction, &mut Window, &mut Context<T>) + Clone + 'static,
    ) -> Div {
        let theme = cx.theme();
        let input = |name: String| {
            Input::new(state.input.as_ref().expect("question input"))
                .aria_label(name)
                .disabled(disabled)
        };
        let choice = |option, title: String, description: Option<&str>, multiple| {
            let selected = state.selected.contains(&option);
            let body = col()
                .debug_selector(move || format!("question-option-body-{index}-{option}"))
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .line_height(relative(1.35))
                .child(div().w_full().min_w_0().text_sm().child(title.clone()))
                .when_some(description, |d, description| {
                    d.child(
                        div()
                            .w_full()
                            .min_w_0()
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
                let on_action = on_action.clone();
                let on_change = cx.listener(move |s, _: &bool, w, cx| {
                    on_action(s, QuestionAction::Select(index, option), w, cx);
                });
                Checkbox::new(id)
                    .debug_selector(move || format!("question-option-card-{index}-{option}"))
                    .checked(selected)
                    .accessibility_label(title)
                    .on_change(on_change)
                    .disabled(disabled)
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
                let on_action = on_action.clone();
                let entity = cx.weak_entity();
                let indicator_border = if selected {
                    theme.primary
                } else {
                    theme.muted_foreground
                };
                let indicator_bg = if selected {
                    theme.primary
                } else {
                    transparent_black()
                };
                BaseRadio::new(id)
                    .debug_selector(move || format!("question-option-card-{index}-{option}"))
                    .checked(selected)
                    .disabled(disabled)
                    .accessibility_label(title)
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        window.prevent_default();
                    })
                    .on_change(move |_, _, w, cx| {
                        w.prevent_default();
                        let _ = entity.update(cx, |s, cx| {
                            on_action(s, QuestionAction::Select(index, option), w, cx);
                        });
                    })
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap_2()
                    .w_full()
                    .min_w_0()
                    .min_h(px(34.))
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(surface)
                    .text_color(theme.foreground)
                    .when(!disabled, |r| r.cursor_pointer())
                    .when(disabled, |r| r.opacity(0.5))
                    .child(
                        div()
                            .size(rems(1.))
                            .mt(rems(0.125))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .border_1()
                            .border_color(indicator_border)
                            .bg(indicator_bg)
                            .when(selected, |d| {
                                d.child(
                                    Icon::new(IconName::Check)
                                        .with_size(px(12.))
                                        .text_color(theme.primary_foreground),
                                )
                            }),
                    )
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
                    let description = other
                        .description
                        .as_deref()
                        .or_else(|| Some(t("Custom input", "自定义输入")));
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
                .child(div().flex_1().min_w_0().child(choice(
                    0,
                    t("Yes", "是").into(),
                    None,
                    false,
                )))
                .child(div().flex_1().min_w_0().child(choice(
                    1,
                    t("No", "否").into(),
                    None,
                    false,
                ))),
            _ => col().pt_0p5().child(input(field.label.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{clamp_active_index, tab_label_fallback};

    #[test]
    fn clamp_active_index_bounds() {
        assert_eq!(clamp_active_index(0, 0), None);
        assert_eq!(clamp_active_index(0, 3), Some(0));
        assert_eq!(clamp_active_index(2, 3), Some(2));
        assert_eq!(clamp_active_index(5, 3), Some(2));
    }

    #[test]
    fn tab_label_uses_trimmed_label_or_numbered_fallback() {
        assert_eq!(tab_label_fallback("框架选择", 0), "框架选择");
        assert_eq!(tab_label_fallback("  数据库  ", 1), "数据库");
        assert_eq!(tab_label_fallback("   ", 2), "Question 3");
    }
}
