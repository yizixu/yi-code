//! Structured questions an agent asks the user, independent of the wire protocol.
//!
//! ACP `elicitation/create` (form mode), Codex `item/tool/requestUserInput` and
//! Codex `mcpServer/elicitation/request` (form mode) all map to [`Question`],
//! and the user's reply comes back as an [`Answer`].

use crate::i18n::t;
use agent_client_protocol::v1::schema::{
    ElicitationContentValue, ElicitationPropertySchema, ElicitationSchema, MultiSelectItems,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

mod submit;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    /// Who is asking, e.g. an MCP server name. Empty when it is the agent itself.
    pub source: String,
    pub message: String,
    pub fields: Vec<QuestionField>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuestionField {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub kind: FieldKind,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OtherOption {
    /// Separate schema property id to submit the custom text under (e.g. ACP `q0_other`).
    /// When `None`, the custom text is submitted under the choice field's own id as `AnswerValue::Note`.
    pub field_id: Option<String>,
    pub label: String,
    pub description: Option<String>,
    pub secret: bool,
    pub default: String,
    pub min: Option<u32>,
    pub max: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FieldKind {
    Choice {
        options: Vec<ChoiceOption>,
        multiple: bool,
        /// Offer a free-text "other" answer option.
        other: Option<OtherOption>,
        default: Vec<String>,
        min: Option<u64>,
        max: Option<u64>,
    },
    Text {
        secret: bool,
        default: String,
        min: Option<u32>,
        max: Option<u32>,
        note: bool,
    },
    Number {
        default: Option<f64>,
        min: Option<f64>,
        max: Option<f64>,
    },
    Integer {
        default: Option<i64>,
        min: Option<i64>,
        max: Option<i64>,
    },
    Toggle {
        default: Option<bool>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChoiceOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AnswerValue {
    Text(String),
    Note(String),
    Integer(i64),
    Number(f64),
    Bool(bool),
    Many(Vec<String>),
}

#[derive(Serialize, Deserialize)]
pub enum Answer {
    Submit(Vec<(String, AnswerValue)>),
    Decline,
    Cancel,
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

fn is_other_label(label: &str) -> bool {
    let trimmed = label.trim();
    trimmed.eq_ignore_ascii_case("other") || trimmed == "其他"
}

fn clean_other_description(description: Option<String>, question_label: &str) -> Option<String> {
    let desc = description?;
    let trimmed = desc.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("optional free-form answer")
        || lower.starts_with("free-form answer")
        || trimmed == question_label.trim()
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn is_companion_other_id(choice_id: &str, candidate_id: &str) -> bool {
    let Some(suffix) = candidate_id.strip_prefix(choice_id) else {
        return false;
    };
    suffix.eq_ignore_ascii_case("_other")
        || suffix.eq_ignore_ascii_case("-other")
        || suffix.eq_ignore_ascii_case(".other")
        || suffix == "Other"
}

fn choice_accepts_companion_other(field: &QuestionField) -> bool {
    matches!(
        &field.kind,
        FieldKind::Choice {
            options,
            other: None,
            ..
        } if !options
            .iter()
            .any(|option| is_other_label(&option.value) || is_other_label(&option.label))
    )
}

fn is_optional_text_field(field: &QuestionField) -> bool {
    !field.required && matches!(field.kind, FieldKind::Text { .. })
}

fn merge_companion_other_fields(fields: &mut Vec<QuestionField>) {
    let len = fields.len();
    if len < 2 {
        return;
    }
    let mut paired_for_choice: Vec<Option<usize>> = vec![None; len];
    let mut consumed = vec![false; len];

    // Pass 1: pair optional text fields whose id matches `<choice_id>{_|-|.}other` or `<choice_id>Other`.
    for other_idx in 0..len {
        if !is_optional_text_field(&fields[other_idx]) {
            continue;
        }
        let target = (0..len).find(|&choice_idx| {
            choice_idx != other_idx
                && paired_for_choice[choice_idx].is_none()
                && choice_accepts_companion_other(&fields[choice_idx])
                && is_companion_other_id(&fields[choice_idx].id, &fields[other_idx].id)
        });
        if let Some(choice_idx) = target {
            paired_for_choice[choice_idx] = Some(other_idx);
            consumed[other_idx] = true;
        }
    }

    // Pass 2: pair an immediately following optional text field literally titled "Other" / "其他".
    for choice_idx in 0..len.saturating_sub(1) {
        let other_idx = choice_idx + 1;
        if consumed[choice_idx]
            || consumed[other_idx]
            || paired_for_choice[choice_idx].is_some()
            || !choice_accepts_companion_other(&fields[choice_idx])
            || !is_optional_text_field(&fields[other_idx])
            || !is_other_label(&fields[other_idx].label)
        {
            continue;
        }
        paired_for_choice[choice_idx] = Some(other_idx);
        consumed[other_idx] = true;
    }

    if !consumed.iter().any(|&flag| flag) {
        return;
    }

    let mut slots: Vec<Option<QuestionField>> = fields.drain(..).map(Some).collect();
    for choice_idx in 0..len {
        let Some(other_idx) = paired_for_choice[choice_idx] else {
            continue;
        };
        let Some(other_field) = slots[other_idx].take() else {
            continue;
        };
        let FieldKind::Text {
            secret,
            default,
            min,
            max,
            ..
        } = other_field.kind
        else {
            slots[other_idx] = Some(other_field);
            continue;
        };
        if let Some(QuestionField {
            label: question_label,
            kind: FieldKind::Choice { other, .. },
            ..
        }) = slots[choice_idx].as_mut()
        {
            let label = if is_other_label(&other_field.label) {
                t("Other", "其他").to_owned()
            } else {
                other_field.label
            };
            let description = clean_other_description(other_field.description, question_label);
            *other = Some(OtherOption {
                field_id: Some(other_field.id),
                label,
                description,
                secret,
                default,
                min,
                max,
            });
        }
    }
    fields.extend(slots.into_iter().flatten());
}

impl Question {
    /// Return a copy suitable for display without exposing secret defaults.
    pub fn redacted(&self) -> Self {
        let mut question = self.clone();
        for field in &mut question.fields {
            match &mut field.kind {
                FieldKind::Text {
                    secret: true,
                    default,
                    ..
                } => default.clear(),
                FieldKind::Choice {
                    other: Some(other), ..
                } if other.secret => other.default.clear(),
                _ => {}
            }
        }
        question
    }

    /// Map a form-mode elicitation schema. Fields the client cannot render are
    /// dropped; if a required one is dropped the question cannot be answered.
    pub fn from_schema(
        source: String,
        message: String,
        schema: &ElicitationSchema,
    ) -> Option<Self> {
        let required = schema.required.clone().unwrap_or_default();
        if required
            .iter()
            .any(|id| !schema.properties.contains_key(id))
        {
            return None;
        }
        let mut fields = Vec::with_capacity(schema.properties.len());
        for (id, property) in &schema.properties {
            let is_required = required.contains(id);
            let (title, description, kind) = match property {
                ElicitationPropertySchema::String(s) => {
                    let options: Vec<ChoiceOption> = if let Some(one_of) = &s.one_of {
                        one_of
                            .iter()
                            .map(|o| ChoiceOption {
                                value: o.value.clone(),
                                label: o.title.clone(),
                                description: non_empty(o.description.clone()),
                            })
                            .collect()
                    } else {
                        s.enum_values
                            .iter()
                            .flatten()
                            .map(|v| ChoiceOption {
                                value: v.clone(),
                                label: v.clone(),
                                description: None,
                            })
                            .collect()
                    };
                    let kind = if options.is_empty() {
                        FieldKind::Text {
                            secret: false,
                            default: s.default.clone().unwrap_or_default(),
                            min: s.min_length,
                            max: s.max_length,
                            note: false,
                        }
                    } else {
                        FieldKind::Choice {
                            options,
                            multiple: false,
                            other: None,
                            default: s.default.clone().into_iter().collect(),
                            min: None,
                            max: None,
                        }
                    };
                    (s.title.clone(), s.description.clone(), kind)
                }
                ElicitationPropertySchema::Number(n) => (
                    n.title.clone(),
                    n.description.clone(),
                    FieldKind::Number {
                        default: n.default,
                        min: n.minimum,
                        max: n.maximum,
                    },
                ),
                ElicitationPropertySchema::Integer(n) => (
                    n.title.clone(),
                    n.description.clone(),
                    FieldKind::Integer {
                        default: n.default,
                        min: n.minimum,
                        max: n.maximum,
                    },
                ),
                ElicitationPropertySchema::Boolean(b) => (
                    b.title.clone(),
                    b.description.clone(),
                    FieldKind::Toggle { default: b.default },
                ),
                ElicitationPropertySchema::Array(a) => {
                    let options = match &a.items {
                        MultiSelectItems::String(items) => items
                            .values
                            .iter()
                            .map(|v| ChoiceOption {
                                value: v.clone(),
                                label: v.clone(),
                                description: None,
                            })
                            .collect(),
                        MultiSelectItems::Titled(items) => items
                            .options
                            .iter()
                            .map(|o| ChoiceOption {
                                value: o.value.clone(),
                                label: o.title.clone(),
                                description: non_empty(o.description.clone()),
                            })
                            .collect(),
                        _ if is_required => return None,
                        _ => continue,
                    };
                    (
                        a.title.clone(),
                        a.description.clone(),
                        FieldKind::Choice {
                            options,
                            multiple: true,
                            other: None,
                            default: a.default.clone().unwrap_or_default(),
                            min: a.min_items,
                            max: a.max_items,
                        },
                    )
                }
                _ => {
                    if is_required {
                        return None;
                    }
                    continue;
                }
            };
            fields.push(QuestionField {
                id: id.clone(),
                label: non_empty(title).unwrap_or_else(|| id.clone()),
                description: non_empty(description),
                kind,
                required: is_required,
            });
        }
        merge_companion_other_fields(&mut fields);
        let message = non_empty(Some(message))
            .or_else(|| non_empty(schema.description.clone()))
            .or_else(|| non_empty(schema.title.clone()))
            .unwrap_or_default();
        Some(Self {
            source,
            message,
            fields,
        })
    }

    /// Map Codex `item/tool/requestUserInput` params.
    pub fn from_codex_user_input(params: &Value) -> Option<Self> {
        let questions = params.get("questions")?.as_array()?;
        let fields: Vec<QuestionField> = questions
            .iter()
            .filter_map(|q| {
                let id = q.get("id")?.as_str()?.to_owned();
                let text = |key: &str| q.get(key).and_then(Value::as_str).map(str::to_owned);
                let header = non_empty(text("header"));
                let question = non_empty(text("question"));
                let flag = |key: &str| q.get(key).and_then(Value::as_bool).unwrap_or(false);
                let options: Vec<ChoiceOption> = q
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|options| {
                        options
                            .iter()
                            .filter_map(|o| {
                                let label = o.get("label")?.as_str()?.to_owned();
                                Some(ChoiceOption {
                                    value: label.clone(),
                                    label,
                                    description: non_empty(
                                        o.get("description")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned),
                                    ),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let kind = if options.is_empty() {
                    FieldKind::Text {
                        secret: flag("isSecret"),
                        default: String::new(),
                        min: None,
                        max: None,
                        note: true,
                    }
                } else {
                    FieldKind::Choice {
                        options,
                        multiple: false,
                        other: flag("isOther").then(|| OtherOption {
                            field_id: None,
                            label: t("Other", "其他").to_owned(),
                            description: None,
                            secret: flag("isSecret"),
                            default: String::new(),
                            min: None,
                            max: None,
                        }),
                        default: Vec::new(),
                        min: None,
                        max: None,
                    }
                };
                let (label, description) = match (header, question) {
                    (Some(header), question) => (header, question),
                    (None, Some(question)) => (question, None),
                    (None, None) => (id.clone(), None),
                };
                Some(QuestionField {
                    id,
                    label,
                    description,
                    kind,
                    required: true,
                })
            })
            .collect();
        (!fields.is_empty()).then(|| Self {
            source: String::new(),
            message: String::new(),
            fields,
        })
    }

    /// Map Codex `mcpServer/elicitation/request` params in form mode.
    pub fn from_codex_mcp(params: &Value) -> Option<Self> {
        if params.get("mode").and_then(Value::as_str) != Some("form") {
            return None;
        }
        let schema: ElicitationSchema =
            serde_json::from_value(params.get("requestedSchema")?.clone()).ok()?;
        let source = params
            .get("serverName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let message = params
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Self::from_schema(source, message, &schema)
    }
}

impl AnswerValue {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Text(text) | Self::Note(text) => json!(text),
            Self::Integer(n) => json!(n),
            Self::Number(n) => json!(n),
            Self::Bool(b) => json!(b),
            Self::Many(values) => json!(values),
        }
    }

    fn to_strings(&self) -> Vec<String> {
        match self {
            Self::Text(text) => vec![text.clone()],
            Self::Note(text) => vec![format!("user_note: {text}")],
            Self::Integer(n) => vec![n.to_string()],
            Self::Number(n) => vec![n.to_string()],
            Self::Bool(b) => vec![b.to_string()],
            Self::Many(values) => values.clone(),
        }
    }
}

/// ACP `elicitation/create` accepted content.
pub fn acp_content(values: &[(String, AnswerValue)]) -> BTreeMap<String, ElicitationContentValue> {
    values
        .iter()
        .map(|(id, value)| {
            let value = match value {
                AnswerValue::Text(text) | AnswerValue::Note(text) => {
                    ElicitationContentValue::String(text.clone())
                }
                AnswerValue::Integer(n) => ElicitationContentValue::Integer(*n),
                AnswerValue::Number(n) => ElicitationContentValue::Number(*n),
                AnswerValue::Bool(b) => ElicitationContentValue::Boolean(*b),
                AnswerValue::Many(values) => ElicitationContentValue::StringArray(values.clone()),
            };
            (id.clone(), value)
        })
        .collect()
}

/// Codex `item/tool/requestUserInput` response. Skipping sends no answers.
pub fn codex_user_input_response(answer: &Answer) -> Value {
    let mut answers = Map::new();
    if let Answer::Submit(values) = answer {
        for (id, value) in values {
            answers.insert(id.clone(), json!({ "answers": value.to_strings() }));
        }
    }
    json!({ "answers": answers })
}

/// Codex `mcpServer/elicitation/request` response.
pub fn codex_mcp_response(answer: &Answer) -> Value {
    match answer {
        Answer::Submit(values) => {
            let content: Map<String, Value> = values
                .iter()
                .map(|(id, value)| (id.clone(), value.to_json()))
                .collect();
            json!({ "action": "accept", "content": content })
        }
        Answer::Decline => json!({ "action": "decline", "content": null }),
        Answer::Cancel => json!({ "action": "cancel", "content": null }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_codex_user_input_and_answers() {
        let params = json!({
            "itemId": "i", "threadId": "t", "turnId": "u", "isBlocking": true,
            "questions": [
                {"id": "db", "header": "数据库", "question": "用哪个数据库？", "isOther": true,
                 "options": [{"label": "Postgres", "description": "推荐"}, {"label": "SQLite", "description": ""}]},
                {"id": "token", "header": "", "question": "访问令牌", "isSecret": true}
            ]
        });
        let q = Question::from_codex_user_input(&params).unwrap();
        assert_eq!(q.fields.len(), 2);
        assert_eq!(q.fields[0].label, "数据库");
        assert_eq!(q.fields[0].description.as_deref(), Some("用哪个数据库？"));
        let FieldKind::Choice {
            options,
            other,
            multiple,
            ..
        } = &q.fields[0].kind
        else {
            panic!("choice expected");
        };
        assert_eq!(
            *other,
            Some(OtherOption {
                field_id: None,
                label: "Other".into(),
                description: None,
                secret: false,
                default: String::new(),
                min: None,
                max: None,
            })
        );
        assert!(!*multiple);
        assert_eq!(options[0].description.as_deref(), Some("推荐"));
        assert_eq!(options[1].description, None);
        assert_eq!(q.fields[1].label, "访问令牌");
        assert!(matches!(
            q.fields[1].kind,
            FieldKind::Text { secret: true, .. }
        ));

        let answer = q
            .answer_from_json(&json!({"db": "Postgres", "token": " abc "}))
            .unwrap();
        assert_eq!(
            codex_user_input_response(&answer),
            json!({"answers": {"db": {"answers": ["Postgres"]}, "token": {"answers": ["user_note: abc"]}}})
        );
        let custom = q
            .answer_from_json(&json!({"db": " MySQL ", "token": "abc"}))
            .unwrap();
        assert_eq!(
            codex_user_input_response(&custom)["answers"]["db"]["answers"],
            json!(["user_note: MySQL"])
        );
        assert!(
            q.answer_from_json(&json!({"db": "  ", "token": "abc"}))
                .is_err()
        );
        assert!(
            q.answer_from_json(&json!({"db": "SQLite", "token": "  "}))
                .is_err()
        );
        assert_eq!(
            codex_user_input_response(&Answer::Decline),
            json!({"answers": {}})
        );
    }

    #[test]
    fn maps_form_schema_fields() {
        let params = json!({
            "serverName": "deploy", "threadId": "t", "mode": "form", "message": "确认部署参数",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "env": {"type": "string", "title": "环境",
                            "oneOf": [{"const": "prod", "title": "生产"}, {"const": "dev", "title": "开发"}]},
                    "replicas": {"type": "integer", "title": "副本数", "default": 2},
                    "notify": {"type": "boolean", "title": "通知"},
                    "regions": {"type": "array", "items": {"type": "string", "enum": ["us", "eu"]}},
                    "note": {"type": "string"}
                },
                "required": ["env"]
            }
        });
        let q = Question::from_codex_mcp(&params).unwrap();
        assert_eq!(q.source, "deploy");
        assert_eq!(q.message, "确认部署参数");
        let env = q.fields.iter().find(|f| f.id == "env").unwrap();
        assert!(env.required);
        assert!(
            matches!(&env.kind, FieldKind::Choice { options, multiple: false, .. } if options[0].label == "生产")
        );
        let replicas = q.fields.iter().find(|f| f.id == "replicas").unwrap();
        assert!(matches!(
            replicas.kind,
            FieldKind::Integer {
                default: Some(2),
                ..
            }
        ));
        let regions = q.fields.iter().find(|f| f.id == "regions").unwrap();
        assert!(
            matches!(&regions.kind, FieldKind::Choice { multiple: true, options, .. } if options.len() == 2)
        );
        assert_eq!(
            q.fields.iter().find(|f| f.id == "note").unwrap().label,
            "note"
        );

        let answer = q
            .answer_from_json(&json!({
                "env": "prod", "replicas": 3, "regions": ["eu"], "notify": false
            }))
            .unwrap();
        assert_eq!(
            codex_mcp_response(&answer),
            json!({"action": "accept", "content": {"env": "prod", "replicas": 3, "regions": ["eu"], "notify": false}})
        );
        assert_eq!(codex_mcp_response(&Answer::Decline)["action"], "decline");
        assert!(Question::from_codex_mcp(&json!({"mode": "url", "url": "x"})).is_none());
    }

    #[test]
    fn validates_flat_answers_by_field_type_and_range() {
        let q = Question::from_codex_mcp(&json!({
            "mode": "form",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "env": {"type": "string", "oneOf": [{"const": "dev", "title": "开发"}]},
                    "name": {"type": "string", "minLength": 2, "maxLength": 3},
                    "count": {"type": "integer", "minimum": -1, "maximum": 2, "default": 1},
                    "ratio": {"type": "number", "minimum": 0, "maximum": 1},
                    "notify": {"type": "boolean", "default": true}
                },
                "required": ["name"]
            }
        }))
        .unwrap();
        let answer = q
            .answer_from_json(&json!({"name": "中文", "count": -1, "ratio": 1}))
            .unwrap();
        let Answer::Submit(entries) = answer else {
            panic!("submit expected")
        };
        assert_eq!(
            entries,
            vec![
                ("count".into(), AnswerValue::Integer(-1)),
                ("name".into(), AnswerValue::Text("中文".into())),
                ("ratio".into(), AnswerValue::Number(1.0)),
            ]
        );
        let answer = q
            .answer_from_json(&json!({"name": " 字 ", "count": 2, "ratio": 0.5}))
            .unwrap();
        assert_eq!(
            codex_mcp_response(&answer)["content"],
            json!({"name": " 字 ", "count": 2, "ratio": 0.5})
        );
        for invalid in [
            json!([]),
            json!({}),
            json!({"name": null}),
            json!({"name": ""}),
            json!({"name": "字"}),
            json!({"name": "abcd"}),
            json!({"name": "ab", "extra": 1}),
            json!({"name": "ab", "env": "开发"}),
            json!({"name": "ab", "env": ["dev"]}),
            json!({"name": "ab", "notify": "false"}),
            json!({"name": "ab", "count": 1.5}),
            json!({"name": "ab", "count": "1"}),
            json!({"name": "ab", "count": -2}),
            json!({"name": "ab", "count": 3}),
            json!({"name": "ab", "ratio": "0.5"}),
            json!({"name": "ab", "ratio": -0.1}),
            json!({"name": "ab", "ratio": 1.1}),
        ] {
            assert!(q.answer_from_json(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn validates_companion_answers_and_counts_them_in_multi_select() {
        let q = Question::from_codex_mcp(&json!({
            "mode": "form",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "db": {"type": "string", "enum": ["pg", "sqlite"]},
                    "db_other": {"type": "string", "minLength": 2, "maxLength": 3},
                    "zones": {"type": "array", "minItems": 2, "maxItems": 2,
                              "items": {"type": "string", "enum": ["us", "eu"]}},
                    "zones_other": {"type": "string"}
                },
                "required": ["db", "zones"]
            }
        }))
        .unwrap();
        let answer = q
            .answer_from_json(&json!({
                "db_other": " 自选 ", "zones": ["eu"], "zones_other": " asia "
            }))
            .unwrap();
        assert_eq!(
            codex_mcp_response(&answer)["content"],
            json!({
                "db_other": "自选", "zones": ["eu"], "zones_other": "asia"
            })
        );
        let answer = q
            .answer_from_json(&json!({"db": "pg", "zones": ["eu", "us"]}))
            .unwrap();
        assert_eq!(
            codex_mcp_response(&answer)["content"]["zones"],
            json!(["us", "eu"])
        );
        for invalid in [
            json!({"db": "pg", "db_other": "自选", "zones": ["us", "eu"]}),
            json!({"db": "自选", "zones": ["us", "eu"]}),
            json!({"db_other": "  ", "zones": ["us", "eu"]}),
            json!({"db_other": " a ", "zones": ["us", "eu"]}),
            json!({"db_other": "abcd", "zones": ["us", "eu"]}),
            json!({"db_other": false, "zones": ["us", "eu"]}),
            json!({"db": "pg", "zones": "us"}),
            json!({"db": "pg", "zones": []}),
            json!({"db": "pg", "zones": ["eu", 1]}),
            json!({"db": "pg", "zones": ["eu", "asia"]}),
            json!({"db": "pg", "zones": ["eu", "eu"]}),
            json!({"db": "pg", "zones": ["eu"]}),
            json!({"db": "pg", "zones_other": "asia"}),
            json!({"db": "pg", "zones": ["eu", "us"], "zones_other": "asia"}),
        ] {
            assert!(q.answer_from_json(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn redacts_only_secret_defaults_on_a_copy() {
        let mut q = Question::from_codex_user_input(&json!({"questions": [
            {"id": "token", "isSecret": true},
            {"id": "key", "isSecret": true, "isOther": true, "options": [{"label": "A"}]},
            {"id": "name"},
            {"id": "db", "isOther": true, "options": [{"label": "B"}]}
        ]}))
        .unwrap();
        let mut expected = q.clone();
        for (question, secret) in [(&mut q, "hidden"), (&mut expected, "")] {
            for field in &mut question.fields {
                let (private, default) = match &mut field.kind {
                    FieldKind::Text {
                        secret, default, ..
                    } => (*secret, default),
                    FieldKind::Choice {
                        other: Some(other), ..
                    } => (other.secret, &mut other.default),
                    _ => unreachable!(),
                };
                *default = if private { secret } else { "visible" }.into();
            }
        }
        let original = q.clone();
        assert_eq!(q.redacted(), expected);
        assert_eq!(q, original);
    }

    #[test]
    fn merges_companion_other_text_fields_into_choice_options() {
        let schema: ElicitationSchema = serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "q0": {
                    "type": "string",
                    "title": "布局样式",
                    "enum": ["方案 A", "方案 B"]
                },
                "q0_other": {
                    "type": "string",
                    "title": "Other",
                    "description": "Optional free-form answer to: 布局样式"
                },
                "q1": {
                    "type": "array",
                    "title": "时间格式",
                    "items": { "type": "string", "enum": ["01:06", "1分06秒"] }
                },
                "q1_other": {
                    "type": "string",
                    "title": "Other",
                    "description": "输入自定义格式"
                },
                "note": {
                    "type": "string",
                    "title": "备注"
                }
            }
        }))
        .unwrap();

        let q = Question::from_schema(String::new(), "The agent has 2 questions.".into(), &schema)
            .unwrap();
        assert_eq!(q.fields.len(), 3);
        let q0 = q.fields.iter().find(|f| f.id == "q0").unwrap();
        assert!(matches!(
            &q0.kind,
            FieldKind::Choice {
                multiple: false,
                other: Some(OtherOption {
                    field_id: Some(other_id),
                    label,
                    description: None,
                    ..
                }),
                ..
            } if other_id == "q0_other" && label == "Other"
        ));
        let q1 = q.fields.iter().find(|f| f.id == "q1").unwrap();
        assert!(matches!(
            &q1.kind,
            FieldKind::Choice {
                multiple: true,
                other: Some(OtherOption {
                    field_id: Some(other_id),
                    description: Some(desc),
                    ..
                }),
                ..
            } if other_id == "q1_other" && desc == "输入自定义格式"
        ));
        let note = q.fields.iter().find(|f| f.id == "note").unwrap();
        assert!(matches!(note.kind, FieldKind::Text { .. }));
        let answer = q
            .answer_from_json(&json!({"q1": [], "q1_other": " 66 秒 ", "note": ""}))
            .unwrap();
        assert_eq!(
            codex_mcp_response(&answer)["content"],
            json!({"q1_other": "66 秒"})
        );
    }

    #[test]
    fn pairs_non_adjacent_other_fields_by_id_and_adjacent_by_title() {
        let schema: ElicitationSchema = serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "q1": { "type": "string", "title": "问题 1", "enum": ["A", "B"] },
                "q10": { "type": "string", "title": "问题 10", "enum": ["X", "Y"] },
                "q10_other": { "type": "string", "title": "Other" },
                "q1_other": { "type": "string", "title": "Other" },
                "style": { "type": "string", "title": "风格", "enum": ["紧凑", "宽松"] },
                "style_custom": { "type": "string", "title": "Other" }
            }
        }))
        .unwrap();

        let q = Question::from_schema(String::new(), String::new(), &schema).unwrap();
        assert_eq!(q.fields.len(), 3);
        let other_id_of = |id: &str| {
            q.fields
                .iter()
                .find(|f| f.id == id)
                .and_then(|f| match &f.kind {
                    FieldKind::Choice {
                        other: Some(other), ..
                    } => other.field_id.as_deref(),
                    _ => None,
                })
        };
        assert_eq!(other_id_of("q1"), Some("q1_other"));
        assert_eq!(other_id_of("q10"), Some("q10_other"));
        assert_eq!(other_id_of("style"), Some("style_custom"));
    }
}
