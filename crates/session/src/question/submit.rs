use super::{Answer, AnswerValue, FieldKind, OtherOption, Question, QuestionField};
use crate::i18n::t;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

impl Question {
    /// Parse a flat object keyed by field ID. Defaults are for display only.
    pub fn answer_from_json(&self, values: &Value) -> Result<Answer> {
        let values = values
            .as_object()
            .context(t("Answer must be a JSON object", "答案必须是 JSON 对象"))?;
        let mut remaining: BTreeMap<_, _> = values.iter().collect();
        let mut entries = Vec::new();
        for field in &self.fields {
            let other = match &field.kind {
                FieldKind::Choice {
                    other: Some(other), ..
                } => other.field_id.as_ref().and_then(|id| remaining.remove(id)),
                _ => None,
            };
            entries.extend(field.answer_from_json(remaining.remove(&field.id), other)?);
        }
        if let Some(id) = remaining.keys().next() {
            bail!(
                "{}",
                crate::tf!("Unknown answer field {id}", "未知答案字段 {id}")
            );
        }
        Ok(Answer::Submit(entries))
    }
}

impl QuestionField {
    /// Validate one form field, including an optional separate “other” input.
    pub fn answer_from_json(
        &self,
        value: Option<&Value>,
        custom: Option<&Value>,
    ) -> Result<Vec<(String, AnswerValue)>> {
        let id = &self.id;
        let mut entries = Vec::new();
        if let Some(value) = value
            && let Some(answer) = self.parse_value(value)?
        {
            entries.push((id.clone(), answer));
        }
        if let Some(custom) = custom {
            let FieldKind::Choice {
                other: Some(other), ..
            } = &self.kind
            else {
                bail!(
                    "{}",
                    crate::tf!(
                        "Field {id} does not accept an 'other' answer",
                        "字段 {id} 不接受其他答案"
                    )
                );
            };
            let key = other.field_id.as_ref().unwrap_or(id);
            let text = string_value(key, custom)?;
            entries.push((key.clone(), other.parse_text(key, text)?));
        }
        ensure!(
            !self.required || !entries.is_empty(),
            "{}",
            crate::tf!("Missing required field {id}", "缺少必填字段 {id}")
        );
        if let FieldKind::Choice {
            multiple, min, max, ..
        } = &self.kind
        {
            let count = entries
                .iter()
                .map(|(_, value)| match value {
                    AnswerValue::Many(items) => items.len(),
                    _ => 1,
                })
                .sum::<usize>();
            if *multiple && count > 0 {
                check_range(
                    id,
                    t("selection count", "选择项数"),
                    count as u64,
                    *min,
                    *max,
                )?;
            } else {
                ensure!(
                    count <= 1,
                    "{}",
                    crate::tf!(
                        "Field {id} allows only one selection",
                        "字段 {id} 只能选择一项"
                    )
                );
            }
        }
        Ok(entries)
    }

    fn parse_value(&self, value: &Value) -> Result<Option<AnswerValue>> {
        let id = &self.id;
        let answer = match &self.kind {
            FieldKind::Text { min, max, note, .. } => {
                let text = string_value(id, value)?;
                if text.is_empty() || (*note && text.trim().is_empty()) {
                    return Ok(None);
                }
                check_length(id, text, *min, *max)?;
                if *note {
                    AnswerValue::Note(text.trim().to_owned())
                } else {
                    AnswerValue::Text(text.to_owned())
                }
            }
            FieldKind::Integer { min, max, .. } => {
                let n = value.as_i64().with_context(|| {
                    crate::tf!("Field {id} must be an integer", "字段 {id} 必须是整数")
                })?;
                check_range(id, t("value", "数值"), n, *min, *max)?;
                AnswerValue::Integer(n)
            }
            FieldKind::Number { min, max, .. } => {
                let n = value.as_f64().filter(|n| n.is_finite()).with_context(|| {
                    crate::tf!(
                        "Field {id} must be a finite number",
                        "字段 {id} 必须是有限数字"
                    )
                })?;
                check_range(id, t("value", "数值"), n, *min, *max)?;
                AnswerValue::Number(n)
            }
            FieldKind::Toggle { .. } => {
                let flag = value.as_bool().with_context(|| {
                    crate::tf!("Field {id} must be a boolean", "字段 {id} 必须是布尔值")
                })?;
                AnswerValue::Bool(flag)
            }
            FieldKind::Choice {
                options,
                multiple: false,
                other,
                ..
            } => {
                let text = string_value(id, value)?;
                if options.iter().any(|option| option.value == text) {
                    AnswerValue::Text(text.to_owned())
                } else if let Some(other) = other.as_ref().filter(|other| other.field_id.is_none())
                {
                    other.parse_text(id, text)?
                } else {
                    bail!(
                        "{}",
                        crate::tf!("Invalid option for field {id}", "字段 {id} 的选项无效")
                    );
                }
            }
            FieldKind::Choice {
                options,
                multiple: true,
                ..
            } => {
                let items = value.as_array().with_context(|| {
                    crate::tf!(
                        "Field {id} must be a string array",
                        "字段 {id} 必须是字符串数组"
                    )
                })?;
                if items.is_empty() {
                    return Ok(None);
                }
                let mut selected = HashSet::new();
                for item in items {
                    ensure!(
                        selected.insert(string_value(id, item)?),
                        "{}",
                        crate::tf!("Duplicate option in field {id}", "字段 {id} 的选项重复")
                    );
                }
                let choices = options
                    .iter()
                    .filter(|option| selected.remove(option.value.as_str()))
                    .map(|option| option.value.clone())
                    .collect();
                ensure!(
                    selected.is_empty(),
                    "{}",
                    crate::tf!(
                        "Field {id} contains an invalid option",
                        "字段 {id} 包含无效选项"
                    )
                );
                AnswerValue::Many(choices)
            }
        };
        Ok(Some(answer))
    }
}

impl OtherOption {
    fn parse_text(&self, id: &str, text: &str) -> Result<AnswerValue> {
        let text = text.trim();
        ensure!(
            !text.is_empty(),
            "{}",
            crate::tf!(
                "The 'other' answer for field {id} cannot be empty",
                "字段 {id} 的其他答案不能为空"
            )
        );
        check_length(id, text, self.min, self.max)?;
        Ok(if self.field_id.is_some() {
            AnswerValue::Text(text.to_owned())
        } else {
            AnswerValue::Note(text.to_owned())
        })
    }
}

fn string_value<'a>(id: &str, value: &'a Value) -> Result<&'a str> {
    value
        .as_str()
        .with_context(|| crate::tf!("Field {id} must be a string", "字段 {id} 必须是字符串"))
}

fn check_length(id: &str, text: &str, min: Option<u32>, max: Option<u32>) -> Result<()> {
    check_range(
        id,
        t("character count", "字符数"),
        text.chars().count() as u64,
        min.map(u64::from),
        max.map(u64::from),
    )
}

fn check_range<T: PartialOrd + std::fmt::Display>(
    id: &str,
    label: &str,
    value: T,
    min: Option<T>,
    max: Option<T>,
) -> Result<()> {
    if let Some(min) = min.filter(|min| &value < min) {
        bail!(
            "{}",
            crate::tf!(
                "Field {id} {label} cannot be less than {min}",
                "字段 {id} 的{label}不能小于 {min}"
            )
        );
    }
    if let Some(max) = max.filter(|max| &value > max) {
        bail!(
            "{}",
            crate::tf!(
                "Field {id} {label} cannot be greater than {max}",
                "字段 {id} 的{label}不能大于 {max}"
            )
        );
    }
    Ok(())
}
