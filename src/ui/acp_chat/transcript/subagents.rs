use super::*;
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};
use url::Url;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui::acp_chat) enum AntigravitySubagentStatus {
    #[default]
    Dispatched,
    Running,
    Completed,
    Stopped,
    Failed,
}

impl AntigravitySubagentStatus {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Dispatched => t("Dispatched", "已派发"),
            Self::Running => t("Running", "运行中"),
            Self::Completed => t("Completed", "已完成"),
            Self::Stopped => t("Stopped", "已停止"),
            Self::Failed => t("Failed", "失败"),
        }
    }

    fn tone(self) -> StatusTone {
        match self {
            Self::Completed => StatusTone::Positive,
            Self::Failed => StatusTone::Negative,
            Self::Stopped => StatusTone::Muted,
            Self::Dispatched | Self::Running => StatusTone::Active,
        }
    }

    pub(in crate::ui::acp_chat) fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Stopped | Self::Failed)
    }

    fn is_active(self) -> bool {
        matches!(self, Self::Dispatched | Self::Running)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusTone {
    Active,
    Positive,
    Negative,
    Muted,
}

fn tone_for_tool(tool: &Tool) -> StatusTone {
    if tool.interrupted.is_some() {
        StatusTone::Negative
    } else {
        match tool.status {
            ToolCallStatus::Completed => StatusTone::Positive,
            ToolCallStatus::Failed => StatusTone::Negative,
            _ => StatusTone::Active,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui::acp_chat) struct AntigravitySubagentState {
    pub conversation_id: Option<String>,
    pub log_path: Option<PathBuf>,
    pub model: Option<String>,
    pub status: AntigravitySubagentStatus,
    pub step_hint: Option<String>,
    pub result: Option<String>,
}

#[derive(Clone, Debug)]
pub(in crate::ui::acp_chat) struct InvokeQuery {
    pub tool_id: ToolCallId,
    pub role: Option<String>,
    pub type_name: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub inline_conversation_id: Option<String>,
    pub inline_log_path: Option<PathBuf>,
}

#[derive(Clone, Copy)]
enum CodexOutcome {
    Completed,
    Failed,
    Interrupted,
    Closed,
    NotFound,
}

impl CodexOutcome {
    fn parse(status: &str) -> Option<Self> {
        match status {
            "completed" => Some(Self::Completed),
            "errored" | "failed" => Some(Self::Failed),
            "interrupted" => Some(Self::Interrupted),
            "shutdown" => Some(Self::Closed),
            "notFound" => Some(Self::NotFound),
            _ => None,
        }
    }

    fn display(self) -> (&'static str, StatusTone) {
        match self {
            Self::Completed => (t("Completed", "已完成"), StatusTone::Positive),
            Self::Failed => (t("Failed", "失败"), StatusTone::Negative),
            Self::Interrupted => (t("Interrupted", "已中断"), StatusTone::Negative),
            Self::Closed => (t("Closed", "已关闭"), StatusTone::Muted),
            Self::NotFound => (t("Not found", "未找到"), StatusTone::Negative),
        }
    }
}

// A reply splits tool calls into separate cards, but does not end a child task.
// The same thread may later receive another task, so keep outcomes in transcript order.
#[derive(Default)]
pub(super) struct CodexOutcomes {
    threads: HashMap<String, Vec<(usize, CodexOutcome)>>,
}

impl CodexOutcomes {
    fn collect(chat: &Chat) -> Self {
        let mut outcomes = Self::default();
        for (index, entry) in chat.entries.iter().enumerate() {
            let Entry::Tools { ids } = entry else {
                continue;
            };
            for id in ids {
                let Some(tool) = chat.tools.get(id) else {
                    continue;
                };
                if tool.canonical_tool_name() != Some("codex/subagent") {
                    continue;
                }
                tool.codex_agents(|thread, state| {
                    if let Some(thread) = thread
                        && let Some(outcome) =
                            tool.codex_status(state).and_then(CodexOutcome::parse)
                    {
                        outcomes
                            .threads
                            .entry(thread.to_owned())
                            .or_default()
                            .push((index, outcome));
                    }
                });
            }
        }
        outcomes
    }

    fn after_card(&self, thread: &str, end: usize) -> Option<CodexOutcome> {
        let outcomes = self.threads.get(thread)?;
        let next = outcomes.partition_point(|(index, _)| *index < end);
        outcomes.get(next).map(|(_, outcome)| *outcome)
    }
}

pub(super) struct Activity<'a> {
    pub(super) actions: usize,
    agents: Vec<AgentRow<'a>>,
    chat: &'a Chat,
    end: usize,
    in_active_turn: bool,
}

struct AgentRow<'a> {
    id: Option<&'a str>,
    task: &'a str,
    badge: Option<&'a str>,
    subtitle: Option<&'a str>,
    model: Option<&'a str>,
    status: &'static str,
    tone: StatusTone,
    step_hint: Option<&'a str>,
    active: bool,
    result: Option<&'a str>,
    log_path: Option<&'a Path>,
}

impl Tool {
    fn codex_agents<'a>(&'a self, mut visit: impl FnMut(Option<&'a str>, &'a Value)) {
        if let Some(states) = self.output.as_ref().and_then(Value::as_object)
            && !states.is_empty()
        {
            for (id, state) in states {
                visit(Some(id), state);
            }
        } else {
            visit(self.subagent_input("agentThreadId"), &Value::Null);
        }
    }

    fn codex_status<'a>(&'a self, state: &'a Value) -> Option<&'a str> {
        state["status"]
            .as_str()
            .or_else(|| self.subagent_input("kind"))
    }

    pub(in crate::ui::acp_chat) fn subagent_input(&self, key: &str) -> Option<&str> {
        self.input
            .as_ref()?
            .get(key)?
            .as_str()
            .filter(|s| !s.is_empty())
    }

    pub(in crate::ui::acp_chat) fn subagent_input_any(&self, keys: &[&str]) -> Option<&str> {
        keys.iter().find_map(|key| self.subagent_input(key))
    }

    pub(in crate::ui::acp_chat) fn canonical_tool_name(&self) -> Option<&str> {
        let name = self
            .name
            .as_deref()
            .or_else(|| (self.kind == ToolKind::Other).then_some(self.title.trim()))?;
        Some(name.strip_prefix("Run ").unwrap_or(name))
    }

    pub(in crate::ui::acp_chat) fn is_antigravity_invoke_subagent(&self) -> bool {
        self.canonical_tool_name() == Some("invoke_subagent")
    }

    pub(in crate::ui::acp_chat) fn invoke_query(
        &self,
        tool_id: &ToolCallId,
    ) -> Option<InvokeQuery> {
        if !self.is_antigravity_invoke_subagent() {
            return None;
        }
        let (inline_conversation_id, inline_log_path) = extract_inline_spawn_info(self);
        let model = self
            .subagent_input_any(&["Model", "model"])
            .filter(|m| !m.eq_ignore_ascii_case("inherit"))
            .map(str::to_owned);
        Some(InvokeQuery {
            tool_id: tool_id.clone(),
            role: self
                .subagent_input_any(&["Role", "role"])
                .map(str::to_owned),
            type_name: self
                .subagent_input_any(&["TypeName", "type_name"])
                .map(str::to_owned),
            prompt: self
                .subagent_input_any(&["Prompt", "prompt"])
                .map(str::to_owned),
            model,
            inline_conversation_id,
            inline_log_path,
        })
    }

    pub(super) fn append_subagent_search_fields(
        &self,
        tracked: Option<&AntigravitySubagentState>,
        fields: &mut Vec<String>,
    ) {
        let Some(action) = self.subagent_action() else {
            return;
        };
        fields.push(tf!("Native subagent · {action}", "原生子代理 · {action}"));
        for key in [
            "prompt",
            "Prompt",
            "Role",
            "role",
            "TypeName",
            "type_name",
            "Message",
            "message",
        ] {
            fields.extend(self.subagent_input(key).map(str::to_owned));
        }
        if let Some(state) = tracked {
            fields.extend(state.result.clone());
            fields.extend(state.model.clone());
        }
        if let Some(states) = self.output.as_ref().and_then(Value::as_object) {
            fields.extend(
                states
                    .values()
                    .filter_map(|s| s["message"].as_str().map(str::to_owned)),
            );
        }
    }
}

