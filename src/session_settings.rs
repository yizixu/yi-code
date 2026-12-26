use crate::agent::Agent;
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
