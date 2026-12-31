use super::*;
use crate::{
    agent::Agent,
    cli::{Provider, ProviderName},
    provider_commands::{self, ProviderListEntry},
    session_config::{config_options_json, provider_config, snapshot_has_model},
};
use serde_json::json;
use std::process::{Command, Stdio};
use tokio::sync::oneshot;

impl Host {
    pub(super) fn provider(
        &mut self,
        action: Provider,
        sender: Option<&str>,
        reply: oneshot::Sender<Result<Value>>,
    ) {
        let result = match action {
            Provider::List => {
                let preferences = self.settings.providers;
                tokio::task::spawn_blocking(move || {
                    let rows = Agent::ALL.map(|agent| {
                        let (installation, version) = local_status(agent, true);
                        json!(ProviderListEntry {
                            agent: agent.name(),
                            enabled: preferences.enabled(agent),
                            installation: Some(installation),
                            version: version.as_deref(),
                            ..ProviderListEntry::default()
                        })
                    });
                    let _ = reply.send(Ok(json!(rows)));
                });
                return;
            }
            Provider::Models { agent, refresh } => {
                self.query_models(agent, refresh, None, reply);
                return;
            }
            Provider::Enable { agent } | Provider::Disable { agent } => {
                let enable = matches!(action, Provider::Enable { .. });
                let dir = self.dir.clone();
                provider_commands::set_enabled(sender, agent, enable, |agent, enabled| {
                    let mut next = self.settings.providers;
                    next.set_enabled(agent, enabled);
                    SessionSettings::save_section(&self.dir, "providers", &next)
                        .context(t("Failed to save provider settings", "保存供应商设置失败"))?;
                    self.settings.providers = next;
                    if !enabled {
                        crate::acp::mux::shutdown_agent_async(dir, agent);
                    }
                    Ok(())
                })
            }
            Provider::Refresh | Provider::Manage { .. } => Err(ErrorCode::Unsupported
                .message(t(
                    "This action requires the workbench window",
                    "此操作需要工作台窗口",
                ))
                .into()),
        };
        let _ = reply.send(result);
    }

    pub(super) fn catalog(&self, refresh: bool, reply: oneshot::Sender<Result<Value>>) {
        let mut catalog = commands::catalog(&self.store.library, false);
        if refresh {
            self.query_models(None, true, Some(catalog), reply);
            return;
        }
        // 列表刷新只读内存，避免每次轮询都启动供应商进程。
        catalog["providers"] = json!(Agent::ALL.map(|agent| {
            let enabled = self.settings.providers.enabled(agent);
            commands::provider_entry(agent, enabled, enabled, self.provider_config(agent), None)
        }));
        let _ = reply.send(Ok(catalog));
    }

    fn query_models(
        &self,
        agent: Option<ProviderName>,
        refresh: bool,
        catalog: Option<Value>,
        reply: oneshot::Sender<Result<Value>>,
    ) {
        let agents = agent.map_or_else(|| Agent::ALL.to_vec(), |name| vec![name.into()]);
        let models: Vec<_> = agents
            .into_iter()
            .map(|agent| {
                (
                    agent,
                    self.settings.providers.enabled(agent),
                    self.provider_config(agent),
                )
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            let mut rows = models.into_iter().map(|(agent, enabled, mut config)| {
                let codex = agent == Agent::CodexChat;
                let probe = enabled
                    && codex
                    && (refresh || !config.as_ref().is_some_and(snapshot_has_model));
                let installed = enabled
                    && (probe || config.is_none())
                    && local_status(agent, false).0 != "missing";
                let available = enabled && (config.is_some() || installed);
                let mut error = None;
                if probe && installed {
                    match crate::codex_chat::probe_models() {
                        Ok(options) if !options.is_empty() => {
                            config = Some(config_options_json(&options));
                        }
                        Ok(_) => {}
                        Err(cause) => {
                            error =
                                Some(crate::command::redact_sensitive_text(&format!("{cause:#}")));
                        }
                    }
                } else if probe && refresh {
                    error = Some(t("Codex CLI not found", "未发现 Codex CLI").to_owned());
                }
                commands::provider_entry(agent, enabled, available, config, error)
            });
            let result = if agent.is_some() {
                rows.next().unwrap_or(Value::Null)
            } else {
                Value::Array(rows.collect())
            };
            let result = if let Some(mut catalog) = catalog {
                catalog["providers"] = result;
                catalog
            } else {
                result
            };
            let _ = reply.send(Ok(result));
        });
    }

    fn provider_config(&self, agent: Agent) -> Option<Value> {
        provider_config(&self.store.library, agent, None, |slug| {
            self.chats
                .get(slug)
                .filter(|chat| chat.core.phase != Phase::Offline)
                .map(|chat| chat.config.snapshot())
        })
    }
}

fn local_status(agent: Agent, read_version: bool) -> (&'static str, Option<String>) {
    use crate::{antigravity, command};

    if agent == Agent::AntigravityChat {
        let Ok(installed) = antigravity::installed() else {
            return ("missing", None);
        };
        #[cfg(windows)]
        let installation = "managed";
        #[cfg(target_os = "macos")]
        let installation = if installed.managed {
            "managed"
        } else {
            "external"
        };
        let version = read_version
            .then(|| probe_version(command::command(&installed.path)))
            .flatten();
        return (installation, version);
    }

    let launch = match agent {
        Agent::CodexChat => command::codex_command(),
        Agent::OpenCodeChat => command::opencode_command(),
        Agent::CodeBuddyChat => command::codebuddy_command(),
        Agent::PiChat => command::pi_command(),
        Agent::AntigravityChat => unreachable!(),
    };
    let Ok(command) = launch else {
        return ("missing", None);
    };
    let managed = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(std::path::Path::new)
        .filter(|path| path.is_absolute())
        .any(|path| {
            path.canonicalize()
                .as_deref()
                .unwrap_or(path)
                .components()
                .any(|component| component.as_os_str() == "node_modules")
        });
    let installation = if managed { "managed" } else { "external" };
    (
        installation,
        read_version.then(|| probe_version(command)).flatten(),
    )
}

fn probe_version(command: Command) -> Option<String> {
    let mut child = tokio::process::Command::from(command);
    child
        .arg("--version")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::runtime::Handle::current().block_on(async {
        tokio::time::timeout(Duration::from_secs(8), child.output())
            .await
            .ok()?
            .ok()
    })?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    let version =
        regex::Regex::new(r"\b[vV]?(\d+\.\d+(?:\.\d+)?(?:[-+][0-9A-Za-z.+-]+)?)\b").ok()?;
    Some(version.captures(&raw)?.get(1)?.as_str().to_owned())
}
