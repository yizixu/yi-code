use crate::agent::Agent;
use crate::i18n::t;
pub use crate::store::DefaultThoughtLevel;
use agent_client_protocol::v1::schema::{SessionConfigSelectOption, SessionConfigValueId};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct SessionSettings {
    pub providers: ProviderPreferences,
    pub chat_defaults: ChatDefaults,
}

impl SessionSettings {
    /// 独立宿主只写自己负责的字段，保留外观、面板与更新设置。
    pub(crate) fn save_section(
        dir: &Path,
        key: &str,
        value: &impl Serialize,
    ) -> anyhow::Result<()> {
        let path = dir.join("settings.json");
        let mut settings: serde_json::Map<String, serde_json::Value> = if path.try_exists()? {
            crate::command::read_json(&path)?
        } else {
            Default::default()
        };
        settings.insert(key.to_owned(), serde_json::to_value(value)?);
        yi_session::storage::save_json(dir, "settings.json", &settings)
    }

    pub(crate) fn command(
        &mut self,
        dir: &Path,
        action: crate::cli::Settings,
        sender: Option<&str>,
    ) -> anyhow::Result<serde_json::Value> {
        if let crate::cli::Settings::Set { key, value } = action {
            let mut next = self.chat_defaults.clone();
            next.update(
                &key,
                serde_json::from_str(&value).unwrap_or(serde_json::Value::String(value)),
                sender,
            )?;
            Self::save_section(dir, "chat_defaults", &next)?;
            self.chat_defaults = next;
        }
        Ok(serde_json::json!({"chat_defaults": self.chat_defaults}))
    }

    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join("settings.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        crate::command::read_json(&path)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
pub struct ProviderPreferences {
    codex: bool,
    antigravity: bool,
    opencode: bool,
    codebuddy: bool,
    pi: bool,
}

impl Default for ProviderPreferences {
    fn default() -> Self {
        Self {
            codex: true,
            antigravity: true,
            opencode: true,
            codebuddy: true,
            pi: true,
        }
    }
}

impl ProviderPreferences {
    pub fn enabled(&self, agent: Agent) -> bool {
        match agent {
            Agent::CodexChat => self.codex,
            Agent::AntigravityChat => self.antigravity,
            Agent::OpenCodeChat => self.opencode,
            Agent::CodeBuddyChat => self.codebuddy,
            Agent::PiChat => self.pi,
        }
    }

    pub fn set_enabled(&mut self, agent: Agent, enabled: bool) {
        match agent {
            Agent::CodexChat => self.codex = enabled,
            Agent::AntigravityChat => self.antigravity = enabled,
            Agent::OpenCodeChat => self.opencode = enabled,
            Agent::CodeBuddyChat => self.codebuddy = enabled,
            Agent::PiChat => self.pi = enabled,
        }
    }
}

pub fn provider_config_key(agent: Agent) -> &'static str {
    match agent {
        Agent::AntigravityChat => "antigravity",
        Agent::CodexChat => "codex",
        Agent::OpenCodeChat => "opencode",
        Agent::CodeBuddyChat => "codebuddy",
        Agent::PiChat => "pi",
    }
}

impl DefaultThoughtLevel {
    pub fn match_choice(
        self,
        choices: &[SessionConfigSelectOption],
    ) -> Option<SessionConfigValueId> {
        let candidates: &[&str] = match self {
            Self::Auto => return None,
            Self::None => &["none", "off", "disabled", "minimal", "low"],
            Self::Minimal => &["minimal", "low", "none"],
            Self::Low => &["low", "minimal", "medium"],
            Self::Medium => &["medium", "default", "high", "low"],
            Self::High => &["high", "xhigh", "max", "medium"],
            Self::XHigh => &["xhigh", "max", "ultra", "high"],
        };
        match_config_choice(choices, candidates)
    }
}

pub fn match_full_access_choice(
    choices: &[SessionConfigSelectOption],
) -> Option<SessionConfigValueId> {
    const CANDIDATES: &[&str] = &[
        "full-access",
        "full_access",
        "bypasspermissions",
        "bypass_permissions",
        "bypass",
        "yolo",
        "auto",
    ];
    match_config_choice(choices, CANDIDATES)
}

fn match_config_choice(
    choices: &[SessionConfigSelectOption],
    candidates: &[&str],
) -> Option<SessionConfigValueId> {
    candidates.iter().find_map(|target| {
        choices
            .iter()
            .find(|choice| choice.value.0.eq_ignore_ascii_case(target))
            .map(|choice| choice.value.clone())
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ChatDefaults {
    pub default_full_access: bool,
    pub default_thought_level: DefaultThoughtLevel,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub default_models: BTreeMap<String, String>,
}

impl ChatDefaults {
    pub fn update(
        &mut self,
        key: &str,
        value: serde_json::Value,
        sender: Option<&str>,
    ) -> anyhow::Result<()> {
        match key {
            "default_full_access" => {
                crate::bot_commands::require_terminal_user(
                    sender,
                    t(
                        "Changing default permissions for new sessions",
                        "修改新会话默认权限",
                    ),
                )?;
                self.default_full_access = serde_json::from_value(value)?;
            }
            "default_thought_level" => self.default_thought_level = serde_json::from_value(value)?,
            "default_models" => self.default_models = serde_json::from_value(value)?,
            _ => anyhow::bail!(crate::tf!(
                "Setting is not supported by the standalone engine: {key}",
                "独立引擎不支持设置项：{key}"
            )),
        }
        Ok(())
    }

    pub fn default_model(&self, agent: Agent) -> Option<&str> {
        self.default_models
            .get(provider_config_key(agent))
            .map(String::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    pub fn set_default_model(&mut self, agent: Agent, value: Option<String>) {
        let key = provider_config_key(agent).to_owned();
        match value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
            Some(v) => {
                self.default_models.insert(key, v);
            }
            None => {
                self.default_models.remove(&key);
            }
        }
    }
}
