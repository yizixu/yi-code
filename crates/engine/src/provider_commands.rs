use crate::{agent::Agent, bot_commands::require_terminal_user, cli::ProviderName, i18n::t};
use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

pub fn set_enabled(
    sender: Option<&str>,
    agent: ProviderName,
    enabled: bool,
    save: impl FnOnce(Agent, bool) -> Result<()>,
) -> Result<Value> {
    require_terminal_user(sender, t("Changing provider status", "修改供应商状态"))?;
    save(agent.into(), enabled)?;
    Ok(json!({"enabled": enabled}))
}

#[derive(Default, Serialize)]
pub struct ProviderListEntry<'a> {
    pub agent: &'static str,
    pub enabled: bool,
    pub installation: Option<&'static str>,
    pub version: Option<&'a str>,
    pub latest_version: Option<&'a str>,
    pub has_update: Option<bool>,
    pub version_checking: bool,
    pub version_error: Option<&'a str>,
    pub signed_in: Option<bool>,
    pub busy: bool,
    pub error: Option<&'a str>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_session_cannot_change_provider_preferences() {
        for enabled in [false, true] {
            let result = set_enabled(
                Some("managed-session"),
                ProviderName::Codex,
                enabled,
                |_, _| panic!("托管会话不应写入供应商设置"),
            );
            assert!(result.is_err());
        }
    }
}