impl<'a> Activity<'a> {
    pub(super) fn new(chat: &'a Chat, end: usize, in_active_turn: bool) -> Self {
        Self {
            actions: 0,
            agents: Vec::new(),
            chat,
            end,
            in_active_turn,
        }
    }

    pub(super) fn record(&mut self, tool_id: &'a ToolCallId, tool: &'a Tool) {
        let Some(action) = tool.subagent_action() else {
            return;
        };
        self.actions += 1;
        match tool.canonical_tool_name() {
            Some("codex/subagent") => {
                tool.codex_agents(|id, state| self.update_codex(tool, action, id, state));
            }
            Some("invoke_subagent") => {
                self.record_antigravity_invoke(
                    tool_id,
                    tool,
                    action,
                    self.chat.subagent_states.get(tool_id),
                );
            }
            Some("send_message") => {
                let recipient = tool.subagent_input_any(&["Recipient", "recipient"]);
                let message = tool.subagent_input_any(&["Message", "message"]);
                if let Some(id) = recipient
                    && let Some(agent) = self.agents.iter_mut().find(|a| a.id == Some(id))
                {
                    if let Some(msg) = message {
                        agent.subtitle = Some(msg);
                    }
                    return;
                }
                self.agents.push(AgentRow {
                    id: recipient,
                    task: action,
                    badge: None,
                    subtitle: message,
                    model: None,
                    status: tool.interrupted.unwrap_or_else(|| tool_status(tool.status)),
                    tone: tone_for_tool(tool),
                    step_hint: None,
                    active: tool.interrupted.is_none()
                        && matches!(
                            tool.status,
                            ToolCallStatus::Pending | ToolCallStatus::InProgress
                        ),
                    result: None,
                    log_path: None,
                });
            }
            Some("manage_subagents") => {
                let act = tool.subagent_input_any(&["Action", "action"]);
                if matches!(act, Some("kill" | "kill_all")) {
                    let ids: Vec<&str> = tool
                        .input
                        .as_ref()
                        .and_then(|v| {
                            v.get("ConversationIds")
                                .or_else(|| v.get("conversation_ids"))
                        })
                        .and_then(Value::as_array)
                        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    let mut updated = false;
                    for agent in &mut self.agents {
                        if act == Some("kill_all") || agent.id.is_some_and(|id| ids.contains(&id)) {
                            agent.status = t("Closed", "已关闭");
                            agent.tone = StatusTone::Muted;
                            agent.step_hint = None;
                            agent.active = false;
                            updated = true;
                        }
                    }
                    if updated {
                        return;
                    }
                }
                self.agents.push(AgentRow {
                    id: None,
                    task: action,
                    badge: None,
                    subtitle: None,
                    model: None,
                    status: tool.interrupted.unwrap_or_else(|| tool_status(tool.status)),
                    tone: tone_for_tool(tool),
                    step_hint: None,
                    active: tool.interrupted.is_none()
                        && matches!(
                            tool.status,
                            ToolCallStatus::Pending | ToolCallStatus::InProgress
                        ),
                    result: None,
                    log_path: None,
                });
            }
            Some("define_subagent") => {
                let name = tool.subagent_input_any(&["Name", "name"]).unwrap_or(action);
                let desc = tool.subagent_input_any(&["Description", "description"]);
                self.agents.push(AgentRow {
                    id: None,
                    task: name,
                    badge: Some(t("Define", "定义")),
                    subtitle: desc,
                    model: None,
                    status: tool.interrupted.unwrap_or_else(|| tool_status(tool.status)),
                    tone: tone_for_tool(tool),
                    step_hint: None,
                    active: tool.interrupted.is_none()
                        && matches!(
                            tool.status,
                            ToolCallStatus::Pending | ToolCallStatus::InProgress
                        ),
                    result: None,
                    log_path: None,
                });
            }
            _ => {
                self.update_codex(
                    tool,
                    action,
                    tool.subagent_input("agentThreadId"),
                    &Value::Null,
                );
            }
        }
    }

