//! A provider connection has a fixed MCP catalog. Reopen it at a turn boundary
//! when the effective catalog changes, keeping the worker and its replay log.
use super::*;
use crate::{agent::Agent, extensions::ExtensionSelection, store::PermissionMode};
use async_channel::{Receiver, Sender};

fn for_prompt(
    host: &ChatHost,
    selection: &ExtensionSelection,
    text: &str,
) -> Result<Option<ChatHost>> {
    if selection.count() == 0 && host.cli.servers.is_empty() && !text.contains("[skill:") {
        return Ok(None);
    }
    let mut next = host.clone();
    next.cli.extensions.clone_from(selection);
    let mentions = crate::skills::mentions(text);
    for name in &mentions {
        next.cli.extensions.skills.insert((*name).to_owned());
        next.cli.extensions.tools.extend(
            crate::extensions::required_tools(name)
                .iter()
                .map(|s| (*s).to_owned()),
        );
    }
    next.cli.prepare_extensions()?;
    for name in mentions {
        ensure!(
            next.cli
                .skill_summaries
                .iter()
                .any(|skill| skill.name == name),
            crate::tf!("Skill unavailable: {name}", "技能未安装或已停用：{name}")
        );
    }
    next.cli.refresh_prompt = next.cli.skill_summaries != host.cli.skill_summaries;
    Ok((next.cli.refresh_prompt || next.cli.servers != host.cli.servers).then_some(next))
}

async fn provider(
    task: Conversation,
    directory: PathBuf,
    input: Receiver<Input>,
    events: &Sender<Event>,
    host: Option<&ChatHost>,
) -> Result<()> {
    match task.agent {
        Agent::CodexChat => crate::codex_chat::connect(task, directory, input, events, host).await,
        Agent::PiChat => crate::pi_chat::connect(task, directory, input, events, host).await,
        _ => connect(task, directory, input, events, host).await,
    }
}

fn restore_changes(
    previous: &[SessionConfigOption],
    current: &[SessionConfigOption],
) -> VecDeque<Input> {
    previous
        .iter()
        .filter_map(|option| {
            let SessionConfigKind::Select(select) = &option.kind else {
                return None;
            };
            let value = &select.current_value;
            let category = option.category.clone()?;
            (!value.0.is_empty() && current_select_value(current, &option.id) != Some(value))
                .then(|| Input::SetConfig(option.id.clone(), value.clone(), category))
        })
        .collect()
}

// When the provider replays the same session, the worker already has its history.
// Wait for the new connection and reapply the settings before issuing a turn.
async fn restore_session(
    updates: &Receiver<Event>,
    send: &Sender<Input>,
    config: &mut Vec<SessionConfigOption>,
) -> Result<(SavedSession, Restore)> {
    let mut changes = VecDeque::new();
    let mut ready = None;
    loop {
        match updates.recv().await? {
            Event::Ready(session, capability, options) => {
                ready = Some((session, capability));
                let options = options.unwrap_or_default();
                changes = restore_changes(config, &options);
                *config = options;
            }
            Event::ConfigSet(Ok(options)) if ready.is_some() => *config = options,
            Event::ConfigSet(Err(error))
            | Event::Disconnected(error)
            | Event::PromptError(error) => anyhow::bail!(error),
            _ => continue,
        }
        if let Some(change) = changes.pop_front() {
            send.try_send(change)?;
        } else if let Some(ready) = ready {
            return Ok(ready);
        }
    }
}

