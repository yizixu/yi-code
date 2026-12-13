use super::*;
use crate::question::{AnswerValue, FieldKind, QuestionField};
use gpui::component::{checkbox::Checkbox, radio::Radio};

pub(super) struct QuestionCard {
    pub(super) token: Uuid,
    question: Question,
    fields: Vec<FieldState>,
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
        question: Question,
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
                        other.map(|secret| (String::new(), secret))
                    }
                    FieldKind::Text {
                        secret, default, ..
                    } => Some((default.clone(), *secret)),
                    FieldKind::Integer { default, .. } => Some((
                        default.map(|value| value.to_string()).unwrap_or_default(),
                        false,
                    )),
                    FieldKind::Number { default, .. } => Some((
                        default.map(|value| value.to_string()).unwrap_or_default(),
                        false,
                    )),
                    FieldKind::Toggle { default } => {
                        state.selected = default
                            .map(|value| usize::from(!value))
                            .into_iter()
                            .collect();
                        None
                    }
                };
                state.input = input.map(|(default, secret)| {
                    cx.new(|cx| InputState::new(w, cx).default_value(default).masked(secret))
                });
                state
            })
            .collect();
        Self {
            token,
            question,
            fields,
            scroll: ScrollHandle::new(),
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
            && let Some(input) = &state.input
        {
            input.focus_handle(cx).focus(w, cx);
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
                Ok(Some(value)) => {
                    content.push((field.id.clone(), value));
                    None
                }
                Ok(None) => None,
                Err(error) => {
                    first_error.get_or_insert(index);
                    Some(error)
                }
            };
        }
        if let Some(index) = first_error {
            self.scroll.scroll_to_top_of_item(index);
            cx.notify();
            return None;
        }
        Some(Answer::Submit(content))
    }
}

impl FieldState {
    fn answer(&self, field: &QuestionField, cx: &App) -> Result<Option<AnswerValue>, String> {
        let input = || {
            self.input
                .as_ref()
                .expect("question input")
                .read(cx)
                .value()
        };
        let answer = match &field.kind {
            FieldKind::Choice {
                options,
                multiple: true,
                min,
                max,
                ..
            } => {
                let count = self.selected.len() as u64;
                if count == 0 && !field.required {
                    return Ok(None);
                }
                if let Some(min) = min.filter(|&min| count < min) {
                    return Err(format!("请至少选择 {min} 项"));
                }
                if let Some(max) = max.filter(|&max| count > max) {
                    return Err(format!("最多可选择 {max} 项"));
                }
                Some(AnswerValue::Many(
                    options
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| self.selected.contains(index))
                        .map(|(_, option)| option.value.clone())
                        .collect(),
                ))
            }
            FieldKind::Choice { options, other, .. } => match self.selected.first().copied() {
                Some(index) if index == options.len() && other.is_some() => {
                    let value = input();
                    if value.trim().is_empty() {
                        return Err("请输入其他答案".into());
                    }
                    Some(AnswerValue::Note(value.trim().into()))
                }
                Some(index) => Some(AnswerValue::Text(options[index].value.clone())),
                None => None,
            },
            FieldKind::Text { min, max, note, .. } => {
                let value = input();
                if value.is_empty() || (*note && value.trim().is_empty()) {
                    None
                } else {
                    let count = value.chars().count() as u64;
                    check_range(count, min.map(u64::from), max.map(u64::from), "字符数")?;
                    Some(if *note {
                        AnswerValue::Note(value.trim().into())
                    } else {
                        AnswerValue::Text(value.to_string())
                    })
                }
            }
            FieldKind::Integer { min, max, .. } => {
                let value = input();
                if value.trim().is_empty() {
                    None
                } else {
                    let integer = value
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| "请输入有效的整数")?;
                    check_range(integer, *min, *max, "数值")?;
                    Some(AnswerValue::Integer(integer))
                }
            }
            FieldKind::Number { min, max, .. } => {
                let value = input();
                if value.trim().is_empty() {
                    None
                } else {
                    let number = value
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .ok_or("请输入有效的数字")?;
                    check_range(number, *min, *max, "数值")?;
                    Some(AnswerValue::Number(number))
                }
            }
            FieldKind::Toggle { .. } => self
                .selected
                .first()
                .map(|value| AnswerValue::Bool(*value == 0)),
        };
        if answer.is_none() && field.required {
            return Err(
                if self.input.is_some() && !matches!(field.kind, FieldKind::Choice { .. }) {
                    "请输入答案"
                } else {
                    "请选择答案"
                }
                .into(),
            );
        }
        Ok(answer)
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
        let answer = |skip| {
            Click::Chat(ChatAction::SubmitAnswer(
                task.slug.clone(),
                chat.generation,
                card.token,
                skip,
            ))
        };
        let title = if card.question.source.is_empty() {
            "智能体提问".to_owned()
        } else {
            format!("提问 · {}", card.question.source)
        };
        col()
            .id(SharedString::from(format!("question-{}", card.token)))
            .role(Role::Group)
            .aria_label(title.clone())
            .min_h_0()
            .max_h(px(300.))
            .overflow_hidden()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(Surfaces::new(cx).preview)
            .p_3()
            .gap_2()
            .child(
                row()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .child(
                        label("question-title", title)
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .when(chat.questions.len() > 1, |d| {
                        d.child(hint(format!("{} 个待回答", chat.questions.len()), cx))
                    }),
            )
            .child(
                scroll_edges::VerticalScroll::new(
                    col()
                        .id("question-body")
                        .gap_3()
                        .pr_2()
                        .children(
                            card.question
                                .fields
                                .iter()
                                .zip(&card.fields)
                                .enumerate()
                                .map(|(index, (field, state))| {
                                    col()
                                        .id(("question-field", index))
                                        .gap_1p5()
                                        .min_w_0()
                                        .when(
                                            index == 0 && !card.question.message.is_empty(),
                                            |d| {
                                                d.child(
                                                    label(
                                                        "question-message",
                                                        card.question.message.clone(),
                                                    )
                                                    .text_sm()
                                                    .mb_1(),
                                                )
                                            },
                                        )
                                        .child(
                                            row()
                                                .items_start()
                                                .gap_1()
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
                                        .child(self.question_field(
                                            card, chat, task, index, field, state, cx,
                                        ))
                                        .when_some(state.error.clone(), |d, error| {
                                            d.child(
                                                label("question-error", error)
                                                    .text_xs()
                                                    .text_color(theme.danger),
                                            )
                                        })
                                }),
                        )
                        .when(card.question.fields.is_empty(), |d| {
                            d.child(
                                label("question-message", card.question.message.clone()).text_sm(),
                            )
                        }),
                )
                .track_scroll(&card.scroll)
                .scrollbar(),
            )
            .child(
                row()
                    .justify_end()
                    .gap_2()
                    .flex_shrink_0()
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
                    .child(
                        self.button(
                            "submit-answer",
                            "提交答案",
                            answer(false),
                            self.is_processing(),
                            cx,
                        )
                        .primary(),
                    ),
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
            let id = ("question-option", option);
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
                .when(other.is_some(), |d| {
                    d.child(choice(options.len(), "其他".into(), None, false))
                        .when(state.selected.contains(&options.len()), |d| {
                            d.child(input(format!("其他答案 · {}", field.label)))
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
            _ => col().child(input(field.label.clone())),
        }
    }
}