    fn record_antigravity_invoke(
        &mut self,
        tool_id: &'a ToolCallId,
        tool: &'a Tool,
        action: &'a str,
        tracked: Option<&'a AntigravitySubagentState>,
    ) {
        let role = tool.subagent_input_any(&["Role", "role"]);
        let type_name = tool.subagent_input_any(&["TypeName", "type_name"]);
        let prompt = tool.subagent_input_any(&["Prompt", "prompt"]);
        let input_model = tool
            .subagent_input_any(&["Model", "model"])
            .filter(|m| !m.eq_ignore_ascii_case("inherit"));

        let task = role.or(type_name).or(prompt).unwrap_or(action);
        let badge = type_name.filter(|t| *t != task);
        let subtitle = prompt.filter(|p| *p != task);

        let (id, model, status, tone, step_hint, active, result, log_path) = if let Some(state) =
            tracked
        {
            let (status_label, tone) = if let Some(interrupted) = tool.interrupted {
                if state.status.is_terminal() {
                    (state.status.label(), state.status.tone())
                } else {
                    (interrupted, StatusTone::Negative)
                }
            } else {
                (state.status.label(), state.status.tone())
            };
            let active = tool.interrupted.is_none() && state.status.is_active();
            (
                state
                    .conversation_id
                    .as_deref()
                    .or(Some(tool_id.0.as_ref())),
                state.model.as_deref().or(input_model),
                status_label,
                tone,
                if active {
                    state.step_hint.as_deref()
                } else {
                    None
                },
                active,
                state.result.as_deref(),
                state.log_path.as_deref(),
            )
        } else {
            let (status_label, active, tone) = if let Some(interrupted) = tool.interrupted {
                (interrupted, false, StatusTone::Negative)
            } else {
                match tool.status {
                    ToolCallStatus::Failed => (t("Failed", "失败"), false, StatusTone::Negative),
                    ToolCallStatus::Pending | ToolCallStatus::InProgress => {
                        (t("Starting", "启动中"), true, StatusTone::Active)
                    }
                    ToolCallStatus::Completed => {
                        (t("Dispatched", "已派发"), true, StatusTone::Active)
                    }
                    _ => (tool_status(tool.status), false, tone_for_tool(tool)),
                }
            };
            (
                Some(tool_id.0.as_ref()),
                input_model,
                status_label,
                tone,
                None,
                active,
                None,
                None,
            )
        };

        self.agents.push(AgentRow {
            id,
            task,
            badge,
            subtitle,
            model,
            status,
            tone,
            step_hint,
            active,
            result,
            log_path,
        });
    }

    fn codex_display(
        &self,
        tool: &Tool,
        id: Option<&str>,
        state: &Value,
    ) -> (&'static str, StatusTone) {
        let raw = tool.codex_status(state);
        if let Some(outcome) = raw.and_then(CodexOutcome::parse) {
            return outcome.display();
        }
        if let Some(reason) = tool.interrupted {
            return (reason, StatusTone::Negative);
        }
        if tool.status == ToolCallStatus::Failed {
            return CodexOutcome::Failed.display();
        }
        let Some(status @ ("pendingInit" | "running" | "started" | "interacted")) = raw else {
            return (tool_status(tool.status), tone_for_tool(tool));
        };
        if let Some(thread) = id
            && tool.canonical_tool_name() == Some("codex/subagent")
            && let Some(outcome) = self
                .chat
                .transcript
                .codex_outcomes
                .get_or_init(|| CodexOutcomes::collect(self.chat))
                .after_card(thread, self.end)
        {
            return outcome.display();
        }
        // Without a final report, history can confirm the action only. An old send
        // is not evidence that the recipient is still working or that it succeeded.
        if !self.in_active_turn {
            let label = match status {
                "interacted" => t("Sent", "已发送"),
                "started" => t("Started", "已启动"),
                "pendingInit" => t("Dispatched", "已派发"),
                _ => t("Status unknown", "状态未知"),
            };
            return (label, StatusTone::Muted);
        }
        if status == "pendingInit" {
            (t("Dispatched", "已派发"), StatusTone::Active)
        } else {
            (t("Running", "运行中"), StatusTone::Active)
        }
    }

    fn update_codex(
        &mut self,
        tool: &'a Tool,
        action: &'a str,
        id: Option<&'a str>,
        state: &'a Value,
    ) {
        let (status, tone) = self.codex_display(tool, id, state);
        let active = self.in_active_turn && tone == StatusTone::Active;
        let result = state["message"].as_str().filter(|s| !s.is_empty());
        if id.is_some()
            && let Some(agent) = self.agents.iter_mut().find(|a| a.id == id)
        {
            agent.status = status;
            agent.tone = tone;
            agent.active = active;
            agent.result = result.or(agent.result);
        } else {
            self.agents.push(AgentRow {
                id,
                task: tool
                    .subagent_input("description")
                    .or_else(|| tool.subagent_input("prompt"))
                    .unwrap_or(action),
                badge: None,
                subtitle: None,
                model: tool.subagent_input("model"),
                status,
                tone,
                step_hint: None,
                active,
                result,
                log_path: None,
            });
        }
    }