pub(super) async fn run(
    mut task: Conversation,
    directory: PathBuf,
    host: Option<ChatHost>,
    commands: Receiver<Input>,
    events: &Sender<Event>,
) -> Result<()> {
    let Some(mut active) = host else {
        return provider(task, directory, commands, events, None).await;
    };
    active.cli.prepare_extensions()?;
    let mut selection = active.cli.extensions.clone();
    let mut pending = None;
    let mut config = Vec::new();
    let mut has_history = task.acp.is_some();
    let mut restore = Restore::Unavailable;
    loop {
        let (send, input) = async_channel::unbounded();
        let (output, updates) = async_channel::unbounded();
        let next = {
            let connection = provider(
                task.clone(),
                directory.clone(),
                input,
                &output,
                Some(&active),
            );
            tokio::pin!(connection);
            if let Some(prompt) = pending.take() {
                let mut cancelled = false;
                let restoring = restore_session(&updates, &send, &mut config);
                tokio::pin!(restoring);
                let (session, capability) = loop {
                    tokio::select! {
                        result = &mut connection => return result,
                        result = &mut restoring => break result?,
                        command = commands.recv() => match command? {
                            Input::Extensions(value) => selection = value,
                            Input::Cancel => cancelled = true,
                            Input::Steer { entry, .. } => {
                                let message = t("Restoring session. Queue the message instead.", "正在恢复会话，请排队发送。");
                                events.try_send(Event::SteerResult(entry, Err(message.into())))?;
                            }
                            _ => {}
                        },
                    }
                };
                restore = capability;
                task.acp = Some(session);
                if cancelled {
                    events.try_send(Event::End(StopReason::Cancelled))?;
                } else {
                    send.try_send(prompt)?;
                    has_history = true;
                }
            }
            loop {
                let command = tokio::select! {
                    biased;
                    Ok(event) = updates.recv() => {
                        match &event {
                            Event::Ready(session, capability, options) => {
                                task.acp = Some(session.clone());
                                restore = *capability;
                                config = options.clone().unwrap_or_default();
                            }
                            Event::ConfigSet(Ok(options)) => config.clone_from(options),
                            Event::Update(update) => {
                                if let SessionUpdate::ConfigOptionUpdate(update) = update.as_ref() {
                                    config.clone_from(&update.config_options);
                                }
                            }
                            _ => {}
                        }
                        events.try_send(event)?;
                        continue;
                    }
                    result = &mut connection => return result,
                    command = commands.recv() => command?,
                };
                if let Input::Extensions(value) = command {
                    selection = value;
                    continue;
                }
                if let Input::Steer { entry, text, .. } = &command
                    && !yi_session::Batch::is_notification_text(text)
                    && crate::skills::mentions(text)
                        .iter()
                        .any(|name| !active.cli.skill_summaries.iter().any(|s| s.name == *name))
                {
                    let message = t(
                        "Queue the message to use a new skill on the next turn.",
                        "请排队发送，在下一轮使用新技能。",
                    );
                    events.try_send(Event::SteerResult(*entry, Err(message.into())))?;
                    continue;
                }
                let Input::Prompt(text, _) = &command else {
                    send.try_send(command)?;
                    continue;
                };
                let message = if (task.is_group_member() && text.starts_with("[yi-code "))
                    || yi_session::Batch::is_notification_text(text)
                {
                    ""
                } else {
                    crate::session_messages::after_fork(text)
                };
                let next = match for_prompt(&active, &selection, message) {
                    Err(error) => {
                        events.try_send(Event::PromptError(format!("{error:#}")))?;
                        continue;
                    }
                    Ok(None) => {
                        send.try_send(command)?;
                        has_history = true;
                        continue;
                    }
                    Ok(Some(next)) => next,
                };
                if restore == Restore::Unavailable {
                    if has_history {
                        let message = t(
                            "This runtime cannot restore the session. Use a new session for changed extensions.",
                            "当前运行时无法恢复历史，请在新会话中使用变更后的扩展。",
                        );
                        events.try_send(Event::PromptError(message.into()))?;
                        continue;
                    }
                    task.acp = None;
                }
                if task.agent == Agent::CodexChat && task.draft && !has_history {
                    send.try_send(Input::Extensions(next.cli.extensions.clone()))?;
                    connection.await?;
                }
                pending = Some(command);
                break next;
            }
        };
        let latest = crate::session_config::Config::new(&config);
        let fallback_model = task.session_config.model.clone();
        task.session_config = latest.saved_session_config(fallback_model.as_ref());
        if let Some(mode) = latest.modes {
            task.permission_mode = Some(PermissionMode {
                id: mode.id.clone(),
                value: mode.current.clone(),
            });
        }
        active = next;
    }
}
