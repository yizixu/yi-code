use crate::cli::ConfigPair;
use crate::i18n::t;
use crate::{
    agent::Agent,
    session_settings as settings,
    store::{
        Bot, Conversation, GroupMember, Library, PermissionMode, SavedConfigOption,
        SavedSessionConfig,
    },
};
use agent_client_protocol::v1::schema::{
    SessionConfigId, SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectOption, SessionConfigSelectOptions, SessionConfigValueId,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(PartialEq)]
pub struct SelectConfig {
    pub id: SessionConfigId,
    pub category: SessionConfigOptionCategory,
    pub current: SessionConfigValueId,
    pub choices: Vec<SessionConfigSelectOption>,
}

impl SelectConfig {
    pub fn current_name(&self) -> &str {
        self.choices
            .iter()
            .find(|c| c.value == self.current)
            .map_or(self.current.0.as_ref(), |c| c.name.as_str())
    }

    pub fn from_category(
        config: &[SessionConfigOption],
        category: SessionConfigOptionCategory,
    ) -> Option<Arc<Self>> {
        config.iter().find_map(|option| {
            if option.category != Some(category.clone()) {
                return None;
            }
            let SessionConfigKind::Select(select) = &option.kind else {
                return None;
            };
            let choices = match &select.options {
                SessionConfigSelectOptions::Ungrouped(choices) => choices.clone(),
                SessionConfigSelectOptions::Grouped(groups) => {
                    groups.iter().flat_map(|g| g.options.clone()).collect()
                }
                _ => return None,
            };
            if category == SessionConfigOptionCategory::Model
                && select.current_value.0.is_empty()
                && choices.is_empty()
            {
                return None;
            }
            Some(Arc::new(Self {
                id: option.id.clone(),
                category: category.clone(),
                current: select.current_value.clone(),
                choices,
            }))
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefaultConfigStep {
    Saved {
        category: SessionConfigOptionCategory,
        id: SessionConfigId,
        value: SessionConfigValueId,
    },
    Model(String),
    ThoughtLevel(settings::DefaultThoughtLevel),
    Fast(bool),
    FullAccess,
}

impl DefaultConfigStep {
    pub fn category(&self) -> SessionConfigOptionCategory {
        match self {
            Self::Saved { category, .. } => category.clone(),
            Self::Model(_) => SessionConfigOptionCategory::Model,
            Self::ThoughtLevel(_) => SessionConfigOptionCategory::ThoughtLevel,
            Self::Fast(_) => SessionConfigOptionCategory::Speed,
            Self::FullAccess => SessionConfigOptionCategory::Mode,
        }
    }

    pub fn selection(
        &self,
        chat: &Config,
        supports_fallback_model: bool,
    ) -> Option<(SessionConfigId, SessionConfigValueId)> {
        let (slot, value) = match self {
            Self::Saved {
                category,
                id,
                value,
            } => {
                let slot = match category {
                    SessionConfigOptionCategory::Model => {
                        let Some(slot) = chat.models.as_ref() else {
                            if !supports_fallback_model {
                                return None;
                            }
                            let trimmed = value.0.trim();
                            return (!trimmed.is_empty()).then(|| {
                                let key = if id.0.trim().is_empty() {
                                    SessionConfigId::new("model")
                                } else {
                                    id.clone()
                                };
                                (key, SessionConfigValueId::new(trimmed))
                            });
                        };
                        slot
                    }
                    SessionConfigOptionCategory::ThoughtLevel => chat.thoughts.as_ref()?,
                    SessionConfigOptionCategory::Speed => chat.speeds.as_ref()?,
                    _ => return None,
                };
                let choice = slot
                    .choices
                    .iter()
                    .find(|c| c.value == *value)
                    .or_else(|| {
                        slot.choices
                            .iter()
                            .find(|c| c.value.0.eq_ignore_ascii_case(value.0.as_ref()))
                    })?;
                (slot, choice.value.clone())
            }
            Self::Model(target) => {
                let Some(slot) = chat.models.as_ref() else {
                    if !supports_fallback_model {
                        return None;
                    }
                    let target = target.trim();
                    return (!target.is_empty()).then(|| {
                        (
                            SessionConfigId::new("model"),
                            SessionConfigValueId::new(target),
                        )
                    });
                };
                let choice = slot
                    .choices
                    .iter()
                    .find(|c| c.value.0.eq_ignore_ascii_case(target))
                    .or_else(|| {
                        slot.choices
                            .iter()
                            .find(|c| c.name.eq_ignore_ascii_case(target))
                    })?;
                (slot, choice.value.clone())
            }
            Self::ThoughtLevel(level) => {
                let slot = chat.thoughts.as_ref()?;
                (slot, level.match_choice(&slot.choices)?)
            }
            Self::Fast(fast) => {
                let slot = chat.speeds.as_ref()?;
                (slot, slot.speed_value(*fast)?)
            }
            Self::FullAccess => {
                let slot = chat.modes.as_ref()?;
                let value = settings::match_full_access_choice(&slot.choices)?;
                return Some((slot.id.clone(), value));
            }
        };
        (slot.current != value).then(|| (slot.id.clone(), value))
    }
}

impl SelectConfig {
    pub fn speed_value(&self, fast: bool) -> Option<SessionConfigValueId> {
        let values = if fast {
            ["priority", "fast"]
        } else {
            ["default", "standard"]
        };
        values.iter().find_map(|value| {
            self.choices
                .iter()
                .find(|c| c.value.0.eq_ignore_ascii_case(value))
                .map(|c| c.value.clone())
        })
    }
}

pub fn default_steps(
    agent: Agent,
    defaults: &settings::ChatDefaults,
    bot: Option<&Bot>,
    has_saved_mode: bool,
) -> VecDeque<DefaultConfigStep> {
    default_steps_for_member(agent, defaults, bot, None, has_saved_mode)
}

pub fn default_steps_for_member(
    agent: Agent,
    defaults: &settings::ChatDefaults,
    bot: Option<&Bot>,
    member: Option<&GroupMember>,
    has_saved_mode: bool,
) -> VecDeque<DefaultConfigStep> {
    let mut steps = VecDeque::new();
    let member_model = member
        .and_then(|m| m.model.as_deref())
        .map(str::trim)
        .filter(|m| !m.is_empty());
    if let Some(model) = member_model
        .or_else(|| {
            bot.filter(|bot| bot.agent == agent)
                .and_then(|b| b.defaults.model.as_deref())
        })
        .or_else(|| defaults.default_model(agent))
    {
        steps.push_back(DefaultConfigStep::Model(model.to_owned()));
    }
    let effort = member
        .map(|m| m.effort)
        .filter(|level| *level != settings::DefaultThoughtLevel::Auto)
        .or_else(|| {
            bot.map(|b| b.defaults.effort)
                .filter(|level| *level != settings::DefaultThoughtLevel::Auto)
        })
        .unwrap_or(defaults.default_thought_level);
    if effort != settings::DefaultThoughtLevel::Auto {
        steps.push_back(DefaultConfigStep::ThoughtLevel(effort));
    }
    if let Some(fast) = member.and_then(|m| m.fast).or_else(|| {
        bot.filter(|b| b.agent == agent)
            .and_then(|b| b.defaults.fast)
    }) {
        steps.push_back(DefaultConfigStep::Fast(fast));
    }
    if !has_saved_mode && (bot.is_some() || member.is_some() || defaults.default_full_access) {
        steps.push_back(DefaultConfigStep::FullAccess);
    }
    steps
}

pub fn is_permission_key(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "permission" | "permission_mode" | "mode"
    )
}

pub fn config_options_json(config: &[SessionConfigOption]) -> Value {
    Config::new(config).snapshot()
}

#[derive(Default)]
pub struct Config {
    pub models: Option<Arc<SelectConfig>>,
    pub thoughts: Option<Arc<SelectConfig>>,
    pub speeds: Option<Arc<SelectConfig>>,
    pub modes: Option<Arc<SelectConfig>>,
}

pub struct Change {
    pub id: SessionConfigId,
    pub value: SessionConfigValueId,
    pub category: SessionConfigOptionCategory,
}

impl Change {
    pub fn mode(&self) -> Option<PermissionMode> {
        (self.category == SessionConfigOptionCategory::Mode).then(|| PermissionMode {
            id: self.id.clone(),
            value: self.value.clone(),
        })
    }

    pub fn input(self) -> yi_session::Input {
        yi_session::Input::SetConfig(self.id, self.value, self.category)
    }
}

impl Config {
    pub fn revision_after(&self, previous: &Self, revision: u64) -> u64 {
        // A chat can be replaced between watch ticks, so revisions span connections.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let visible = [&self.models, &self.thoughts, &self.speeds, &self.modes];
        if visible.iter().all(|slot| slot.is_none()) {
            0
        } else if visible
            == [
                &previous.models,
                &previous.thoughts,
                &previous.speeds,
                &previous.modes,
            ]
        {
            revision
        } else {
            NEXT.fetch_add(1, Ordering::Relaxed)
        }
    }

    pub fn new(config: &[SessionConfigOption]) -> Self {
        Self {
            models: SelectConfig::from_category(config, SessionConfigOptionCategory::Model),
            thoughts: SelectConfig::from_category(
                config,
                SessionConfigOptionCategory::ThoughtLevel,
            ),
            speeds: SelectConfig::from_category(config, SessionConfigOptionCategory::Speed),
            modes: SelectConfig::from_category(config, SessionConfigOptionCategory::Mode),
        }
    }
    pub fn next_default(
        &self,
        steps: &mut VecDeque<DefaultConfigStep>,
        explicit: Option<&VecDeque<ConfigPair>>,
        model_supported: bool,
    ) -> Option<Change> {
        let has_explicit = |category: &SessionConfigOptionCategory| {
            explicit.is_some_and(|pairs| {
                pairs.iter().any(|pair| {
                    self.resolve(&pair.key)
                        .is_ok_and(|slot| &slot.category == category)
                })
            })
        };
        while let Some(step) = steps.front() {
            let category = step.category();
            if has_explicit(&category) {
                steps.pop_front();
                continue;
            }
            // A model switch can replace the choices for effort and speed.
            if matches!(
                category,
                SessionConfigOptionCategory::ThoughtLevel | SessionConfigOptionCategory::Speed
            ) && has_explicit(&SessionConfigOptionCategory::Model)
            {
                return None;
            }
            let step = steps.pop_front()?;
            if let Some((id, value)) = step.selection(self, model_supported) {
                return Some(Change {
                    id,
                    value,
                    category,
                });
            }
        }
        None
    }

    pub fn change(&self, pair: &ConfigPair, sender: Option<&str>) -> Result<Option<Change>> {
        let slot = self.resolve(&pair.key)?;
        let choice = resolve_choice(slot, &pair.value)?;
        if slot.category == SessionConfigOptionCategory::Mode && sender.is_some() {
            bail!(t(
                "Switching permission mode must be performed by the user in the app or a regular terminal",
                "切换权限模式由用户在应用或普通终端中执行"
            ));
        }
        Ok((slot.current != choice.value).then(|| Change {
            id: slot.id.clone(),
            value: choice.value.clone(),
            category: slot.category.clone(),
        }))
    }

    pub fn snapshot(&self) -> Value {
        json!(
            [&self.models, &self.thoughts, &self.speeds, &self.modes]
                .into_iter()
                .flatten()
                .map(select_config_json)
                .collect::<Vec<_>>()
        )
    }

    pub fn saved_session_config(
        &self,
        fallback_model: Option<&SavedConfigOption>,
    ) -> SavedSessionConfig {
        let from_slot = |slot: &Option<Arc<SelectConfig>>| {
            slot.as_ref()
                .filter(|s| !s.current.0.trim().is_empty())
                .map(|s| SavedConfigOption {
                    id: s.id.clone(),
                    value: s.current.clone(),
                })
        };
        SavedSessionConfig {
            model: from_slot(&self.models).or_else(|| {
                fallback_model
                    .filter(|m| !m.value.0.trim().is_empty())
                    .cloned()
            }),
            thought_level: from_slot(&self.thoughts),
            speed: from_slot(&self.speeds),
        }
    }
}

impl SavedSessionConfig {
    pub fn restore_steps(&self) -> VecDeque<DefaultConfigStep> {
        let mut steps = VecDeque::new();
        if let Some(opt) = &self.model {
            steps.push_back(DefaultConfigStep::Saved {
                category: SessionConfigOptionCategory::Model,
                id: opt.id.clone(),
                value: opt.value.clone(),
            });
        }
        if let Some(opt) = &self.thought_level {
            steps.push_back(DefaultConfigStep::Saved {
                category: SessionConfigOptionCategory::ThoughtLevel,
                id: opt.id.clone(),
                value: opt.value.clone(),
            });
        }
        if let Some(opt) = &self.speed {
            steps.push_back(DefaultConfigStep::Saved {
                category: SessionConfigOptionCategory::Speed,
                id: opt.id.clone(),
                value: opt.value.clone(),
            });
        }
        steps
    }
}

impl Config {
    pub fn resolve(&self, key: &str) -> Result<&Arc<SelectConfig>> {
        let trimmed = key.trim();
        let slots = [&self.models, &self.thoughts, &self.speeds, &self.modes];
        if let Some(slot) = slots
            .into_iter()
            .flatten()
            .find(|config| config.id.0.as_ref() == trimmed)
        {
            return Ok(slot);
        }
        if let Some(slot) = slots
            .into_iter()
            .flatten()
            .find(|config| config.id.0.eq_ignore_ascii_case(trimmed))
        {
            return Ok(slot);
        }
        let alias_slot = match trimmed.to_ascii_lowercase().as_str() {
            "model" => self.models.as_ref(),
            "effort" | "thought" | "thought_level" | "reasoning" | "reasoning_effort" => {
                self.thoughts.as_ref()
            }
            "speed" | "tier" | "service_tier" => self.speeds.as_ref(),
            "permission" | "permission_mode" | "mode" => self.modes.as_ref(),
            _ => None,
        };
        if let Some(slot) = alias_slot {
            return Ok(slot);
        }
        let available: Vec<&str> = slots
            .into_iter()
            .flatten()
            .map(|config| config.id.0.as_ref())
            .collect();
        if available.is_empty() {
            bail!(t(
                "No configurable options are available for this session",
                "当前会话没有可配置的选项"
            ));
        }
        let available = available.join(", ");
        bail!(crate::tf!(
            "Option \"{trimmed}\" is not available for this session; available options: {available}",
            "当前会话没有选项 \"{trimmed}\"；可用选项：{available}"
        ));
    }
}

fn select_config_json(config: &Arc<SelectConfig>) -> Value {
    json!({
        "key": config.id.0,
        "current": config.current.0,
        "category": config.category,
        "options": config
            .choices
            .iter()
            .map(|choice| json!({"value": choice.value.0, "label": choice.name}))
            .collect::<Vec<_>>(),
    })
}

fn format_choices(choices: &[&SessionConfigSelectOption]) -> String {
    choices
        .iter()
        .map(|choice| {
            if choice.name == choice.value.0.as_ref() {
                choice.value.0.to_string()
            } else {
                format!("{} ({})", choice.value.0, choice.name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn tokenize_query(input: &str) -> Vec<String> {
    input
        .split(|c: char| !(c.is_alphanumeric() || c == '.'))
        .filter(|part| !part.is_empty())
        .map(|part| part.to_lowercase())
        .collect()
}

pub fn resolve_choice<'a>(
    config: &'a SelectConfig,
    query: &str,
) -> Result<&'a SessionConfigSelectOption> {
    let trimmed = query.trim();
    if let Some(exact) = config
        .choices
        .iter()
        .find(|choice| choice.value.0.as_ref() == trimmed)
    {
        return Ok(exact);
    }
    let ci_exact: Vec<&SessionConfigSelectOption> = config
        .choices
        .iter()
        .filter(|choice| {
            choice.value.0.eq_ignore_ascii_case(trimmed)
                || choice.name.eq_ignore_ascii_case(trimmed)
        })
        .collect();
    if ci_exact.len() == 1 {
        return Ok(ci_exact[0]);
    }
    let tokens = tokenize_query(trimmed);
    if !tokens.is_empty() {
        let matched: Vec<&SessionConfigSelectOption> = config
            .choices
            .iter()
            .filter(|choice| {
                let haystack = format!("{} {}", choice.value.0, choice.name).to_lowercase();
                let compact = haystack.replace(['/', '-', '_', '·', ' '], "");
                tokens
                    .iter()
                    .all(|token| haystack.contains(token) || compact.contains(token))
            })
            .collect();
        if matched.len() == 1 {
            return Ok(matched[0]);
        }
        if matched.len() > 1 {
            let option_id = &config.id.0;
            let candidates = format_choices(&matched);
            bail!(crate::tf!(
                "Value \"{trimmed}\" for option \"{option_id}\" matched multiple candidates: {candidates}",
                "选项 \"{option_id}\" 的值 \"{trimmed}\" 匹配到多个候选：{candidates}"
            ));
        }
    }
    let all: Vec<&SessionConfigSelectOption> = config.choices.iter().collect();
    let option_id = &config.id.0;
    let options = format_choices(&all);
    bail!(crate::tf!(
        "Value \"{trimmed}\" is not valid for option \"{option_id}\"; valid values: {options}",
        "选项 \"{option_id}\" 的值 \"{trimmed}\" 不可用；可选值：{options}"
    ));
}

pub fn worker_task(
    library: &Library,
    task: &Conversation,
    defaults: &settings::ChatDefaults,
) -> Conversation {
    let mut task = task.clone();
    let has_bot = task
        .bot_id
        .is_some_and(|id| library.global_bot(id).is_some());
    if task.agent == Agent::AntigravityChat
        && task.permission_mode.is_none()
        && (task.is_group_member()
            || (task.acp.is_none() && (has_bot || defaults.default_full_access)))
    {
        task.permission_mode = Some(PermissionMode {
            id: SessionConfigId::new("mode"),
            value: SessionConfigValueId::new(crate::acp::ANTIGRAVITY_FULL_ACCESS),
        });
    }
    task
}

pub fn snapshot_has_model(snapshot: &Value) -> bool {
    snapshot.as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item.get("category").and_then(Value::as_str) == Some("model"))
    })
}

pub fn provider_config(
    library: &Library,
    agent: Agent,
    cached: Option<&Value>,
    live: impl Fn(&str) -> Option<Value>,
) -> Option<Value> {
    let mut fallback = None;
    for task in library
        .sessions()
        .filter(|task| !task.archived && task.agent == agent)
    {
        if let Some(snapshot) = live(&task.slug)
            && snapshot.as_array().is_some_and(|items| !items.is_empty())
        {
            if snapshot_has_model(&snapshot) {
                return Some(snapshot);
            }
            fallback.get_or_insert(snapshot);
        }
    }
    if let Some(cached) = cached
        && snapshot_has_model(cached)
    {
        return Some(cached.clone());
    }
    fallback.or_else(|| cached.cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_revision_tracks_current_values_and_choice_only_updates() {
        let empty = Config::default();
        assert_eq!(empty.revision_after(&empty, 0), 0);
        for category in [
            SessionConfigOptionCategory::Model,
            SessionConfigOptionCategory::ThoughtLevel,
            SessionConfigOptionCategory::Speed,
            SessionConfigOptionCategory::Mode,
        ] {
            let directory = |current: &str, label: &str| {
                Config::new(&[SessionConfigOption::select(
                    "slot",
                    "Slot",
                    current.to_owned(),
                    vec![
                        SessionConfigSelectOption::new("a", "A"),
                        SessionConfigSelectOption::new("b", label.to_owned()),
                    ],
                )
                .category(category.clone())])
            };
            let initial = directory("a", "B");
            let first = initial.revision_after(&empty, 0);
            assert_ne!(first, 0);
            assert_eq!(directory("a", "B").revision_after(&initial, first), first);

            let renamed = directory("a", "New label");
            let second = renamed.revision_after(&initial, first);
            assert_ne!(second, first);
            let switched = directory("b", "New label");
            let third = switched.revision_after(&renamed, second);
            assert_ne!(third, second);
            assert_eq!(empty.revision_after(&switched, third), 0);
            assert_ne!(initial.revision_after(&empty, 0), first);
        }
    }

    #[test]
    fn default_steps_for_member_prioritizes_member_over_bot_and_global_defaults() {
        use crate::store::{Bot, BotDefaults, DefaultThoughtLevel};
        use uuid::Uuid;

        let mut defaults = settings::ChatDefaults::default();
        defaults.default_models.insert(
            settings::provider_config_key(Agent::AntigravityChat).into(),
            "global-model".into(),
        );
        defaults.default_thought_level = DefaultThoughtLevel::Low;

        let bot = Bot {
            id: Uuid::new_v4(),
            name: "Reviewer".into(),
            agent: Agent::AntigravityChat,
            prompt: String::new(),
            defaults: BotDefaults {
                model: Some("bot-model".into()),
                effort: DefaultThoughtLevel::Medium,
                fast: Some(false),
                extensions: Default::default(),
            },
            avatar: None,
        };

        let mut member = GroupMember::new("group-member-1".into(), "Reviewer".into());
        member.model = Some("member-model".into());
        member.effort = DefaultThoughtLevel::High;
        member.fast = Some(true);

        let steps: Vec<_> = default_steps_for_member(
            Agent::AntigravityChat,
            &defaults,
            Some(&bot),
            Some(&member),
            false,
        )
        .into_iter()
        .collect();
        assert_eq!(
            steps,
            vec![
                DefaultConfigStep::Model("member-model".into()),
                DefaultConfigStep::ThoughtLevel(DefaultThoughtLevel::High),
                DefaultConfigStep::Fast(true),
                DefaultConfigStep::FullAccess,
            ]
        );

        // Native agent member (no Bot) with partial override inherits global defaults for unset fields.
        let mut native_member = GroupMember::new("group-member-2".into(), "Antigravity".into());
        native_member.effort = DefaultThoughtLevel::XHigh;
        let native_steps: Vec<_> = default_steps_for_member(
            Agent::AntigravityChat,
            &defaults,
            None,
            Some(&native_member),
            true,
        )
        .into_iter()
        .collect();
        assert_eq!(
            native_steps,
            vec![
                DefaultConfigStep::Model("global-model".into()),
                DefaultConfigStep::ThoughtLevel(DefaultThoughtLevel::XHigh),
            ]
        );

        let native_full_access: Vec<_> = default_steps_for_member(
            Agent::AntigravityChat,
            &defaults,
            None,
            Some(&native_member),
            false,
        )
        .into_iter()
        .collect();
        assert_eq!(
            native_full_access,
            vec![
                DefaultConfigStep::Model("global-model".into()),
                DefaultConfigStep::ThoughtLevel(DefaultThoughtLevel::XHigh),
                DefaultConfigStep::FullAccess,
            ]
        );
    }

    #[test]
    fn saved_session_config_roundtrips_and_restores_sequentially_across_model_switch() {
        let model_b_config = Config::new(&[
            SessionConfigOption::select(
                "model",
                "Model",
                "gpt-6.4-pro",
                vec![
                    SessionConfigSelectOption::new("gpt-6.3-std", "GPT 6.3 Std"),
                    SessionConfigSelectOption::new("gpt-6.4-pro", "GPT 6.4 Pro"),
                ],
            )
            .category(SessionConfigOptionCategory::Model),
            SessionConfigOption::select(
                "reasoning_effort",
                "Effort",
                "xhigh",
                vec![
                    SessionConfigSelectOption::new("medium", "Medium"),
                    SessionConfigSelectOption::new("high", "High"),
                    SessionConfigSelectOption::new("xhigh", "XHigh"),
                ],
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
            SessionConfigOption::select(
                "service_tier",
                "Speed",
                "fast",
                vec![
                    SessionConfigSelectOption::new("default", "Standard"),
                    SessionConfigSelectOption::new("fast", "Fast"),
                ],
            )
            .category(SessionConfigOptionCategory::Speed),
        ]);

        let saved = model_b_config.saved_session_config(None);
        assert_eq!(
            saved.model.as_ref().map(|m| m.value.0.as_ref()),
            Some("gpt-6.4-pro")
        );
        assert_eq!(
            saved.thought_level.as_ref().map(|t| t.value.0.as_ref()),
            Some("xhigh")
        );
        assert_eq!(
            saved.speed.as_ref().map(|s| s.value.0.as_ref()),
            Some("fast")
        );

        // Simulate restart where runtime initially boots on default model without xhigh or speed.
        let initial_after_restart = Config::new(&[
            SessionConfigOption::select(
                "model",
                "Model",
                "gpt-6.3-std",
                vec![
                    SessionConfigSelectOption::new("gpt-6.3-std", "GPT 6.3 Std"),
                    SessionConfigSelectOption::new("gpt-6.4-pro", "GPT 6.4 Pro"),
                ],
            )
            .category(SessionConfigOptionCategory::Model),
            SessionConfigOption::select(
                "reasoning_effort",
                "Effort",
                "medium",
                vec![SessionConfigSelectOption::new("medium", "Medium")],
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        ]);

        let mut steps = saved.restore_steps();
        let first = initial_after_restart
            .next_default(&mut steps, None, true)
            .expect("model restore step should fire first");
        assert_eq!(first.category, SessionConfigOptionCategory::Model);
        assert_eq!(first.id.0.as_ref(), "model");
        assert_eq!(first.value.0.as_ref(), "gpt-6.4-pro");

        // After model switch settles, xhigh and fast choices become available.
        let after_model_switch = Config::new(&[
            SessionConfigOption::select(
                "model",
                "Model",
                "gpt-6.4-pro",
                vec![
                    SessionConfigSelectOption::new("gpt-6.3-std", "GPT 6.3 Std"),
                    SessionConfigSelectOption::new("gpt-6.4-pro", "GPT 6.4 Pro"),
                ],
            )
            .category(SessionConfigOptionCategory::Model),
            SessionConfigOption::select(
                "reasoning_effort",
                "Effort",
                "medium",
                vec![
                    SessionConfigSelectOption::new("medium", "Medium"),
                    SessionConfigSelectOption::new("xhigh", "XHigh"),
                ],
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
            SessionConfigOption::select(
                "service_tier",
                "Speed",
                "default",
                vec![
                    SessionConfigSelectOption::new("default", "Standard"),
                    SessionConfigSelectOption::new("fast", "Fast"),
                ],
            )
            .category(SessionConfigOptionCategory::Speed),
        ]);

        let second = after_model_switch
            .next_default(&mut steps, None, true)
            .expect("thought level restore step should fire second");
        assert_eq!(second.category, SessionConfigOptionCategory::ThoughtLevel);
        assert_eq!(second.value.0.as_ref(), "xhigh");

        let third = after_model_switch
            .next_default(&mut steps, None, true)
            .expect("speed restore step should fire third");
        assert_eq!(third.category, SessionConfigOptionCategory::Speed);
        assert_eq!(third.value.0.as_ref(), "fast");
        assert!(steps.is_empty());

        // Fallback model mode (runtime omits models slot) also roundtrips and produces SetConfig.
        let fallback_opt = SavedConfigOption {
            id: SessionConfigId::new("model"),
            value: SessionConfigValueId::new("gemini-4-carbon"),
        };
        let empty_cfg = Config::default();
        let saved_fb = empty_cfg.saved_session_config(Some(&fallback_opt));
        assert_eq!(saved_fb.model.as_ref(), Some(&fallback_opt));
        let mut fb_steps = saved_fb.restore_steps();
        let fb_change = empty_cfg
            .next_default(&mut fb_steps, None, true)
            .expect("fallback model should restore when supported");
        assert_eq!(fb_change.id.0.as_ref(), "model");
        assert_eq!(fb_change.value.0.as_ref(), "gemini-4-carbon");
    }
}