    pub(super) fn card(
        &self,
        surfaces: &Surfaces,
        can_preview_file: bool,
        cx: &Context<Workspace>,
    ) -> Div {
        let mut card = composer_panel(surfaces, cx).child(
            panel_header(gpui::assets::IconName::GitFork, cx.theme().ring)
                .child(label(
                    "native-agent-title",
                    t("Native subagent", "原生子代理"),
                ))
                .when(self.agents.len() > 1, |header| {
                    header.child(format!("× {}", self.agents.len()))
                }),
        );
        for (index, agent) in self.agents.iter().enumerate() {
            let color = match agent.tone {
                StatusTone::Positive => surfaces.positive,
                StatusTone::Negative => surfaces.negative,
                StatusTone::Muted => surfaces.sub,
                StatusTone::Active => cx.theme().ring,
            };
            let status_text = match agent.step_hint {
                Some(hint) if agent.active => format!("{} · {hint}", agent.status),
                _ => agent.status.to_owned(),
            };
            let open_log_path = agent
                .log_path
                .filter(|_| can_preview_file)
                .map(Path::to_path_buf);
            let line = row()
                .min_w_0()
                .gap_2()
                .text_sm()
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .child(single_line_title(agent.task)),
                )
                .when_some(agent.badge, |line, badge| {
                    line.child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(5.))
                            .bg(surfaces.over)
                            .border_1()
                            .border_color(surfaces.line)
                            .text_size(px(10.5))
                            .text_color(surfaces.sub)
                            .child(badge.to_owned()),
                    )
                })
                .when_some(agent.model, |line, model| {
                    line.child(
                        div()
                            .min_w_0()
                            .max_w(relative(0.32))
                            .text_xs()
                            .text_color(surfaces.sub)
                            .truncate()
                            .child(model.to_owned()),
                    )
                })
                .child(
                    row()
                        .flex_shrink_0()
                        .gap_1()
                        .text_xs()
                        .text_color(color)
                        .when(agent.active, |r| {
                            r.child(effects::running_icon(px(12.), color))
                        })
                        .child(status_text),
                )
                .when_some(open_log_path, |line, path| {
                    line.child(
                        Button::new(("native-agent-log", index))
                            .ghost()
                            .xsmall()
                            .size(px(20.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .icon(
                                Icon::new(gpui::assets::IconName::FileText)
                                    .with_size(px(12.))
                                    .text_color(surfaces.sub),
                            )
                            .tooltip(t(
                                "View subagent log in right file panel",
                                "在右侧文件面板查看子代理日志",
                            ))
                            .accessibility_label(t("View subagent log", "查看子代理日志"))
                            .on_click(cx.listener(move |workspace, _, window, cx| {
                                workspace.click(Click::SideTab(SideTab::Files), window, cx);
                                if let Some(tree) = &workspace.panels.files {
                                    let file: Arc<Path> = path.clone().into();
                                    tree.update(cx, |tree, cx| {
                                        tree.open_preview(file, None, cx);
                                    });
                                }
                            })),
                    )
                });
            let detail_line = agent.result.or(agent.subtitle);
            let mut tip_parts = Vec::new();
            if let Some(badge) = agent.badge {
                tip_parts.push(tf!("{} ({badge})", "{}（{badge}）", agent.task));
            } else {
                tip_parts.push(agent.task.to_owned());
            }
            if let Some(sub) = agent.subtitle {
                tip_parts.push(sub.to_owned());
            }
            if let Some(result) = agent.result {
                tip_parts.push(result.to_owned());
            }
            let tip = tip_parts.join("\n\n");
            card = card.child(
                col()
                    .id(("native-agent", index))
                    .px_1p5()
                    .py_1()
                    .min_w_0()
                    .gap_1()
                    .role(Role::Group)
                    .aria_label(format!(
                        "{} · {}",
                        single_line_title(agent.task),
                        agent.status
                    ))
                    .child(line)
                    .when_some(detail_line, |d, text| {
                        let text_color = if agent.result.is_some() {
                            surfaces.sub
                        } else {
                            surfaces.mut_fg
                        };
                        d.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(text_color)
                                .child(single_line_title(text)),
                        )
                    })
                    .tooltip(move |w, cx| wrapped_tooltip(tip.clone(), w, cx)),
            );
        }
        card
    }
}

pub(in crate::ui::acp_chat) fn antigravity_brain_dir() -> Option<PathBuf> {
    let home = std::env::home_dir()?;
    Some(home.join(".gemini").join("antigravity-cli").join("brain"))
}

pub(in crate::ui::acp_chat) fn resolve_antigravity_subagents(
    session_id: &str,
    invokes: &[InvokeQuery],
) -> HashMap<ToolCallId, AntigravitySubagentState> {
    let Some(brain_dir) = antigravity_brain_dir() else {
        return HashMap::new();
    };
    resolve_antigravity_subagents_in(&brain_dir, session_id, invokes)
}

fn is_safe_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn transcript_path_for(brain_dir: &Path, conversation_id: &str) -> Option<PathBuf> {
    if !is_safe_session_id(conversation_id) {
        return None;
    }
    Some(
        brain_dir
            .join(conversation_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl"),
    )
}

#[derive(Debug)]
struct ParentInvoke {
    step_index: u64,
    role: Option<String>,
    type_name: Option<String>,
    prompt: Option<String>,
    conversation_id: Option<String>,
    log_path: Option<PathBuf>,
}

#[derive(Default)]
struct ParentTranscriptSummary {
    invokes: Vec<ParentInvoke>,
    replies: HashMap<String, String>,
    killed_ids: HashSet<String>,
    kill_all_step: Option<u64>,
    last_restart_step: Option<u64>,
}

#[derive(Default)]
struct SubagentLogSummary {
    exists: bool,
    step_count: usize,
    model: Option<String>,
    last_tool_hint: Option<String>,
    sent_message: Option<String>,
    last_content: Option<String>,
    finished_cleanly: bool,
    failed: bool,
}

fn resolve_antigravity_subagents_in(
    brain_dir: &Path,
    session_id: &str,
    invokes: &[InvokeQuery],
) -> HashMap<ToolCallId, AntigravitySubagentState> {
    if invokes.is_empty() {
        return HashMap::new();
    }
    let parent = transcript_path_for(brain_dir, session_id)
        .map(|path| parse_parent_transcript(&path))
        .unwrap_or_default();

    let mut used = vec![false; parent.invokes.len()];
    let mut matched_parent: Vec<Option<usize>> = vec![None; invokes.len()];

    // Pass 1: exact role + type_name + prompt prefix match.
    for (qi, query) in invokes.iter().enumerate() {
        if query.inline_conversation_id.is_some() {
            continue;
        }
        if let Some(pi) = parent
            .invokes
            .iter()
            .enumerate()
            .position(|(pi, item)| !used[pi] && invoke_matches_strict(query, item))
        {
            used[pi] = true;
            matched_parent[qi] = Some(pi);
        }
    }
    // Pass 2: role + type_name match (covers truncated prompts in compact logs).
    for (qi, query) in invokes.iter().enumerate() {
        if query.inline_conversation_id.is_some() || matched_parent[qi].is_some() {
            continue;
        }
        if let Some(pi) = parent
            .invokes
            .iter()
            .enumerate()
            .position(|(pi, item)| !used[pi] && invoke_matches_role_type(query, item))
        {
            used[pi] = true;
            matched_parent[qi] = Some(pi);
        }
    }
    // Pass 3: positional fallback for any remaining unmatched invokes.
    for (qi, query) in invokes.iter().enumerate() {
        if query.inline_conversation_id.is_some() || matched_parent[qi].is_some() {
            continue;
        }
        if let Some(pi) = used.iter().position(|flag| !*flag) {
            used[pi] = true;
            matched_parent[qi] = Some(pi);
        }
    }

    let mut out = HashMap::with_capacity(invokes.len());
    for (qi, query) in invokes.iter().enumerate() {
        let parent_item = matched_parent[qi].and_then(|pi| parent.invokes.get(pi));
        let conversation_id = query
            .inline_conversation_id
            .clone()
            .or_else(|| parent_item.and_then(|p| p.conversation_id.clone()));
        let log_path = query
            .inline_log_path
            .clone()
            .or_else(|| parent_item.and_then(|p| p.log_path.clone()))
            .or_else(|| {
                conversation_id
                    .as_deref()
                    .and_then(|id| transcript_path_for(brain_dir, id))
            });
        let parent_reply = conversation_id
            .as_deref()
            .and_then(|id| parent.replies.get(id))
            .cloned();
        let killed = conversation_id
            .as_deref()
            .is_some_and(|id| parent.killed_ids.contains(id))
            || parent_item.is_some_and(|p| {
                parent
                    .kill_all_step
                    .is_some_and(|kill_step| kill_step > p.step_index)
            });
        let restarted_after = parent_item.is_some_and(|p| {
            parent
                .last_restart_step
                .is_some_and(|restart_step| restart_step > p.step_index)
        });

        let sub_log = log_path
            .as_deref()
            .map(|path| inspect_subagent_log(path, session_id))
            .unwrap_or_default();

        let (status, step_hint, result) = if let Some(reply) = parent_reply {
            (AntigravitySubagentStatus::Completed, None, Some(reply))
        } else if sub_log.finished_cleanly {
            (
                AntigravitySubagentStatus::Completed,
                None,
                sub_log.sent_message.or(sub_log.last_content),
            )
        } else if killed {
            (
                AntigravitySubagentStatus::Stopped,
                None,
                sub_log.sent_message.or(sub_log.last_content),
            )
        } else if sub_log.failed {
            (
                AntigravitySubagentStatus::Failed,
                None,
                sub_log.sent_message.or(sub_log.last_content),
            )
        } else if restarted_after {
            (
                AntigravitySubagentStatus::Stopped,
                None,
                sub_log.sent_message.or(sub_log.last_content),
            )
        } else if sub_log.exists && sub_log.step_count > 0 {
            (
                AntigravitySubagentStatus::Running,
                sub_log.last_tool_hint,
                None,
            )
        } else {
            (AntigravitySubagentStatus::Dispatched, None, None)
        };

        let existing_log = log_path.filter(|p| p.is_file());
        out.insert(
            query.tool_id.clone(),
            AntigravitySubagentState {
                conversation_id,
                log_path: existing_log,
                model: sub_log.model.or_else(|| query.model.clone()),
                status,
                step_hint,
                result,
            },
        );
    }
    out
}

fn invoke_matches_strict(query: &InvokeQuery, item: &ParentInvoke) -> bool {
    if !invoke_matches_role_type(query, item) {
        return false;
    }
    match (query.prompt.as_deref(), item.prompt.as_deref()) {
        (Some(a), Some(b)) => {
            let a_norm = a.trim();
            let b_norm = b.trim();
            if a_norm == b_norm {
                return true;
            }
            let prefix_a: String = a_norm.chars().take(60).collect();
            let prefix_b: String = b_norm.chars().take(60).collect();
            !prefix_a.is_empty() && (b_norm.starts_with(&prefix_a) || a_norm.starts_with(&prefix_b))
        }
        _ => true,
    }
}

fn invoke_matches_role_type(query: &InvokeQuery, item: &ParentInvoke) -> bool {
    let role_ok = match (query.role.as_deref(), item.role.as_deref()) {
        (Some(a), Some(b)) => a.trim() == b.trim(),
        (None, None) => true,
        _ => false,
    };
    let type_ok = match (query.type_name.as_deref(), item.type_name.as_deref()) {
        (Some(a), Some(b)) => a.trim() == b.trim(),
        (None, None) => true,
        _ => false,
    };
    role_ok && type_ok
}

fn parse_parent_transcript(path: &Path) -> ParentTranscriptSummary {
    let Ok(file) = File::open(path) else {
        return ParentTranscriptSummary::default();
    };
    let reader = BufReader::new(file);
    let mut summary = ParentTranscriptSummary::default();
    let mut next_unpaired = 0usize;

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Quick pre-filter so large parent logs (thousands of read_file/edit_file lines)
        // avoid JSON parsing lines that cannot relate to subagents.
        if !trimmed.contains("invoke_subagent")
            && !trimmed.contains("Created the following subagent:")
            && !trimmed.contains("SYSTEM_MESSAGE")
            && !trimmed.contains("manage_subagents")
        {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let step_index = entry["step_index"].as_u64().unwrap_or(0);
        let kind = entry["type"].as_str().unwrap_or("");
        match kind {
            "PLANNER_RESPONSE" => {
                if let Some(calls) = entry["tool_calls"].as_array() {
                    for call in calls {
                        let name = call["name"].as_str().unwrap_or("");
                        let args = &call["args"];
                        if name == "invoke_subagent" {
                            summary.invokes.push(ParentInvoke {
                                step_index,
                                role: unwrap_arg_str(&args["Role"])
                                    .or_else(|| unwrap_arg_str(&args["role"])),
                                type_name: unwrap_arg_str(&args["TypeName"])
                                    .or_else(|| unwrap_arg_str(&args["type_name"])),
                                prompt: unwrap_arg_str(&args["Prompt"])
                                    .or_else(|| unwrap_arg_str(&args["prompt"])),
                                conversation_id: None,
                                log_path: None,
                            });
                        } else if name == "manage_subagents" {
                            let action = unwrap_arg_str(&args["Action"])
                                .or_else(|| unwrap_arg_str(&args["action"]));
                            match action.as_deref() {
                                Some("kill_all") => {
                                    summary.kill_all_step = Some(step_index);
                                }
                                Some("kill") => {
                                    for id in extract_string_list(
                                        args.get("ConversationIds")
                                            .or_else(|| args.get("conversation_ids")),
                                    ) {
                                        summary.killed_ids.insert(id);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            "GENERIC" => {
                if let Some(content) = entry["content"].as_str()
                    && let Some((conv_id, log_path)) = parse_created_subagent_json(content)
                {
                    while next_unpaired < summary.invokes.len()
                        && summary.invokes[next_unpaired].conversation_id.is_some()
                    {
                        next_unpaired += 1;
                    }
                    if let Some(target) = summary.invokes.get_mut(next_unpaired) {
                        target.conversation_id = Some(conv_id);
                        target.log_path = log_path;
                        next_unpaired += 1;
                    }
                }
            }
            "SYSTEM_MESSAGE" => {
                if let Some(content) = entry["content"].as_str()
                    && let Some((sender, body)) = parse_system_message(content)
                {
                    if sender == "system" {
                        if body.contains("subagents and background tasks have been stopped") {
                            summary.last_restart_step = Some(step_index);
                        }
                    } else if !body.is_empty() {
                        summary.replies.insert(sender, body);
                    }
                }
            }
            _ => {}
        }
    }
    summary
}

fn inspect_subagent_log(path: &Path, parent_session_id: &str) -> SubagentLogSummary {
    let Ok(file) = File::open(path) else {
        return SubagentLogSummary::default();
    };
    let reader = BufReader::new(file);
    let mut summary = SubagentLogSummary {
        exists: true,
        ..Default::default()
    };
    let mut last_was_final_planner = false;
    let mut last_failed = false;

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        summary.step_count += 1;
        let kind = entry["type"].as_str().unwrap_or("");
        let status = entry["status"].as_str().unwrap_or("");
        last_failed = matches!(status, "ERROR" | "FAILED" | "CANCELLED");
        last_was_final_planner = false;

        if kind == "PLANNER_RESPONSE" {
            if let Some(model) = entry["model"].as_str().filter(|m| !m.is_empty()) {
                summary.model = Some(model.to_owned());
            }
            if let Some(content) = entry["content"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                summary.last_content = Some(content.to_owned());
            }
            let tool_calls = entry["tool_calls"].as_array();
            let has_tool_calls = tool_calls.is_some_and(|calls| !calls.is_empty());
            if let Some(calls) = tool_calls {
                for call in calls {
                    let name = call["name"].as_str().unwrap_or("");
                    if !name.is_empty() {
                        summary.last_tool_hint = Some(friendly_subagent_tool(name).to_owned());
                    }
                    if name == "send_message" {
                        let recipient = unwrap_arg_str(&call["args"]["Recipient"])
                            .or_else(|| unwrap_arg_str(&call["args"]["recipient"]));
                        let matches_parent =
                            recipient.as_deref().is_none_or(|r| r == parent_session_id);
                        if matches_parent
                            && let Some(msg) = unwrap_arg_str(&call["args"]["Message"])
                                .or_else(|| unwrap_arg_str(&call["args"]["message"]))
                        {
                            summary.sent_message = Some(msg);
                        }
                    }
                }
            }
            if !has_tool_calls && status == "DONE" {
                last_was_final_planner = true;
            }
        }
    }

    summary.finished_cleanly = last_was_final_planner;
    summary.failed = last_failed;
    summary
}

fn friendly_subagent_tool(name: &str) -> &'static str {
    match name {
        "read_file" => t("Reading file", "读取文件"),
        "edit_file" => t("Editing file", "编辑文件"),
        "write_file" => t("Writing file", "写入文件"),
        "run_command" => t("Running command", "执行命令"),
        "search_web" => t("Searching web", "检索网页"),
        "send_message" => t("Reporting result", "汇报结果"),
        "invoke_subagent" => t("Dispatching subagent", "派发子代理"),
        _ => t("Working", "处理中"),
    }
}

fn unwrap_arg_str(val: &Value) -> Option<String> {
    let raw = val.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('"')
        && raw.ends_with('"')
        && raw.len() >= 2
        && let Ok(unquoted) = serde_json::from_str::<String>(raw)
    {
        let trimmed = unquoted.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    Some(raw.to_owned())
}

fn extract_string_list(val: Option<&Value>) -> Vec<String> {
    let Some(val) = val else {
        return Vec::new();
    };
    if let Some(arr) = val.as_array() {
        return arr.iter().filter_map(unwrap_arg_str).collect();
    }
    if let Some(raw) = val.as_str()
        && let Ok(parsed) = serde_json::from_str::<Vec<String>>(raw)
    {
        return parsed;
    }
    Vec::new()
}

fn extract_inline_spawn_info(tool: &Tool) -> (Option<String>, Option<PathBuf>) {
    if let Some(output) = &tool.output {
        if let Some(id) = output.get("conversationId").and_then(Value::as_str) {
            let log = output
                .get("logAbsoluteUri")
                .and_then(Value::as_str)
                .and_then(file_uri_to_path);
            return (Some(id.to_owned()), log);
        }
        if let Some(text) = output.as_str()
            && let Some((id, log)) = parse_created_subagent_json(text)
        {
            return (Some(id), log);
        }
    }
    for result in &tool.content {
        if let ToolResult::Text(_, text) = result
            && let Some((id, log)) = parse_created_subagent_json(text)
        {
            return (Some(id), log);
        }
    }
    (None, None)
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    Url::parse(uri).ok()?.to_file_path().ok()
}

fn parse_created_subagent_json(text: &str) -> Option<(String, Option<PathBuf>)> {
    let mut marker_offset = None;
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        if line.trim() == "Created the following subagent:" {
            marker_offset = Some(offset + line.len());
            break;
        }
        offset += line.len();
    }
    let slice = match marker_offset {
        Some(pos) => &text[pos..],
        None => {
            if !text.trim_start().starts_with('{') {
                return None;
            }
            text
        }
    };
    let brace = slice.find('{')?;
    let parsed = serde_json::Deserializer::from_str(&slice[brace..])
        .into_iter::<Value>()
        .next()?
        .ok()?;
    let id = parsed
        .get("conversationId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let log_path = parsed
        .get("logAbsoluteUri")
        .and_then(Value::as_str)
        .and_then(file_uri_to_path);
    Some((id, log_path))
}

fn parse_system_message(text: &str) -> Option<(String, String)> {
    let start = text.find("[Message]")?;
    let rest = &text[start..];
    let sender_idx = rest.find("sender=")?;
    let after_sender = &rest[sender_idx + "sender=".len()..];
    let sender_end = after_sender
        .find(|c: char| c.is_whitespace())
        .unwrap_or(after_sender.len());
    let sender = after_sender[..sender_end].trim().to_owned();
    let content_idx = rest.find("content=")?;
    let after_content = &rest[content_idx + "content=".len()..];
    let body = after_content
        .split("</SYSTEM_MESSAGE>")
        .next()
        .unwrap_or(after_content)
        .trim()
        .to_owned();
    (!sender.is_empty()).then_some((sender, body))
}

#[cfg(test)]
mod tests {
    use super::{
        Activity, AntigravitySubagentStatus, Chat, Entry, RoleInChat, Tool, ToolCallId,
        ToolCallStatus, ToolKind, resolve_antigravity_subagents_in, transcript_path_for,
    };
    use agent_client_protocol::v1::schema::{
        SessionId, ToolCall, ToolCallUpdate, ToolCallUpdateFields,
    };
    use serde_json::json;
    use url::Url;

    fn card(chat: &Chat, index: usize, live: bool) -> Activity<'_> {
        let Entry::Tools { ids } = &chat.entries[index] else {
            panic!("expected tools")
        };
        let mut activity = Activity::new(chat, index + 1, live);
        for id in ids {
            activity.record(id, &chat.tools[id]);
        }
        activity
    }

    fn event(id: &str, thread: &str, kind: &str) -> ToolCallUpdate {
        ToolCall::new(id.to_owned(), kind.to_owned())
            .name("codex/subagent")
            .status(ToolCallStatus::Completed)
            .raw_input(json!({"agentThreadId":thread, "agentPath":"/review", "kind":kind}))
            .into()
    }

    fn reply(chat: &mut Chat) {
        chat.entries.push(Entry::Message(
            RoleInChat::Agent,
            None,
            "progress".into(),
            None,
        ));
    }

    #[test]
    fn codex_completion_reaches_earlier_cards_and_survives_cache_restore() {
        let mut chat = Chat::default();
        chat.tool_update(event("start", "a", "started"));
        chat.tool_update(event("same-path", "b", "started"));
        reply(&mut chat);
        chat.tool_update(event("send", "a", "interacted"));
        assert!(card(&chat, 0, true).agents[0].active);
        assert!(card(&chat, 2, true).agents[0].active);
        reply(&mut chat);
        chat.tool_update(event("end", "a", "completed"));
        for index in [0, 2] {
            let activity = card(&chat, index, true);
            assert_eq!(activity.agents[0].status, "Completed");
            assert!(!activity.agents[0].active);
        }
        assert!(card(&chat, 0, true).agents[1].active);
        reply(&mut chat);
        chat.tool_update(event("follow-up", "a", "interacted"));
        assert!(card(&chat, 6, true).agents[0].active);
        assert_eq!(card(&chat, 0, true).agents[0].status, "Completed");

        let cache = super::cache::CachedSession::from_chat(SessionId::new("test"), &chat).unwrap();
        let mut restored = Chat::default();
        cache.apply_to(&mut restored, None, "test");
        assert_eq!(card(&restored, 0, false).agents[0].status, "Completed");
        assert_eq!(card(&restored, 0, false).agents[1].status, "Started");
        assert_eq!(card(&restored, 6, false).agents[0].status, "Sent");
        for index in [0, 2, 4, 6] {
            assert!(
                !card(&restored, index, false)
                    .agents
                    .iter()
                    .any(|a| a.active)
            );
        }
    }

    #[test]
    fn codex_wait_updates_each_thread_without_overwriting_earlier_outcomes() {
        let mut chat = Chat::default();
        chat.tool_update(
            ToolCall::new("spawn", "Start")
                .name("codex/subagent")
                .status(ToolCallStatus::Completed)
                .raw_output(json!({"a":{"status":"pendingInit"},"b":{"status":"running"}}))
                .into(),
        );
        reply(&mut chat);
        chat.tool_update(ToolCall::new("wait", "Wait").name("codex/subagent").into());
        assert!(card(&chat, 0, true).agents.iter().all(|agent| agent.active));
        chat.tool_update(ToolCallUpdate::new(
            ToolCallId::new("wait"),
            ToolCallUpdateFields::new()
                .status(ToolCallStatus::Completed)
                .raw_output(json!({"a":{"status":"errored"}, "b":{"status":"interrupted"}})),
        ));
        reply(&mut chat);
        chat.tool_update(event("resume", "a", "interacted"));
        reply(&mut chat);
        chat.tool_update(event("finish", "a", "completed"));
        let first = card(&chat, 0, true);
        assert_eq!(first.agents[0].status, "Failed");
        assert_eq!(first.agents[1].status, "Interrupted");
        assert_eq!(card(&chat, 4, true).agents[0].status, "Completed");
    }

    #[test]
    fn agent_state_is_separate_from_the_status_of_the_spawn_call() {
        let spawn_id = ToolCallId::new("spawn");
        let wait_id = ToolCallId::new("wait");
        let spawn = Tool {
            name: Some("codex/subagent".into()),
            status: ToolCallStatus::Completed,
            input: Some(json!({"prompt":"检查依赖", "model":"test-model"})),
            output: Some(json!({"a":{"status":"pendingInit","message":null}})),
            ..Default::default()
        };
        let wait = Tool {
            name: Some("codex/subagent".into()),
            output: Some(
                json!({"a":{"status":"completed","message":"核对完成"},"b":{"status":"errored"}}),
            ),
            ..Default::default()
        };
        let chat = Chat::default();
        let mut activity = Activity::new(&chat, 0, true);
        activity.record(&spawn_id, &spawn);
        assert_eq!(activity.agents[0].status, "Dispatched");
        activity.record(&wait_id, &wait);
        assert_eq!(activity.agents.len(), 2);
        assert_eq!(activity.agents[0].task, "检查依赖");
        assert_eq!(activity.agents[0].model, Some("test-model"));
        assert_eq!(activity.agents[0].result, Some("核对完成"));
        assert_eq!(activity.agents[1].status, "Failed");
        let mut fields = Vec::new();
        wait.append_subagent_search_fields(None, &mut fields);
        assert!(fields.iter().any(|field| field.contains("核对完成")));
    }

    #[test]
    fn resolves_antigravity_subagent_lifecycle_from_parent_and_child_transcripts() {
        let temp = tempfile::tempdir().unwrap();
        let brain = temp.path();
        let parent_id = "parent-1234";
        let child_id = "child-5678";
        let parent_log = transcript_path_for(brain, parent_id).unwrap();
        let child_log = transcript_path_for(brain, child_id).unwrap();
        std::fs::create_dir_all(parent_log.parent().unwrap()).unwrap();
        std::fs::create_dir_all(child_log.parent().unwrap()).unwrap();

        let child_uri = Url::from_file_path(&child_log).unwrap().to_string();
        let parent_spawn = json!({
            "step_index": 10,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [{
                "name": "invoke_subagent",
                "args": {
                    "Role": "\"Quick Manifest Inspector\"",
                    "TypeName": "\"research\"",
                    "Prompt": "\"Read Cargo.toml and summarize.\""
                }
            }]
        });
        let parent_created = json!({
            "step_index": 11,
            "type": "GENERIC",
            "status": "DONE",
            "content": format!(
                "Created the following subagent:\n{{\n  \"conversationId\": \"{child_id}\",\n  \"logAbsoluteUri\": \"{child_uri}\"\n}}"
            )
        });
        std::fs::write(&parent_log, format!("{parent_spawn}\n{parent_created}\n")).unwrap();

        let call_id = ToolCallId::new("call_1");
        let tool = Tool {
            title: "Run invoke_subagent".into(),
            kind: ToolKind::Other,
            name: Some("invoke_subagent".into()),
            status: ToolCallStatus::Completed,
            input: Some(json!({
                "Role": "Quick Manifest Inspector",
                "TypeName": "research",
                "Prompt": "Read Cargo.toml and summarize."
            })),
            ..Default::default()
        };
        let queries = vec![tool.invoke_query(&call_id).unwrap()];

        // 1. Subagent is running a tool call.
        let child_running = json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "model": "gemini-4-neon-high",
            "tool_calls": [{"name": "read_file", "args": {"Path": "\"Cargo.toml\""}}]
        });
        std::fs::write(&child_log, format!("{child_running}\n")).unwrap();
        let states = resolve_antigravity_subagents_in(brain, parent_id, &queries);
        let st = &states[&call_id];
        assert_eq!(st.status, AntigravitySubagentStatus::Running);
        assert_eq!(st.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(st.step_hint.as_deref(), Some("Reading file"));
        assert_eq!(st.conversation_id.as_deref(), Some(child_id));

        // 2. Subagent sends result and parent receives SYSTEM_MESSAGE.
        let parent_reply = json!({
            "step_index": 12,
            "type": "SYSTEM_MESSAGE",
            "status": "DONE",
            "content": format!(
                "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-17T02:26:06Z sender={child_id} priority=MESSAGE_PRIORITY_HIGH content=Package: yi-code (36 deps)\n</SYSTEM_MESSAGE>"
            )
        });
        std::fs::write(
            &parent_log,
            format!("{parent_spawn}\n{parent_created}\n{parent_reply}\n"),
        )
        .unwrap();
        let states = resolve_antigravity_subagents_in(brain, parent_id, &queries);
        let st = &states[&call_id];
        assert_eq!(st.status, AntigravitySubagentStatus::Completed);
        assert_eq!(st.result.as_deref(), Some("Package: yi-code (36 deps)"));

        let chat = Chat {
            subagent_states: states,
            ..Chat::default()
        };
        let st = &chat.subagent_states[&call_id];
        let mut activity = Activity::new(&chat, 0, true);
        activity.record(&call_id, &tool);
        assert_eq!(activity.agents.len(), 1);
        assert_eq!(activity.agents[0].task, "Quick Manifest Inspector");
        assert_eq!(activity.agents[0].badge, Some("research"));
        assert_eq!(activity.agents[0].model, Some("gemini-4-neon-high"));
        assert_eq!(activity.agents[0].status, "Completed");
        assert_eq!(
            activity.agents[0].result,
            Some("Package: yi-code (36 deps)")
        );
        let mut fields = Vec::new();
        tool.append_subagent_search_fields(Some(st), &mut fields);
        assert!(fields.iter().any(|field| field.contains("36 deps")));

        // Embedded log snippets from read_file must not be misparsed as spawn responses.
        let fake_read = "Showing lines 1-2 of 2\n1: {\"content\":\"Created the following subagent:\\n{\\\"conversationId\\\":\\\"fake\\\"}\"}";
        assert!(super::parse_created_subagent_json(fake_read).is_none());
    }
}
