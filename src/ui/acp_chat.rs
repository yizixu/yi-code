use super::*;
use crate::{
    acp,
    attachment::{Attachments, ImageAttachment},
    question::{Answer, Question},
    store::{
        Bot, Conversation, Library, MessageQueues, PermissionMode, QueuedMessage, ReplyTiming,
        ReplyTimings,
    },
};
use agent_client_protocol::v1::schema::{
    AvailableCommand, ContentBlock, PermissionOptionId, PermissionOptionKind,
    RequestPermissionRequest, SessionConfigId, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigSelectOption, SessionConfigSelectOptions,
    SessionConfigValueId, SessionId, SessionUpdate, StopReason, ToolCallContent, ToolCallId,
    ToolCallLocation, ToolCallStatus,
};
use gpui::{
    base::motion::{Easing, Transition, transition},
    component::{
        menu::{DropdownMenu, PopupMenuItem},
        popover::{Popover, PopoverState},
        scroll::ScrollableElement,
        skeleton::Skeleton,
        spinner::Spinner,
    },
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;

mod attachments;
mod background;
mod cache;
pub(in crate::ui) mod cli;
mod collaboration;
mod collaboration_card;
pub(in crate::ui) mod composer;
mod details;
pub(super) mod groups;
mod links;
mod plan;
mod questions;
mod queue;
mod references;
mod replay;
mod replies;
mod transcript;
use attachments::{AttachmentSource, DraftAttachment};
pub(super) use attachments::{ImagePreview, ImagePreviewItem};
use composer::{LocalCommand, PopupAction, PopupItem, PopupState, WorkspaceEntry};
use replies::{MessageReplies, ReplyOutcome};
use transcript::{Entry, MessageDetails, ReplyKeys, RoleInChat, SteerStatus, Tool, Transcript};

const APPROVAL_MAX_HEIGHT: f32 = 210.;
const REGENERATE_PROMPT_PREFIX: &str =
    "请针对我上一条请求重新生成一次回复（尝试更清晰或不同的实现方案）：\n\n";
const REGENERATE_DISPLAY_PREFIX: &str = "↻ 重新生成\n\n";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ChatSurface {
    #[default]
    Main,
    Side,
}

impl ChatSurface {
    const fn index(self) -> usize {
        match self {
            Self::Main => 0,
            Self::Side => 1,
        }
    }

    fn is_compact(self) -> bool {
        self == Self::Side
    }

    fn id(self, base: &'static str) -> SharedString {
        match self {
            Self::Main => SharedString::from(base),
            Self::Side => SharedString::from(format!("{base}-side")),
        }
    }
}

#[derive(Clone)]
pub(super) enum ChatAction {
    Open(String),
    Send(String, Uuid),
    Steer(String, Uuid, bool),
    AddAttachments(String, Uuid),
    TriggerMention(String),
    Queued(String, Uuid, Uuid, QueuedAction),
    ReorderQueued(String, Uuid, Uuid, Uuid),
    ResumeQueue(String, Uuid),
    SetConfig(String, Uuid, SessionConfigId, SessionConfigValueId),
    Cancel(String, Uuid),
    Decide(String, Uuid, Uuid, PermissionOptionId),
    SelectQuestionTab(String, Uuid, Uuid, usize),
    SelectAnswer(String, Uuid, Uuid, usize, usize),
    SubmitAnswer(String, Uuid, Uuid, bool),
    ScrollToBottom(String),
    ToggleActivity(String, Uuid, usize, bool),
    ToggleThought(String, Uuid, usize),
    ToggleTool(String, Uuid, ToolCallId),
    SearchStep(isize),
    CloseSearch,
    ExportMarkdown(String),
    Regenerate(String, Uuid, usize),
    ForkFrom(String, Uuid, usize),
    ClearForkSeed(String),
    ToggleForkHistory(String),
    OpenForkOrigin(String),
    TogglePlan(String),
    SelectPlan(String, usize),
    DismissPlan(String),
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct ForkTurn {
    pub(super) speaker: String,
    pub(super) body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct ForkSeed {
    pub(super) origin_name: String,
    pub(super) origin_slug: Option<String>,
    pub(super) message_count: usize,
    pub(super) omitted_count: usize,
    pub(super) context_prompt: String,
    pub(super) turns: Vec<ForkTurn>,
}

#[derive(Clone, Copy)]
pub(super) enum QueuedAction {
    Steer,
    MoveToFront,
    Edit,
    Remove,
}

pub(super) fn task(view: &View) -> Option<&Conversation> {
    view.library.session()
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Offline,
    Connecting,
    LoadingConfig,
    Saving,
    Idle,
    SwitchingModel,
    SwitchingMode,
    RestoringMode,
    Prompting,
    Cancelling,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum SessionStatus {
    Approval,
    Question,
    Failed,
    Running,
    Connecting,
    Queued,
    Unread,
    Ready,
    Offline,
}

impl SessionStatus {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Approval => "待审批",
            Self::Question => "待回答",
            Self::Failed => "有错误",
            Self::Running => "运行中",
            Self::Connecting => "连接中",
            Self::Queued => "有排队消息",
            Self::Unread => "已完成 · 未读",
            Self::Ready => "空闲",
            Self::Offline => "未连接",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NextUnread {
    pub(super) slug: String,
    pub(super) session_name: String,
    pub(super) workspace_name: String,
    pub(super) same_workspace: bool,
}

pub(super) fn select_next_unread<T: Ord>(
    library: &Library,
    unread_at: impl Fn(&Conversation) -> Option<T>,
) -> Option<NextUnread> {
    let current_workspace_id = library.workspace().map(|w| w.id.as_str());
    let active_slug = library.session().map(|s| s.slug.as_str());
    let mut best_same: Option<(T, NextUnread)> = None;
    let mut best_other: Option<(T, NextUnread)> = None;
    for (project, workspace) in library.workspaces() {
        let same_workspace = current_workspace_id == Some(workspace.id.as_str());
        let workspace_label = if project.scratch {
            "对话".to_owned()
        } else {
            workspace.name.clone()
        };
        for session in &workspace.sessions {
            if session.archived
                || (!project.scratch && session.closed)
                || Some(session.slug.as_str()) == active_slug
            {
                continue;
            }
            let Some(completed_at) = unread_at(session) else {
                continue;
            };
            let candidate = NextUnread {
                slug: session.slug.clone(),
                session_name: session.name.clone(),
                workspace_name: workspace_label.clone(),
                same_workspace,
            };
            let slot = if same_workspace {
                &mut best_same
            } else {
                &mut best_other
            };
            if slot.as_ref().is_none_or(|(at, _)| completed_at < *at) {
                *slot = Some((completed_at, candidate));
            }
        }
    }
    best_same.or(best_other).map(|(_, target)| target)
}

fn composer_placeholder(send_key: SendKey) -> String {
    match send_key {
        SendKey::Enter => "继续对话，@ 引用会话、模型或文件，/ 使用命令".into(),
        SendKey::ControlEnter => {
            "继续对话，@ 引用会话、模型或文件，/ 使用命令（Ctrl+Enter 发送）".into()
        }
    }
}

fn side_composer_placeholder(send_key: SendKey) -> String {
    match send_key {
        SendKey::Enter => "给协作会话发消息，@ 引用，/ 命令".into(),
        SendKey::ControlEnter => "给协作会话发消息（Ctrl+Enter 发送）".into(),
    }
}

impl Phase {
    fn is_opening(&self) -> bool {
        matches!(self, Self::Connecting | Self::LoadingConfig | Self::Saving)
    }

    fn is_running(&self) -> bool {
        matches!(self, Self::Prompting | Self::Cancelling)
    }

    fn accepts_input(&self) -> bool {
        *self == Self::Idle || self.is_running()
    }

    pub(super) fn accepts_draft(&self) -> bool {
        *self != Self::Offline
    }
}

struct Permission {
    token: Uuid,
    request: Box<RequestPermissionRequest>,
}

struct SelectConfig {
    id: SessionConfigId,
    category: SessionConfigOptionCategory,
    current: SessionConfigValueId,
    choices: Vec<SessionConfigSelectOption>,
}

impl SelectConfig {
    fn current_name(&self) -> &str {
        self.choices
            .iter()
            .find(|c| c.value == self.current)
            .map_or(self.current.0.as_ref(), |c| c.name.as_str())
    }

    fn from_category(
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReadingState {
    #[default]
    Following,
    History,
    UnreadReply,
}

struct ActiveTurn {
    first_entry: usize,
    started_at: Instant,
    finished: Option<ReplyTiming>,
    messages: Vec<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ScheduledSessionConfig {
    pub(super) model: Option<String>,
    pub(super) effort: settings::DefaultThoughtLevel,
    pub(super) fast: Option<bool>,
    pub(super) full_access: bool,
}

#[derive(Clone, Debug)]
enum DefaultConfigStep {
    Model(String),
    ThoughtLevel(settings::DefaultThoughtLevel),
    Fast(bool),
    FullAccess,
}

impl DefaultConfigStep {
    fn category(&self) -> SessionConfigOptionCategory {
        match self {
            Self::Model(_) => SessionConfigOptionCategory::Model,
            Self::ThoughtLevel(_) => SessionConfigOptionCategory::ThoughtLevel,
            Self::Fast(_) => SessionConfigOptionCategory::Speed,
            Self::FullAccess => SessionConfigOptionCategory::Mode,
        }
    }

    fn selection(&self, chat: &Chat) -> Option<(SessionConfigId, SessionConfigValueId)> {
        let (slot, value) = match self {
            Self::Model(target) => {
                let Some(slot) = chat.models.as_ref() else {
                    if !chat.supports_fallback_model() {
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
    fn speed_value(&self, fast: bool) -> Option<SessionConfigValueId> {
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

fn configured_default_model_for<'a>(
    library: &'a Library,
    defaults: &'a settings::ChatDefaults,
    task: &Conversation,
) -> Option<&'a str> {
    task.bot_id
        .and_then(|id| library.global_bot(id))
        .filter(|bot| bot.agent == task.agent)
        .and_then(|b| b.defaults.model.as_deref())
        .or_else(|| defaults.default_model(task.agent))
        .map(str::trim)
        .filter(|model| !model.is_empty())
}

fn resolve_known_model_value(
    known_models: &BTreeMap<String, Vec<state_store::CachedModelChoice>>,
    agent: Agent,
    target: &str,
) -> String {
    let trimmed = target.trim();
    known_models
        .get(settings::provider_config_key(agent))
        .and_then(|models| {
            models
                .iter()
                .find(|m| m.value.eq_ignore_ascii_case(trimmed))
                .or_else(|| models.iter().find(|m| m.name.eq_ignore_ascii_case(trimmed)))
                .map(|m| m.value.clone())
        })
        .unwrap_or_else(|| trimmed.to_owned())
}

fn cached_model_config_id(
    provider_configs: &HashMap<Agent, serde_json::Value>,
    agent: Agent,
) -> SessionConfigId {
    provider_configs
        .get(&agent)
        .and_then(|value| value.as_array())
        .and_then(|items| {
            items.iter().find_map(|item| {
                (item.get("category").and_then(serde_json::Value::as_str) == Some("model"))
                    .then(|| item.get("key").and_then(serde_json::Value::as_str))
                    .flatten()
                    .filter(|key| !key.is_empty())
                    .map(SessionConfigId::new)
            })
        })
        .unwrap_or_else(|| SessionConfigId::new("model"))
}

fn fallback_model_config_for(
    library: &Library,
    defaults: &settings::ChatDefaults,
    known_models: &BTreeMap<String, Vec<state_store::CachedModelChoice>>,
    provider_configs: &HashMap<Agent, serde_json::Value>,
    task: &Conversation,
    chat: &Chat,
) -> Option<Arc<SelectConfig>> {
    if chat.models.is_some()
        || matches!(
            chat.phase,
            Phase::Offline | Phase::Connecting | Phase::LoadingConfig
        )
    {
        return None;
    }
    let configured = chat
        .fallback_model
        .as_ref()
        .map(|v| v.0.as_ref())
        .or_else(|| configured_default_model_for(library, defaults, task))
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if configured.is_none() && !chat.supports_fallback_model() {
        return None;
    }
    let mut choices: Vec<SessionConfigSelectOption> = known_models
        .get(settings::provider_config_key(task.agent))
        .into_iter()
        .flatten()
        .map(|choice| SessionConfigSelectOption::new(choice.value.clone(), choice.name.clone()))
        .collect();
    let current = if let Some(target) = configured {
        if let Some(matched) = choices
            .iter()
            .find(|c| c.value.0.eq_ignore_ascii_case(target))
            .or_else(|| choices.iter().find(|c| c.name.eq_ignore_ascii_case(target)))
        {
            matched.value.clone()
        } else {
            let value = SessionConfigValueId::new(target.to_owned());
            choices.insert(
                0,
                SessionConfigSelectOption::new(target.to_owned(), target.to_owned()),
            );
            value
        }
    } else {
        if choices.is_empty() {
            return None;
        }
        SessionConfigValueId::new("")
    };
    Some(Arc::new(SelectConfig {
        id: cached_model_config_id(provider_configs, task.agent),
        category: SessionConfigOptionCategory::Model,
        current,
        choices,
    }))
}

#[derive(Debug, PartialEq, Eq)]
struct ModelSelectorTriggerState {
    label: String,
    loading: bool,
    can_open: bool,
}

#[allow(clippy::too_many_arguments)]
fn model_selector_trigger_state(
    display_agent: Agent,
    phase: &Phase,
    showing_cache: bool,
    switching_provider: bool,
    switching_model: bool,
    current_model_name: Option<&str>,
    can_switch_provider: bool,
    has_selectable_models: bool,
) -> ModelSelectorTriggerState {
    let is_connecting =
        switching_provider || matches!(phase, Phase::Connecting | Phase::LoadingConfig);
    let loading = is_connecting || switching_model;
    let label = if switching_provider {
        format!("切换至 {}…", display_agent.name())
    } else if matches!(phase, Phase::Connecting) && showing_cache {
        "正在恢复会话…".to_owned()
    } else if matches!(phase, Phase::Connecting) {
        format!("连接 {}…", display_agent.name())
    } else if matches!(phase, Phase::LoadingConfig) {
        format!("加载 {} 模型…", display_agent.name())
    } else if switching_model {
        current_model_name
            .map(str::to_owned)
            .unwrap_or_else(|| "切换模型中…".to_owned())
    } else if let Some(name) = current_model_name {
        name.to_owned()
    } else if can_switch_provider {
        display_agent.name().to_owned()
    } else if matches!(phase, Phase::Offline) {
        "连接后选择模型".to_owned()
    } else {
        "运行时默认模型".to_owned()
    };
    let can_open = can_switch_provider || has_selectable_models;
    ModelSelectorTriggerState {
        label,
        loading,
        can_open,
    }
}

#[derive(Default)]
struct Chat {
    generation: Uuid,
    connection: Option<acp::worker::Client>,
    session: Option<acp::SavedSession>,
    restore: Option<acp::Restore>,
    models: Option<Arc<SelectConfig>>,
    fallback_model: Option<SessionConfigValueId>,
    thoughts: Option<Arc<SelectConfig>>,
    speeds: Option<Arc<SelectConfig>>,
    modes: Option<Arc<SelectConfig>>,
    requested_mode: Option<PermissionMode>,
    pending_defaults: VecDeque<DefaultConfigStep>,
    applying_default: bool,
    defaults_enqueued: bool,
    phase: Phase,
    entries: Vec<Entry>,
    activity_expanded: HashMap<usize, bool>,
    turn_timings: HashMap<usize, MessageDetails>,
    active_turn: Option<ActiveTurn>,
    group_turn: Option<Uuid>,
    group_result: Option<groups::GroupResult>,
    message_replies: MessageReplies,
    notification_turn: Option<Uuid>,
    helper_finished: bool,
    helper_retry_after: Option<Instant>,
    tools: HashMap<ToolCallId, Tool>,
    subagent_states: HashMap<ToolCallId, transcript::subagents::AntigravitySubagentState>,
    subagent_poll: Option<Task<()>>,
    subagent_poll_generation: Uuid,
    subagent_poll_count: usize,
    permissions: Vec<Permission>,
    questions: VecDeque<questions::QuestionCard>,
    plan: plan::PlanState,
    queue_error: Option<String>,
    reply_timings: Option<ReplyTimings>,
    reply_keys: ReplyKeys,
    timing_error: Option<String>,
    draft: String,
    draft_attachments: Vec<DraftAttachment>,
    pending_fork: Option<ForkSeed>,
    pub(super) fork_context: Option<ForkSeed>,
    pub(super) fork_expanded: bool,
    attachment_import: Option<Uuid>,
    attachment_error: Option<String>,
    available_commands: Vec<AvailableCommand>,
    usage: acp::ContextUsage,
    injected_prompt: Option<String>,
    connected_at: Option<chrono::DateTime<chrono::Local>>,
    transcript: Transcript,
    reading: ReadingState,
    unread_completed_at: Option<chrono::DateTime<chrono::Local>>,
    last_activity_at: Option<chrono::DateTime<chrono::Local>>,
    error: Option<String>,
    exiting_landing: bool,
    /// Set once the empty landing layout has been shown for this chat, so a
    /// brand-new session that briefly reports a saved session while loading
    /// config / saving never bounces back into the "restoring" layout.
    landing_latched: std::cell::Cell<bool>,
    send_on_connect: bool,
    cli_job: Option<cli::CliConfigJob>,
    showing_cache: bool,
    cache_session: Option<SessionId>,
    cache_loading_session: Option<SessionId>,
    replay_staging: Option<Box<Chat>>,
    ready_buffer: Option<Box<replay::ReplayBuffer>>,
}

struct ReconcileOutcome {
    transcript_replaced: bool,
    should_save_cache: bool,
}

impl Chat {
    fn restore_mode(&mut self, saved: Option<&PermissionMode>) {
        let Some(saved) = saved else { return };
        let Some(modes) = self.modes.as_ref().filter(|modes| {
            modes.id == saved.id
                && modes
                    .choices
                    .iter()
                    .any(|choice| choice.value == saved.value)
        }) else {
            self.error = Some("上次选择的权限模式在当前运行时不可用，请重新选择。".into());
            return;
        };
        if modes.current != saved.value
            && self.send(acp::Input::SetConfig(
                saved.id.clone(),
                saved.value.clone(),
                SessionConfigOptionCategory::Mode,
            ))
        {
            self.requested_mode = Some(saved.clone());
            self.phase = Phase::RestoringMode;
        }
    }

    fn supports_fallback_model(&self) -> bool {
        self.modes.is_some()
            || self.thoughts.is_some()
            || self.speeds.is_some()
            || self.restore != Some(acp::Restore::Unavailable)
    }

    fn enqueue_missing_model_default(&mut self, model: &str) {
        let model = model.trim();
        if model.is_empty()
            || self.models.is_some()
            || self
                .pending_defaults
                .iter()
                .any(|step| matches!(step, DefaultConfigStep::Model(_)))
        {
            return;
        }
        self.pending_defaults
            .push_back(DefaultConfigStep::Model(model.to_owned()));
    }

    fn enqueue_defaults(
        &mut self,
        agent: Agent,
        defaults: &settings::ChatDefaults,
        bot: Option<&Bot>,
        has_saved_mode: bool,
    ) {
        if self.defaults_enqueued {
            return;
        }
        self.defaults_enqueued = true;
        if let Some(model) = bot
            .filter(|bot| bot.agent == agent)
            .and_then(|b| b.defaults.model.as_deref())
            .or_else(|| defaults.default_model(agent))
        {
            self.pending_defaults
                .push_back(DefaultConfigStep::Model(model.to_owned()));
        }
        let effort = bot
            .map(|b| b.defaults.effort)
            .filter(|level| *level != settings::DefaultThoughtLevel::Auto)
            .unwrap_or(defaults.default_thought_level);
        if effort != settings::DefaultThoughtLevel::Auto {
            self.pending_defaults
                .push_back(DefaultConfigStep::ThoughtLevel(effort));
        }
        if let Some(fast) = bot
            .filter(|b| b.agent == agent)
            .and_then(|b| b.defaults.fast)
        {
            self.pending_defaults
                .push_back(DefaultConfigStep::Fast(fast));
        }
        if !has_saved_mode && (bot.is_some() || defaults.default_full_access) {
            self.pending_defaults
                .push_back(DefaultConfigStep::FullAccess);
        }
    }

    fn enqueue_scheduled_config(
        &mut self,
        agent: Agent,
        config: ScheduledSessionConfig,
        known_models: &BTreeMap<String, Vec<state_store::CachedModelChoice>>,
    ) {
        self.pending_defaults.clear();
        self.defaults_enqueued = true;
        if let Some(model) = config
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
        {
            let target = if self.models.is_none() {
                resolve_known_model_value(known_models, agent, model)
            } else {
                model.to_owned()
            };
            self.pending_defaults
                .push_back(DefaultConfigStep::Model(target));
        }
        if config.effort != settings::DefaultThoughtLevel::Auto {
            self.pending_defaults
                .push_back(DefaultConfigStep::ThoughtLevel(config.effort));
        }
        if let Some(fast) = config.fast {
            self.pending_defaults
                .push_back(DefaultConfigStep::Fast(fast));
        }
        if config.full_access {
            let already_full_access = self.modes.as_ref().is_some_and(|slot| {
                settings::match_full_access_choice(&slot.choices)
                    .is_some_and(|value| slot.current == value)
            });
            if !already_full_access {
                self.pending_defaults
                    .push_back(DefaultConfigStep::FullAccess);
            }
        }
    }

    fn drive_defaults(&mut self) -> bool {
        if self.phase != Phase::Idle {
            return false;
        }
        while let Some(step) = self.pending_defaults.front() {
            let category = step.category();
            if self.has_explicit_config(&category) {
                self.pending_defaults.pop_front();
                continue;
            }
            if matches!(
                category,
                SessionConfigOptionCategory::ThoughtLevel | SessionConfigOptionCategory::Speed
            ) && self.has_explicit_config(&SessionConfigOptionCategory::Model)
            {
                return false;
            }
            let step = self
                .pending_defaults
                .pop_front()
                .expect("default step checked");
            let Some((id, value)) = step.selection(self) else {
                continue;
            };
            let mode = (category == SessionConfigOptionCategory::Mode).then(|| PermissionMode {
                id: id.clone(),
                value: value.clone(),
            });
            if !self.send(acp::Input::SetConfig(id, value, category)) {
                return false;
            }
            self.phase = if mode.is_some() {
                Phase::SwitchingMode
            } else {
                Phase::SwitchingModel
            };
            self.requested_mode = mode;
            self.applying_default = true;
            return true;
        }
        false
    }

    fn has_explicit_config(&self, category: &SessionConfigOptionCategory) -> bool {
        self.cli_job.as_ref().is_some_and(|job| {
            job.pending.iter().any(|pair| {
                cli::resolve_config_slot(self, &pair.key)
                    .is_ok_and(|slot| &slot.category == category)
            })
        })
    }

    fn follow_reply(&mut self) {
        self.reading = ReadingState::Following;
        self.transcript.list.set_follow_mode(FollowMode::Tail);
    }

    fn can_steer(&self) -> bool {
        self.phase == Phase::Prompting
            && self.group_turn.is_none()
            && self.permissions.is_empty()
            && self.questions.is_empty()
    }

    fn add_user_message(
        &mut self,
        text: String,
        images: Vec<Arc<RenderImage>>,
        image_attachments: Vec<ImageAttachment>,
        steer: Option<SteerStatus>,
    ) {
        let now = chrono::Local::now();
        self.last_activity_at = Some(now);
        self.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            text,
            Some(MessageDetails {
                notification: self.notification_turn.filter(|_| steer.is_none()),
                ended_at: Some(now),
                elapsed: None,
                steer,
                images,
                image_attachments,
            }),
        ));
        self.record_user_images();
    }

    fn set_fork_context_preserving_origin(&mut self, mut fork: ForkSeed) {
        if fork.origin_slug.is_none() {
            fork.origin_slug = self
                .fork_context
                .as_ref()
                .and_then(|prev| prev.origin_slug.clone())
                .or_else(|| {
                    self.pending_fork
                        .as_ref()
                        .and_then(|prev| prev.origin_slug.clone())
                });
        }
        self.fork_context = Some(fork);
    }

    fn extract_fork_context_from_history(&mut self, library: &Library, slug: &str) {
        for entry in &mut self.entries {
            if let Entry::Message(RoleInChat::User, _, text, _) = entry {
                if let Some((mut fork, clean_prompt)) = parse_fork_context_message(text) {
                    if fork.origin_slug.is_none() {
                        fork.origin_slug = self
                            .fork_context
                            .as_ref()
                            .and_then(|prev| prev.origin_slug.clone())
                            .or_else(|| resolve_fork_origin_slug(library, slug, &fork.origin_name));
                    }
                    self.fork_context = Some(fork);
                    *text = clean_prompt;
                }
                break;
            }
        }
    }

    fn start_prompt(
        &mut self,
        text: String,
        attachments: Attachments,
        previews: Vec<Arc<RenderImage>>,
        message: (Uuid, bool),
    ) -> bool {
        let (fork_parsed, display_source) = match parse_fork_context_message(&text) {
            Some((fork, clean)) => (Some(fork), clean),
            None => (None, text.clone()),
        };
        let display = attachments.prompt_text(&display_source).into_owned();
        if self.start_prompt_with_display(text, display, attachments, previews, Some(message), None)
        {
            if let Some(fork) = fork_parsed {
                self.set_fork_context_preserving_origin(fork);
            }
            true
        } else {
            false
        }
    }

    fn start_prompt_with_display(
        &mut self,
        wire_text: String,
        display: String,
        attachments: Attachments,
        previews: Vec<Arc<RenderImage>>,
        message: Option<(Uuid, bool)>,
        group: Option<Uuid>,
    ) -> bool {
        let message_id = message.map(|(id, _)| id);
        let notification = message.is_some_and(|(_, notification)| notification);
        let saved_images = attachments.images.clone();
        let posted = acp::worker::Posted {
            display: display.clone(),
            notification,
            images: Vec::new(),
            message: message_id,
            group,
            steer: None,
            at: chrono::Utc::now(),
        };
        if !self.send_recorded(acp::Input::Prompt(wire_text, attachments), Some(posted)) {
            return false;
        }
        self.group_turn = group;
        self.notification_turn = message_id.filter(|_| notification);
        self.helper_finished = false;
        self.helper_retry_after = None;
        self.phase = Phase::Prompting;
        self.error = None;
        self.add_user_message(display, previews, saved_images, None);
        self.interrupt_tools("已中断");
        if let Some(id) = message_id {
            self.message_replies.start(id, None);
        }
        self.active_turn = Some(ActiveTurn {
            first_entry: self.entries.len(),
            started_at: Instant::now(),
            finished: None,
            messages: message_id.into_iter().collect(),
        });
        true
    }

    fn save_queue(
        &mut self,
        queues: &mut MessageQueues,
        slug: &str,
        queue: VecDeque<QueuedMessage>,
    ) -> bool {
        self.queue_error = queues.replace(slug, queue).err().map(|e| format!("{e:#}"));
        self.queue_error.is_none()
    }

    fn send_steer(
        &mut self,
        id: Uuid,
        text: String,
        attachments: Attachments,
        previews: Vec<Arc<RenderImage>>,
    ) -> bool {
        let entry = self.entries.len();
        let display = attachments.prompt_text(&text).into_owned();
        let images = attachments.images.clone();
        let posted = acp::worker::Posted {
            display: display.clone(),
            notification: false,
            images: Vec::new(),
            message: Some(id),
            group: None,
            steer: Some(entry),
            at: chrono::Utc::now(),
        };
        let sent = self.send_recorded(
            acp::Input::Steer {
                entry,
                text,
                attachments,
            },
            Some(posted),
        );
        if sent {
            if let Some(turn) = &mut self.active_turn {
                turn.messages.push(id);
                self.message_replies.start(id, Some(entry));
            }
            self.add_user_message(display, previews, images, Some(SteerStatus::Pending));
            self.error = None;
            self.follow_reply();
        }
        sent
    }

    fn send_queued(
        &mut self,
        queues: &mut MessageQueues,
        slug: &str,
        index: usize,
        steer: bool,
    ) -> bool {
        let Some(mut queue) = queues.get(slug).cloned() else {
            return false;
        };
        let Some(message) = queue.remove(index) else {
            return false;
        };
        if message.notification && (steer || !self.can_receive_notification()) {
            return false;
        }
        // Commit the dequeue before handing the message to the runtime.
        if !self.save_queue(queues, slug, queue.clone()) {
            return false;
        }
        let previews: Vec<Arc<RenderImage>> = message
            .attachments
            .images
            .iter()
            .filter_map(attachments::render_image)
            .collect();
        let sent = if steer {
            self.send_steer(
                message.id,
                message.text.clone(),
                message.attachments.clone(),
                previews,
            )
        } else {
            self.start_prompt(
                message.text.clone(),
                message.attachments.clone(),
                previews,
                (message.id, message.notification),
            )
        };
        if !sent {
            queue.insert(index, message);
            self.save_queue(queues, slug, queue);
        }
        sent
    }

    fn send_on_connect(&mut self, queues: &mut Result<MessageQueues, String>, slug: &str) -> bool {
        if self.phase != Phase::Idle
            || self.cli_job.is_some()
            || !std::mem::take(&mut self.send_on_connect)
        {
            return false;
        }
        match queues {
            Ok(queues) => self.send_queued(queues, slug, 0, false),
            Err(error) => {
                self.queue_error = Some(error.clone());
                false
            }
        }
    }

    fn turn_status(&self, turn: &ActiveTurn) -> &'static str {
        if self.phase == Phase::Cancelling {
            "正在取消…"
        } else if !self.permissions.is_empty() {
            "等待审批"
        } else if !self.questions.is_empty() {
            "等待回答"
        } else {
            match self.entries[turn.first_entry..].iter().rfind(|entry| {
                !matches!(entry, Entry::Message(RoleInChat::Agent, _, text, _) if text.trim().is_empty())
            }) {
                Some(Entry::Tools { ids })
                    if ids.iter().any(|id| {
                        self.tools.get(id).is_some_and(|tool| {
                            tool.interrupted.is_none()
                                && matches!(
                                    tool.status,
                                    ToolCallStatus::Pending | ToolCallStatus::InProgress
                                )
                        })
                    }) =>
                {
                    "正在处理工具调用…"
                }
                Some(Entry::Message(RoleInChat::Agent, ..)) => "正在回复…",
                _ => "思考中",
            }
        }
    }

    fn finish_turn(&mut self, outcome: ReplyOutcome) {
        let Some(turn) = self.active_turn.take() else {
            return;
        };
        self.notification_turn = None;
        let timing = turn.finished.unwrap_or_else(|| ReplyTiming {
            completed_at_ms: chrono::Utc::now().timestamp_millis(),
            elapsed: turn.started_at.elapsed(),
        });
        self.last_activity_at = chrono::DateTime::from_timestamp_millis(timing.completed_at_ms)
            .map(|time| time.with_timezone(&chrono::Local));
        if let Some(id) = self.group_turn.take() {
            self.group_result = Some(groups::GroupResult::new(
                id,
                &self.entries[turn.first_entry..],
                &outcome,
            ));
        }
        self.message_replies
            .finish(turn.messages, &self.entries[turn.first_entry..], outcome);
        let prompt_index = turn.first_entry.saturating_sub(1);
        self.turn_timings
            .insert(prompt_index, MessageDetails::from(timing));
        let mut last_reply = None;
        for entry in &mut self.entries[prompt_index..] {
            let key = self.reply_keys.key(entry);
            if let Entry::Message(RoleInChat::Agent, _, text, details) = entry
                && !text.trim().is_empty()
            {
                last_reply = Some((key, details));
            }
        }
        if let Some((key, details)) = last_reply {
            *details = Some(MessageDetails::from(timing));
            if let (Some(key), Some(timings)) = (key, &mut self.reply_timings) {
                self.timing_error = timings
                    .record(key, timing)
                    .err()
                    .map(|error| format!("{error:#}"));
            }
        } else if let Some(timings) = &mut self.reply_timings
            && let Some(turn_key) = transcript::turn_timing_key(&self.entries, prompt_index)
        {
            self.timing_error = timings
                .record(turn_key, timing)
                .err()
                .map(|error| format!("{error:#}"));
        }
    }

    fn interrupt_tools(&mut self, status: &'static str) {
        for tool in self.tools.values_mut() {
            if matches!(
                tool.status,
                ToolCallStatus::Pending | ToolCallStatus::InProgress
            ) {
                tool.interrupted.get_or_insert(status);
            }
        }
    }

    fn apply_config(&mut self, config: Vec<SessionConfigOption>) {
        self.models = SelectConfig::from_category(&config, SessionConfigOptionCategory::Model);
        if self.models.is_some() {
            self.fallback_model = None;
        }
        self.thoughts =
            SelectConfig::from_category(&config, SessionConfigOptionCategory::ThoughtLevel);
        self.speeds = SelectConfig::from_category(&config, SessionConfigOptionCategory::Speed);
        self.modes = SelectConfig::from_category(&config, SessionConfigOptionCategory::Mode);
    }

    fn disconnect(&mut self, error: String) {
        self.send_on_connect = false;
        self.unread_completed_at = None;
        self.finish_turn(ReplyOutcome::Failed(error.clone()));
        self.message_replies.disconnect(&error);
        for entry in &mut self.entries {
            if let Entry::Message(_, _, _, Some(timing)) = entry
                && timing.steer == Some(SteerStatus::Pending)
            {
                timing.steer = Some(SteerStatus::Unconfirmed);
            }
        }
        self.replay_staging = None;
        self.ready_buffer = None;
        self.cache_loading_session = None;
        if self.phase.is_opening() && !self.showing_cache {
            self.entries.clear();
            self.transcript = Transcript::default();
            self.activity_expanded.clear();
            self.tools.clear();
            self.subagent_states.clear();
            self.subagent_poll = None;
            self.subagent_poll_generation = Uuid::nil();
            self.subagent_poll_count = 0;
        }
        self.phase = Phase::Offline;
        self.interrupt_tools("连接已断开，结果待核对");
        self.connection = None;
        self.models = None;
        self.fallback_model = None;
        self.thoughts = None;
        self.speeds = None;
        self.modes = None;
        self.requested_mode = None;
        self.pending_defaults.clear();
        self.applying_default = false;
        self.defaults_enqueued = false;
        self.permissions.clear();
        self.questions.clear();
        if let Some(job) = self.cli_job.take() {
            let _ = job.reply.send(Err(anyhow::anyhow!("{error}")));
        }
        self.error = Some(error);
    }

    fn reconcile_replay_staging(
        &mut self,
        slug: &str,
        session: &acp::SavedSession,
        restore: acp::Restore,
        agent: Option<Agent>,
        library: &Library,
        reply_timing_dir: Option<&std::path::Path>,
    ) -> ReconcileOutcome {
        let Some(mut staging) = self.replay_staging.take() else {
            return ReconcileOutcome {
                transcript_replaced: false,
                should_save_cache: false,
            };
        };
        if staging.entries.is_empty() && restore != acp::Restore::Load {
            if let Some(agent) = agent {
                if agent != Agent::CodexChat {
                    staging.reply_keys = ReplyKeys::antigravity();
                }
                if let Some(dir) = reply_timing_dir {
                    match ReplyTimings::load(dir, slug, &session.id) {
                        Ok(timings) => staging.reply_timings = Some(timings),
                        Err(error) => staging.timing_error = Some(format!("{error:#}")),
                    }
                }
            }
        } else {
            staging.extract_fork_context_from_history(library, slug);
            if restore == acp::Restore::Load
                && let Some(agent) = agent
            {
                if agent != Agent::CodexChat {
                    staging.mark_acp_history_replies();
                    staging.reply_keys = ReplyKeys::antigravity();
                }
                if let Some(dir) = reply_timing_dir {
                    match ReplyTimings::load(dir, slug, &session.id) {
                        Ok(timings) => staging.restore_reply_timings(timings),
                        Err(error) => staging.timing_error = Some(format!("{error:#}")),
                    }
                }
            }
        }
        let buffer = replay::ReplayBuffer {
            entries: staging.entries,
            tools: staging.tools,
            turn_timings: staging.turn_timings,
            plan: staging.plan,
            usage: staging.usage,
            fork_context: staging.fork_context,
            last_activity_at: staging.last_activity_at,
            reply_keys: staging.reply_keys,
            reply_timings: staging.reply_timings,
            timing_error: staging.timing_error,
        };
        self.reconcile_replay_buffer(slug, session, restore, library, buffer)
    }

    /// Reconciles a background-prepared `ReplayBuffer` into `self` on the UI thread while
    /// preserving the user's scroll position, parsed Markdown cache, and UI expansion toggles.
    fn reconcile_replay_buffer(
        &mut self,
        slug: &str,
        session: &acp::SavedSession,
        restore: acp::Restore,
        library: &Library,
        mut buffer: replay::ReplayBuffer,
    ) -> ReconcileOutcome {
        if let Some(fork) = &mut buffer.fork_context
            && fork.origin_slug.is_none()
        {
            fork.origin_slug = self
                .fork_context
                .as_ref()
                .and_then(|prev| prev.origin_slug.clone())
                .or_else(|| resolve_fork_origin_slug(library, slug, &fork.origin_name));
        }

        if !self.showing_cache {
            self.entries = buffer.entries;
            self.tools = buffer.tools;
            self.turn_timings = buffer.turn_timings;
            self.plan = buffer.plan;
            self.usage.merge(buffer.usage);
            if buffer.fork_context.is_some() {
                self.fork_context = buffer.fork_context;
            }
            if buffer.last_activity_at.is_some() {
                self.last_activity_at = buffer.last_activity_at;
            }
            self.reply_keys = buffer.reply_keys;
            self.reply_timings = buffer.reply_timings;
            self.timing_error = buffer.timing_error;
            self.cache_session = Some(session.id.clone());
            return ReconcileOutcome {
                transcript_replaced: false,
                should_save_cache: restore != acp::Restore::Unavailable && !self.entries.is_empty(),
            };
        }

        let same_session = self.cache_session.as_ref() == Some(&session.id);
        if buffer.entries.is_empty() && restore != acp::Restore::Load {
            if same_session {
                self.usage.merge(buffer.usage);
                if !buffer.plan.plans.is_empty() && buffer.plan.plans != self.plan.plans {
                    let prev_revision = self.plan.revision;
                    self.plan = buffer.plan;
                    self.plan.revision = self.plan.revision.max(prev_revision).wrapping_add(1);
                }
                self.reply_keys = buffer.reply_keys;
                self.timing_error = buffer.timing_error;
                if let Some(timings) = buffer.reply_timings {
                    self.attach_reply_timings_preserving(timings);
                }
                self.showing_cache = false;
                return ReconcileOutcome {
                    transcript_replaced: false,
                    should_save_cache: false,
                };
            }
            self.entries.clear();
            self.tools.clear();
            self.subagent_states.clear();
            self.subagent_poll = None;
            self.subagent_poll_generation = Uuid::nil();
            self.subagent_poll_count = 0;
            self.turn_timings.clear();
            self.activity_expanded.clear();
            self.plan = buffer.plan;
            self.usage = buffer.usage;
            self.fork_context = None;
            self.last_activity_at = None;
            self.reading = ReadingState::Following;
            self.transcript = Transcript::default();
            self.showing_cache = false;
            self.cache_session = None;
            return ReconcileOutcome {
                transcript_replaced: true,
                should_save_cache: true,
            };
        }

        // Tier 1 & Tier 2: identical structure OR identical prefix with newly appended tail.
        // Patch metadata, images, and full live tool payloads in-place without rebuilding
        // `Transcript` or resetting the user's scroll position.
        let prefix_len = self.entries.len();
        let can_patch_in_place = same_session
            && prefix_len > 0
            && buffer.entries.len() >= prefix_len
            && cache::same_structure_entries(&self.entries, &buffer.entries[..prefix_len]);
        if can_patch_in_place {
            let appended = buffer.entries.len() > prefix_len;
            let tail_has_agent_reply = appended
                && buffer.entries[prefix_len..].iter().any(|entry| {
                    matches!(
                        entry,
                        Entry::Message(RoleInChat::Agent, _, text, _) if !text.trim().is_empty()
                    )
                });
            let patch = cache::patch_matching_prefix(
                &mut self.entries,
                &self.tools,
                &mut self.turn_timings,
                &mut buffer.entries[..prefix_len],
                &buffer.tools,
                buffer.turn_timings,
            );
            if appended {
                self.entries.extend(buffer.entries.drain(prefix_len..));
            }
            for (id, prev_tool) in &self.tools {
                if prev_tool.expanded
                    && let Some(live_tool) = buffer.tools.get_mut(id)
                {
                    live_tool.expanded = true;
                }
            }
            self.tools = buffer.tools;
            self.subagent_poll = None;
            self.subagent_poll_generation = Uuid::nil();
            self.subagent_poll_count = 0;
            self.reply_timings = buffer.reply_timings;
            self.reply_keys = buffer.reply_keys;
            self.timing_error = buffer.timing_error;
            if buffer.last_activity_at.is_some() {
                self.last_activity_at = buffer.last_activity_at;
            }
            let mut remeasure_rows: HashSet<usize> = patch
                .remeasure_entries
                .into_iter()
                .filter_map(|idx| self.transcript.row_for_entry(idx))
                .collect();
            let mut meta_changed = patch.meaningful_change || appended;
            if buffer.fork_context != self.fork_context {
                self.fork_context = buffer.fork_context;
                remeasure_rows.insert(0);
                meta_changed = true;
            }
            if buffer.usage != acp::ContextUsage::default() && buffer.usage != self.usage {
                self.usage.merge(buffer.usage);
                meta_changed = true;
            }
            if buffer.plan.plans != self.plan.plans {
                let prev_revision = self.plan.revision;
                self.plan = buffer.plan;
                self.plan.revision = self.plan.revision.max(prev_revision).wrapping_add(1);
                meta_changed = true;
            } else if buffer.plan.anchor_entry.is_some()
                && self.plan.anchor_entry != buffer.plan.anchor_entry
            {
                self.plan.anchor_entry = buffer.plan.anchor_entry;
                meta_changed = true;
            }
            if !remeasure_rows.is_empty() {
                self.transcript.remeasure_rows(remeasure_rows);
            }
            if tail_has_agent_reply && self.reading == ReadingState::History {
                self.reading = ReadingState::UnreadReply;
            }
            self.showing_cache = false;
            return ReconcileOutcome {
                transcript_replaced: false,
                should_save_cache: meta_changed,
            };
        }

        // Tier 3: true mid-history divergence. Preserve the user's scrolled reading position
        // by re-anchoring to the matching entry in the reconciled transcript.
        let prev_reading = self.reading;
        let prev_anchor = (prev_reading != ReadingState::Following).then(|| {
            let scroll = self.transcript.list.logical_scroll_top();
            self.transcript
                .entry_index_for_row(scroll.item_ix)
                .and_then(|entry_idx| {
                    let entry = self.entries.get(entry_idx)?;
                    Some((entry_idx, cache::capture_anchor(entry), scroll.offset_in_item))
                })
        }).flatten();

        let mut next_activity_expanded = HashMap::new();
        let next_fork_expanded = cache::preserve_ui_state_parts(
            self,
            &mut buffer.entries,
            &mut buffer.tools,
            &mut next_activity_expanded,
        );
        if same_session && buffer.usage == acp::ContextUsage::default() {
            buffer.usage = self.usage.clone();
        }
        self.entries = buffer.entries;
        self.tools = buffer.tools;
        self.subagent_states.clear();
        self.subagent_poll = None;
        self.subagent_poll_generation = Uuid::nil();
        self.subagent_poll_count = 0;
        self.turn_timings = buffer.turn_timings;
        self.activity_expanded = next_activity_expanded;
        self.plan = buffer.plan;
        self.usage = buffer.usage;
        self.fork_context = buffer.fork_context;
        self.fork_expanded = next_fork_expanded;
        self.reply_timings = buffer.reply_timings;
        self.reply_keys = buffer.reply_keys;
        self.timing_error = buffer.timing_error;
        self.last_activity_at = buffer.last_activity_at;
        self.transcript = Transcript::default();
        self.showing_cache = false;
        self.cache_session = Some(session.id.clone());
        if let Some((prev_entry_idx, anchor, offset_in_item)) = prev_anchor {
            self.transcript.sync_with_plan(
                &self.entries,
                false,
                self.plan.is_visible(),
                self.plan.anchor_entry,
                self.plan.revision,
            );
            if let Some(mapped_entry) =
                cache::find_anchor_entry(&self.entries, prev_entry_idx, &anchor)
                && let Some(mapped_row) = self.transcript.row_for_entry(mapped_entry)
            {
                self.reading = prev_reading;
                self.transcript
                    .restore_scroll_anchor(mapped_row, offset_in_item);
            } else {
                self.reading = ReadingState::Following;
            }
        } else {
            self.reading = ReadingState::Following;
        }
        ReconcileOutcome {
            transcript_replaced: true,
            should_save_cache: true,
        }
    }

    fn send(&mut self, input: acp::Input) -> bool {
        self.send_recorded(input, None)
    }

    fn send_recorded(&mut self, input: acp::Input, posted: Option<acp::worker::Posted>) -> bool {
        if self
            .connection
            .as_ref()
            .is_some_and(|c| c.send(input, posted))
        {
            return true;
        }
        self.disconnect("ACP 已断开，消息发送状态请以工作树和会话为准".into());
        false
    }

    fn update(&mut self, update: SessionUpdate) {
        if let SessionUpdate::ConfigOptionUpdate(config) = update {
            self.apply_config(config.config_options);
            return;
        }
        if let SessionUpdate::AvailableCommandsUpdate(update) = update {
            self.available_commands = update.available_commands;
            return;
        }
        if let SessionUpdate::UsageUpdate(update) = update {
            self.usage.merge(acp::ContextUsage {
                context_used: Some(update.used),
                context_size: Some(update.size),
                total: None,
                last: None,
                cost_amount: update.cost.as_ref().map(|cost| cost.amount),
                cost_currency: update.cost.map(|cost| cost.currency),
            });
            return;
        }
        if let SessionUpdate::Plan(plan) = update {
            self.plan.apply_plan_at(plan, Some(self.entries.len()));
            return;
        }
        if let SessionUpdate::PlanUpdate(plan_update) = update {
            self.plan
                .apply_plan_update_at(plan_update, Some(self.entries.len()));
            return;
        }
        if let SessionUpdate::PlanRemoved(removed) = update {
            self.plan.apply_plan_removed(removed);
            return;
        }
        match update {
            SessionUpdate::UserMessageChunk(chunk) => {
                let id = chunk.message_id.map(|id| id.0.to_string());
                match chunk.content {
                    ContentBlock::Image(image) => {
                        if let Some((attachment, render)) =
                            attachments::read_message_image(image.mime_type, image.data)
                        {
                            self.user_image(id, attachment, render);
                        } else {
                            self.message(RoleInChat::User, id, "［非文本内容］".into());
                        }
                    }
                    ContentBlock::ResourceLink(link) => {
                        let is_image_link = link
                            .mime_type
                            .as_deref()
                            .is_some_and(|mime| mime.starts_with("image/"))
                            || image::ImageFormat::from_path(&link.uri).is_ok();
                        if is_image_link
                            && let Ok(url) = url::Url::parse(&link.uri)
                            && let Ok(path) = url.to_file_path()
                            && let Some((attachment, render)) =
                                attachments::load_message_image(&path)
                        {
                            self.user_image(id, attachment, render);
                        } else {
                            self.message(
                                RoleInChat::User,
                                id,
                                content(ContentBlock::ResourceLink(link)),
                            );
                        }
                    }
                    other => self.message(RoleInChat::User, id, content(other)),
                }
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                let text = content(chunk.content);
                if self.reading == ReadingState::History
                    && !self.phase.is_opening()
                    && !text.trim().is_empty()
                {
                    self.reading = ReadingState::UnreadReply;
                }
                self.message(
                    RoleInChat::Agent,
                    chunk.message_id.map(|id| id.0.to_string()),
                    text,
                );
            }
            SessionUpdate::AgentThoughtChunk(chunk) => self.message(
                RoleInChat::Thought,
                chunk.message_id.map(|id| id.0.to_string()),
                content(chunk.content),
            ),
            SessionUpdate::ToolCall(call) => self.tool_update(call.into()),
            SessionUpdate::ToolCallUpdate(update) => self.tool_update(update),
            _ => {}
        }
    }

    pub(super) fn sync_transcript(&mut self) {
        self.sync_transcript_running(self.active_turn.is_some());
    }

    pub(super) fn sync_transcript_running(&mut self, running: bool) {
        let visible = plan::should_render_plan_card(self);
        let indexed = self.transcript.indexed_entries();
        self.transcript.sync_with_plan(
            &self.entries,
            running,
            visible,
            self.plan.anchor_entry,
            self.plan.revision,
        );
        // Only entries that arrive during a live turn get an entrance animation;
        // history replays and cache restores appear instantly.
        if (running || self.phase.is_running()) && !self.phase.is_opening() && !self.showing_cache {
            self.transcript.mark_fresh(indexed..self.entries.len());
        }
    }

    fn antigravity_invoke_queries(&self) -> Vec<transcript::subagents::InvokeQuery> {
        let mut seen = HashSet::new();
        let mut queries = Vec::new();
        for entry in &self.entries {
            if let Entry::Tools { ids } = entry {
                for id in ids {
                    if seen.insert(id.clone())
                        && let Some(tool) = self.tools.get(id)
                        && let Some(query) = tool.invoke_query(id)
                    {
                        queries.push(query);
                    }
                }
            }
        }
        queries
    }

    fn antigravity_session_id(&self) -> Option<String> {
        self.session
            .as_ref()
            .map(|s| s.id.0.to_string())
            .or_else(|| self.cache_session.as_ref().map(|id| id.0.to_string()))
    }

    fn needs_subagent_sync(&self, queries: &[transcript::subagents::InvokeQuery]) -> bool {
        !queries.is_empty()
            && queries.iter().any(|q| {
                self.subagent_states
                    .get(&q.tool_id)
                    .is_none_or(|state| !state.status.is_terminal())
            })
    }
}

pub(super) struct Chats {
    pub input: Entity<TextareaState>,
    pub side_input: Entity<TextareaState>,
    tasks: HashMap<String, Chat>,
    failed_cli_creations: VecDeque<cli::FailedCliCreation>,
    callback_retry: bool,
    queues: Result<MessageQueues, String>,
    reply_timing_dir: Option<PathBuf>,
    session_cache: Option<cache::CacheWriter>,
    attachment_dir: PathBuf,
    provider_configs: HashMap<Agent, serde_json::Value>,
    popup: PopupState,
    popup_surface: ChatSurface,
    popup_scroll: UniformListScrollHandle,
    file_index_dir: Option<PathBuf>,
    file_index: Vec<WorkspaceEntry>,
    file_index_loading: Option<PathBuf>,
    details_tab: details::DetailsTab,
    details_expanded: HashSet<details::DetailsSection>,
    instruction_files_dir: Option<PathBuf>,
    instruction_files: Vec<String>,
    pub(super) search_open: bool,
    pub(super) model_popover_open: Option<String>,
    pub(super) search_input: Entity<InputState>,
    search_matches: Vec<usize>,
    search_cursor: usize,
    search_jump_seq: u64,
    /// Measured height of the steady bottom dock (composer + cards/banners)
    /// per chat surface, used as tail clearance on the last transcript row.
    dock_heights: [std::cell::Cell<f32>; 2],
}

impl Chats {
    pub(super) fn has_open_popup(&self) -> bool {
        self.popup.is_open()
    }

    pub(super) fn close_popup_for(&mut self, surface: ChatSurface) {
        if self.popup_surface == surface {
            self.popup.close();
        }
    }

    pub(super) fn provider_busy(&self, library: &Library, agent: Agent) -> bool {
        library
            .sessions()
            .filter(|task| task.agent == agent)
            .any(|task| {
                self.tasks
                    .get(&task.slug)
                    .is_some_and(|chat| !matches!(chat.phase, Phase::Offline | Phase::Idle))
            })
    }

    pub(super) fn release_provider(&mut self, library: &Library, agent: Agent) {
        for task in library.sessions().filter(|task| task.agent == agent) {
            if let Some(chat) = self.tasks.get_mut(&task.slug)
                && chat.phase == Phase::Idle
            {
                if let Some(writer) = &self.session_cache {
                    writer.save_chat(&task.slug, chat, task.acp.as_ref());
                }
                chat.generation = Uuid::new_v4();
                chat.attachment_import = None;
                chat.connection = None;
                chat.phase = Phase::Offline;
            }
        }
    }

    pub(super) fn save_session_cache(
        &self,
        slug: &str,
        fallback_session: Option<&acp::SavedSession>,
    ) {
        if let (Some(writer), Some(chat)) = (&self.session_cache, self.tasks.get(slug)) {
            writer.save_chat(slug, chat, fallback_session);
        }
    }

    pub(super) fn flush_session_cache(&self) {
        if let Some(writer) = &self.session_cache {
            writer.flush(Duration::from_secs(2));
        }
    }

    pub(super) fn session_cache_dir(&self) -> Option<PathBuf> {
        self.session_cache
            .as_ref()
            .map(|writer| writer.dir().to_path_buf())
    }

    pub(super) fn session_cache_path(&self) -> Option<&std::path::Path> {
        self.session_cache.as_ref().map(cache::CacheWriter::dir)
    }

    pub(super) fn session_cache_flush_handle(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        self.session_cache
            .as_ref()
            .and_then(cache::CacheWriter::flush_handle)
    }

    pub(super) fn clear_auth_errors(&mut self, library: &Library, agent: Agent) {
        for task in library.sessions().filter(|task| task.agent == agent) {
            if let Some(chat) = self.tasks.get_mut(&task.slug)
                && chat.error.as_deref().is_some_and(is_auth_error)
            {
                chat.error = None;
            }
        }
    }

    pub(super) fn report_provider_login_error(
        &mut self,
        library: &Library,
        agent: Agent,
        message: String,
    ) {
        if let Some(task) = library.session()
            && task.agent == agent
            && let Some(chat) = self.tasks.get_mut(&task.slug)
            && chat.error.as_deref().is_some_and(is_auth_error)
        {
            chat.error = Some(message);
        }
    }

    pub(super) fn session_id(&self, task: &Conversation) -> Option<String> {
        self.tasks
            .get(&task.slug)
            .and_then(|chat| chat.session.as_ref())
            .or(task.acp.as_ref())
            .map(|session| session.id.0.to_string())
    }

    fn queue_first_prompt_with_attachments(
        &mut self,
        slug: &str,
        text: String,
        attachments: Attachments,
    ) -> anyhow::Result<Uuid> {
        let queues = self
            .queues
            .as_mut()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let id = Uuid::new_v4();
        queues.replace(
            slug,
            VecDeque::from([QueuedMessage {
                id,
                text,
                notification: false,
                attachments,
            }]),
        )?;
        Ok(id)
    }

    pub(super) fn arm_queue(&mut self, slug: &str) {
        self.tasks
            .entry(slug.to_owned())
            .or_default()
            .send_on_connect = true;
    }

    pub fn new(
        send_key: SendKey,
        queues: Result<MessageQueues, String>,
        reply_timing_dir: Option<PathBuf>,
        session_cache_dir: Option<PathBuf>,
        attachment_dir: PathBuf,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(2, 5)
                .submit_on_enter(send_key == SendKey::Enter)
                .placeholder(composer_placeholder(send_key))
        });
        cx.subscribe_in(&input, w, |s, _, event, w, cx| {
            match event {
                InputEvent::Change => {
                    s.sync_composer_popup_for(ChatSurface::Main, w, cx);
                    s.persist_active_draft(cx);
                }
                InputEvent::PressEnter {
                    shift,
                    secondary: false,
                } => {
                    if !*shift
                        && s.chats.popup.is_open()
                        && s.chats.popup_surface == ChatSurface::Main
                        && s.confirm_composer_popup(w, cx)
                    {
                        return;
                    }
                    if !*shift && s.settings.general.send_key == SendKey::Enter {
                        s.send_chat_input_for(ChatSurface::Main, w, cx);
                    } else {
                        let input = s.chats.input.clone();
                        input.update(cx, |input, cx| {
                            composer::continue_markdown_list_on_enter(input, w, cx);
                        });
                    }
                }
                _ => {}
            }
            cx.notify();
        })
        .detach();
        cx.observe(&input, |s, input, cx| {
            if s.view.library.active_group().is_none()
                && s.chats.popup_surface == ChatSurface::Main
                && let Some(trigger) = &s.chats.popup.trigger
                && input.read(cx).selected_range() != (trigger.range.end..trigger.range.end)
            {
                s.chats.popup.close();
                cx.notify();
            }
        })
        .detach();
        let side_input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(2, 5)
                .submit_on_enter(send_key == SendKey::Enter)
                .placeholder(side_composer_placeholder(send_key))
        });
        cx.subscribe_in(&side_input, w, |s, _, event, w, cx| {
            match event {
                InputEvent::Change => {
                    s.sync_composer_popup_for(ChatSurface::Side, w, cx);
                    s.persist_side_draft(cx);
                }
                InputEvent::PressEnter {
                    shift,
                    secondary: false,
                } => {
                    if !*shift
                        && s.chats.popup.is_open()
                        && s.chats.popup_surface == ChatSurface::Side
                        && s.confirm_composer_popup(w, cx)
                    {
                        return;
                    }
                    if !*shift && s.settings.general.send_key == SendKey::Enter {
                        s.send_chat_input_for(ChatSurface::Side, w, cx);
                    } else {
                        let input = s.chats.side_input.clone();
                        input.update(cx, |input, cx| {
                            composer::continue_markdown_list_on_enter(input, w, cx);
                        });
                    }
                }
                _ => {}
            }
            cx.notify();
        })
        .detach();
        cx.observe(&side_input, |s, input, cx| {
            if s.chats.popup_surface == ChatSurface::Side
                && let Some(trigger) = &s.chats.popup.trigger
                && input.read(cx).selected_range() != (trigger.range.end..trigger.range.end)
            {
                s.chats.popup.close();
                cx.notify();
            }
        })
        .detach();
        let diagram_notifier = crate::ui::diagram::notifier(cx);
        cx.observe(&diagram_notifier, |s, _, cx| {
            let mut changed = false;
            if let Some(slug) = task(&s.view).map(|t| t.slug.clone())
                && let Some(chat) = s.chats.tasks.get_mut(&slug)
            {
                chat.transcript.remeasure_diagram_rows(&chat.entries);
                changed = true;
            }
            if let Some(slug) = s.active_side_chat_session().map(|t| t.slug.clone())
                && let Some(chat) = s.chats.tasks.get_mut(&slug)
            {
                chat.transcript.remeasure_diagram_rows(&chat.entries);
                changed = true;
            }
            if changed {
                cx.notify();
            }
        })
        .detach();
        let search_input = cx.new(|cx| InputState::new(w, cx).placeholder("搜索当前会话消息…"));
        cx.subscribe_in(&search_input, w, |s, _, event, _, cx| {
            match event {
                InputEvent::Change => {
                    s.chats.search_cursor = 0;
                    s.update_chat_search(0, cx);
                }
                InputEvent::PressEnter { shift, .. } => {
                    s.update_chat_search(if *shift { -1 } else { 1 }, cx);
                }
                _ => {}
            }
            cx.notify();
        })
        .detach();
        Self {
            input,
            side_input,
            tasks: HashMap::new(),
            failed_cli_creations: VecDeque::new(),
            callback_retry: false,
            queues,
            reply_timing_dir,
            session_cache: session_cache_dir.map(cache::CacheWriter::new),
            attachment_dir,
            provider_configs: HashMap::new(),
            popup: PopupState::default(),
            popup_surface: ChatSurface::Main,
            popup_scroll: UniformListScrollHandle::default(),
            file_index_dir: None,
            file_index: Vec::new(),
            file_index_loading: None,
            details_tab: details::DetailsTab::default(),
            details_expanded: HashSet::new(),
            instruction_files_dir: None,
            instruction_files: Vec::new(),
            search_open: false,
            model_popover_open: None,
            search_input,
            search_matches: Vec::new(),
            search_cursor: 0,
            search_jump_seq: 0,
            dock_heights: [std::cell::Cell::new(134.), std::cell::Cell::new(120.)],
        }
    }

    pub(super) fn dock_height(&self, surface: ChatSurface) -> f32 {
        self.dock_heights[surface.index()].get()
    }

    pub(super) fn set_dock_height(&self, surface: ChatSurface, height: f32) -> bool {
        let clamped = height.clamp(64., 520.);
        let slot = &self.dock_heights[surface.index()];
        if (slot.get() - clamped).abs() > 1.0 {
            slot.set(clamped);
            true
        } else {
            false
        }
    }

    pub(super) fn load_persisted_drafts(
        &mut self,
        drafts: &std::collections::BTreeMap<String, String>,
    ) {
        for (slug, text) in drafts {
            if !text.trim().is_empty() {
                self.tasks.entry(slug.clone()).or_default().draft = text.clone();
            }
        }
    }

    pub(super) fn search_match_state(&self, row_index: usize) -> Option<bool> {
        if !self.search_open || self.search_matches.is_empty() {
            return None;
        }
        let active = self.search_matches.get(self.search_cursor).copied();
        if active == Some(row_index) {
            Some(true)
        } else if self.search_matches.contains(&row_index) {
            Some(false)
        } else {
            None
        }
    }

    pub(super) fn search_query(&self, cx: &App) -> Option<String> {
        if !self.search_open {
            return None;
        }
        let value = self.search_input.read(cx).value();
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    pub(super) fn search_jump_seq(&self) -> u64 {
        self.search_jump_seq
    }

    pub(super) fn invalidate_file_index(&mut self) {
        self.file_index_dir = None;
        self.file_index_loading = None;
    }

    pub(super) fn set_send_key(
        &self,
        send_key: SendKey,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        self.input.update(cx, |input, cx| {
            input.set_submit_on_enter(send_key == SendKey::Enter, cx);
            input.set_placeholder(composer_placeholder(send_key), w, cx);
        });
        self.side_input.update(cx, |input, cx| {
            input.set_submit_on_enter(send_key == SendKey::Enter, cx);
            input.set_placeholder(side_composer_placeholder(send_key), w, cx);
        });
    }

    pub(super) fn reset_activity_expansion(&mut self) {
        for chat in self.tasks.values_mut() {
            chat.activity_expanded.clear();
        }
    }

    pub(super) fn side_chat_preview(&self, slug: &str) -> Option<String> {
        let chat = self.tasks.get(slug)?;
        let text = chat
            .error
            .as_ref()
            .or(chat.queue_error.as_ref())
            .or_else(|| {
                chat.entries.iter().rev().find_map(|entry| match entry {
                    Entry::Message(_, _, text, _) if !text.trim().is_empty() => Some(text),
                    _ => None,
                })
            })?;
        Some(
            text.trim()
                .chars()
                .take(120)
                .collect::<String>()
                .replace(['\r', '\n'], " "),
        )
    }

    pub fn task_label(&self, task: &Conversation) -> String {
        if let Some(chat) = self.tasks.get(&task.slug) {
            if !chat.permissions.is_empty() {
                return format!("待审批 · {}", task.name);
            }
            if !chat.questions.is_empty() {
                return format!("待回答 · {}", task.name);
            }
            if chat.phase == Phase::Prompting {
                return format!("生成中 · {}", task.name);
            }
        }
        task.name.clone()
    }

    pub(super) fn session_status(&self, task: &Conversation) -> SessionStatus {
        let chat = self.tasks.get(&task.slug);
        if let Some(chat) = chat {
            if !chat.permissions.is_empty() {
                return SessionStatus::Approval;
            }
            if !chat.questions.is_empty() {
                return SessionStatus::Question;
            }
            if chat.phase.is_running() {
                return SessionStatus::Running;
            }
            if chat.phase.is_opening() {
                return SessionStatus::Connecting;
            }
            if chat.error.is_some() || chat.queue_error.is_some() {
                return SessionStatus::Failed;
            }
        }
        if self
            .queues
            .as_ref()
            .is_ok_and(|q| q.get(&task.slug).is_some())
        {
            return SessionStatus::Queued;
        }
        if chat.is_some_and(|chat| chat.unread_completed_at.is_some()) {
            return SessionStatus::Unread;
        }
        if chat.is_some_and(|chat| chat.phase != Phase::Offline) {
            SessionStatus::Ready
        } else {
            SessionStatus::Offline
        }
    }

    pub(super) fn unread_at(&self, slug: &str) -> Option<chrono::DateTime<chrono::Local>> {
        self.tasks
            .get(slug)
            .and_then(|chat| chat.unread_completed_at)
    }

    pub(super) fn last_activity_at(&self, slug: &str) -> Option<chrono::DateTime<chrono::Local>> {
        self.tasks.get(slug).and_then(|chat| chat.last_activity_at)
    }

    pub(super) fn unread_slugs(&self) -> HashSet<String> {
        self.tasks
            .iter()
            .filter(|(_, chat)| chat.unread_completed_at.is_some())
            .map(|(slug, _)| slug.clone())
            .collect()
    }

    pub(super) fn next_unread_target(&self, library: &Library) -> Option<NextUnread> {
        select_next_unread(library, |session| {
            (session.is_regular() && self.session_status(session) == SessionStatus::Unread)
                .then(|| self.unread_at(&session.slug))
                .flatten()
        })
    }

    pub fn saved(
        &mut self,
        slug: &str,
        generation: Uuid,
        error: Option<String>,
        mode: Option<&PermissionMode>,
    ) -> bool {
        if let Some(chat) = self.tasks.get_mut(slug)
            && chat.generation == generation
            && chat.phase == Phase::Saving
        {
            if let Some(error) = error {
                let message = format!("保存 ACP 会话失败。{error}");
                self.fail_cli_job(slug, &message);
                if let Some(chat) = self.tasks.get_mut(slug) {
                    chat.disconnect(message);
                }
            } else {
                chat.phase = Phase::Idle;
                chat.restore_mode(mode);
                chat.drive_defaults();
                self.drive_cli_job(slug);
                if let Some(chat) = self.tasks.get_mut(slug) {
                    if chat.phase == Phase::Idle && chat.send_on_connect(&mut self.queues, slug) {
                        chat.sync_transcript_running(true);
                    }
                    return chat.phase == Phase::Idle && chat.entries.is_empty();
                }
            }
        }
        false
    }

    pub fn permission_mode_saved(&mut self, slug: &str, generation: Uuid, error: Option<String>) {
        let mut failed = None;
        if let Some(chat) = self.tasks.get_mut(slug)
            && chat.generation == generation
            && chat.phase == Phase::SwitchingMode
        {
            chat.phase = Phase::Idle;
            if let Some(error) = error {
                let message = format!("权限模式已切换，但保存失败。{error}");
                chat.error = Some(message.clone());
                failed = Some(message);
            }
        }
        if let Some(message) = failed {
            self.fail_cli_job(slug, &message);
        } else {
            if let Some(chat) = self.tasks.get_mut(slug) {
                chat.drive_defaults();
                if chat.phase == Phase::Idle && chat.send_on_connect(&mut self.queues, slug) {
                    chat.sync_transcript_running(true);
                }
            }
            self.drive_cli_job(slug);
        }
    }

    pub(super) fn apply_scheduled_config(
        &mut self,
        slug: &str,
        agent: Agent,
        config: ScheduledSessionConfig,
        known_models: &BTreeMap<String, Vec<state_store::CachedModelChoice>>,
    ) {
        let chat = self.tasks.entry(slug.to_owned()).or_default();
        chat.enqueue_scheduled_config(agent, config, known_models);
        if chat.phase == Phase::Idle {
            chat.drive_defaults();
        }
    }

    pub fn archive(&mut self, slug: &str) {
        self.tasks.remove(slug);
    }

    pub fn reset_preserving_drafts(&mut self, slug: &str) {
        let Some(mut old) = self.tasks.remove(slug) else {
            return;
        };
        if old.draft_attachments.is_empty() {
            return;
        }
        let mut next = Chat::default();
        next.draft_attachments = std::mem::take(&mut old.draft_attachments);
        self.tasks.insert(slug.to_owned(), next);
    }

    pub fn clear_helper_finished(&mut self, slug: &str) {
        if let Some(chat) = self.tasks.get_mut(slug) {
            chat.helper_finished = false;
            chat.helper_retry_after = None;
        }
    }

    pub fn delete_session_data(&mut self, slugs: &[&str]) -> anyhow::Result<()> {
        let mut result = match &mut self.queues {
            Ok(queues) => queues.remove_sessions(slugs),
            Err(_) => Ok(()),
        };
        if let Some(dir) = &self.reply_timing_dir {
            for slug in slugs {
                result = result.and(ReplyTimings::remove(dir, slug));
            }
        }
        if let Some(writer) = &self.session_cache {
            for slug in slugs {
                writer.remove_async((*slug).to_owned());
            }
            writer.flush(Duration::from_secs(2));
        }
        result
    }

    pub fn prune(&mut self, library: &crate::store::Library) {
        self.tasks
            .retain(|slug, _| library.sessions().any(|t| !t.archived && t.slug == *slug));
    }
}

impl Workspace {
    pub(super) fn active_side_chat_session(&self) -> Option<&Conversation> {
        let slug = self.panels.active_side_chat.as_deref()?;
        self.view
            .library
            .workspace()?
            .sessions
            .iter()
            .find(|session| session.slug == slug && !session.archived && session.side_chat)
    }

    pub(super) fn chat_surface_task(&self, surface: ChatSurface) -> Option<&Conversation> {
        match surface {
            ChatSurface::Main => task(&self.view),
            ChatSurface::Side => self.active_side_chat_session(),
        }
    }

    pub(super) fn chat_surface_input(&self, surface: ChatSurface) -> &Entity<TextareaState> {
        match surface {
            ChatSurface::Main => &self.chats.input,
            ChatSurface::Side => &self.chats.side_input,
        }
    }

    pub(super) fn surface_for_slug(&self, slug: &str) -> Option<ChatSurface> {
        if self
            .active_side_chat_session()
            .is_some_and(|session| session.slug == slug)
        {
            Some(ChatSurface::Side)
        } else if task(&self.view).is_some_and(|session| session.slug == slug) {
            Some(ChatSurface::Main)
        } else {
            None
        }
    }

    pub(super) fn is_side_chat_visible(&self, slug: &str) -> bool {
        self.panels.open
            && self.active_side_tab() == Some(SideTab::SideChat)
            && self
                .active_side_chat_session()
                .is_some_and(|session| session.slug == slug)
    }

    pub(super) fn is_session_visible(&self, slug: &str) -> bool {
        if self.is_side_chat_visible(slug) {
            return true;
        }
        if let Some(id) = self.view.library.active_group() {
            self.chats
                .tasks
                .get(slug)
                .is_some_and(|chat| chat.group_turn.is_some())
                && self
                    .view
                    .library
                    .member_group(slug)
                    .is_some_and(|g| g.id == id)
        } else {
            task(&self.view).is_some_and(|session| session.slug == slug)
        }
    }

    pub(super) fn persist_side_draft(&mut self, cx: &mut Context<Self>) {
        let Some(slug) = self.panels.active_side_chat.clone() else {
            return;
        };
        let text = self.chats.side_input.read(cx).value().to_string();
        self.chats.tasks.entry(slug.clone()).or_default().draft = text.clone();
        if self.ui_state.set_draft(&slug, &text) {
            self.schedule_ui_state_save(cx);
        }
    }

    pub(super) fn set_side_input_text(
        &mut self,
        text: &str,
        focus: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chats.side_input.update(cx, |input, cx| {
            references::restore(input, text, w, cx);
            if focus {
                input.focus(w, cx);
            }
        });
        self.persist_side_draft(cx);
    }

    pub(super) fn prefill_side_chat_draft(
        &mut self,
        slug: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        self.chats.tasks.entry(slug.to_owned()).or_default().draft = text.to_owned();
        if self.ui_state.set_draft(slug, text) {
            self.schedule_ui_state_save(cx);
        }
    }

    pub(super) fn clear_prefilled_side_chat_draft(&mut self, slug: &str, cx: &mut Context<Self>) {
        self.chats.tasks.remove(slug);
        if self.ui_state.set_draft(slug, "") {
            self.schedule_ui_state_save(cx);
        }
    }

    pub(super) fn save_side_chat_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(slug) = self.panels.active_side_chat.clone() {
            let text = self.chats.side_input.read(cx).value().to_string();
            self.chats.tasks.entry(slug.clone()).or_default().draft = text.clone();
            if self.ui_state.set_draft(&slug, &text) {
                self.schedule_ui_state_save(cx);
            }
        }
    }

    pub(super) fn sync_active_side_chat(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let valid_slug = self.active_side_chat_session().map(|s| s.slug.clone());
        if valid_slug.is_none() {
            if self.panels.active_side_chat.take().is_some() {
                self.chats
                    .side_input
                    .update(cx, |input, cx| input.set_value("", w, cx));
                if self.chats.popup_surface == ChatSurface::Side {
                    self.chats.popup.close();
                }
            }
            return;
        }
        let slug = valid_slug.unwrap();
        let next_acp = self
            .active_side_chat_session()
            .and_then(|s| s.acp.clone());
        let should_hydrate = next_acp.is_some()
            && !self.ui_state.background_sessions.contains_key(&slug)
            && self
                .chats
                .tasks
                .get(&slug)
                .is_none_or(|chat| chat.phase == Phase::Offline && chat.entries.is_empty());
        if should_hydrate && let Some(saved) = &next_acp {
            self.hydrate_cached_chat(&slug, saved, cx);
        }
        let draft = self
            .chats
            .tasks
            .entry(slug.clone())
            .or_default()
            .draft
            .clone();
        self.chats
            .side_input
            .update(cx, |input, cx| references::restore(input, &draft, w, cx));
        if self.panels.open && self.active_side_tab() == Some(SideTab::SideChat) {
            if self.form.is_none() {
                if let Some(chat) = self.chats.tasks.get_mut(&slug) {
                    chat.unread_completed_at = None;
                }
                if !self.settings.open {
                    self.notices.mark_read_for_session(&slug);
                    crate::notify::clear_session_toasts(&slug);
                }
            }
            if !self.cli_host && self.view.work_dir.is_some() {
                self.open_chat(&slug, w, cx);
            }
        }
    }

    pub(super) fn open_side_chat_session(
        &mut self,
        slug: &str,
        focus_input: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((project, workspace, session)) = self.view.library.session_workspace(slug) else {
            return;
        };
        if session.archived || !session.side_chat {
            return;
        }
        let same_workspace = self
            .view
            .library
            .workspace()
            .is_some_and(|active| active.id == workspace.id);
        if !same_workspace {
            let _ = project;
            self.click(Click::Run(Command::SelectSession(slug.to_owned())), w, cx);
            return;
        }
        let changing = self.panels.active_side_chat.as_deref() != Some(slug);
        if changing {
            self.save_side_chat_draft(cx);
            self.panels.active_side_chat = Some(slug.to_owned());
            if self.chats.popup_surface == ChatSurface::Side {
                self.chats.popup.close();
            }
        }
        self.panels.select(SideTab::SideChat);
        self.set_right_open(true, w, cx);
        let next_acp = self
            .active_side_chat_session()
            .and_then(|s| s.acp.clone());
        let should_hydrate = next_acp.is_some()
            && !self.ui_state.background_sessions.contains_key(slug)
            && self
                .chats
                .tasks
                .get(slug)
                .is_none_or(|chat| chat.phase == Phase::Offline && chat.entries.is_empty());
        if should_hydrate && let Some(saved) = &next_acp {
            self.hydrate_cached_chat(slug, saved, cx);
        }
        let draft = {
            let chat = self.chats.tasks.entry(slug.to_owned()).or_default();
            if self.form.is_none() {
                chat.unread_completed_at = None;
                if !self.settings.open {
                    self.notices.mark_read_for_session(slug);
                    crate::notify::clear_session_toasts(slug);
                }
            }
            chat.draft.clone()
        };
        if changing {
            self.chats
                .side_input
                .update(cx, |input, cx| references::restore(input, &draft, w, cx));
        }
        if !self.cli_host && self.view.work_dir.is_some() {
            self.open_chat(slug, w, cx);
        }
        if focus_input && !self.settings.open && self.form.is_none() {
            self.chats.side_input.focus_handle(cx).focus(w, cx);
        }
        cx.notify();
    }

    pub(super) fn close_side_chat_session(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.panels.active_side_chat.is_none() {
            return;
        }
        self.save_side_chat_draft(cx);
        self.panels.active_side_chat = None;
        self.chats
            .side_input
            .update(cx, |input, cx| input.set_value("", w, cx));
        if self.chats.popup_surface == ChatSurface::Side {
            self.chats.popup.close();
        }
        self.archive_finished_helpers(cx);
        cx.notify();
    }

    pub(super) fn open_session_target(
        &mut self,
        slug: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, workspace, session)) = self.view.library.session_workspace(&slug)
            && !session.archived
            && session.side_chat
            && self
                .view
                .library
                .workspace()
                .is_some_and(|active| active.id == workspace.id)
        {
            self.open_side_chat_session(&slug, false, w, cx);
            return;
        }
        self.click(Click::Run(Command::SelectSession(slug)), w, cx);
    }

    fn send_chat_input_for(&mut self, surface: ChatSurface, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(task) = self.chat_surface_task(surface)
            && let Some(chat) = self.chats.tasks.get(&task.slug)
        {
            self.click(
                Click::Chat(ChatAction::Send(task.slug.clone(), chat.generation)),
                w,
                cx,
            );
        }
    }

    fn ctrl_enter_chat_input_for(
        &mut self,
        surface: ChatSurface,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(task) = self.chat_surface_task(surface) else {
            return;
        };
        let Some(chat) = self.chats.tasks.get(&task.slug) else {
            return;
        };
        let has_payload = !self
            .chat_surface_input(surface)
            .read(cx)
            .value()
            .trim()
            .is_empty()
            || !chat.draft_attachments.is_empty();
        let steer_input = has_payload
            && self.settings.general.send_key == SendKey::Enter
            && chat.can_steer()
            && !task.draft;
        let steer_queued = !has_payload
            && chat.can_steer()
            && !task.draft
            && self
                .chats
                .queues
                .as_ref()
                .ok()
                .and_then(|q| q.get(&task.slug))
                .is_some_and(|queue| queue.iter().any(|m| !m.notification));
        let action = if steer_input {
            ChatAction::Steer(task.slug.clone(), chat.generation, true)
        } else if steer_queued {
            ChatAction::Steer(task.slug.clone(), chat.generation, false)
        } else {
            ChatAction::Send(task.slug.clone(), chat.generation)
        };
        self.click(Click::Chat(action), w, cx);
    }

    pub(super) fn steer_queued_chat(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() || self.image_preview.is_some() {
            return;
        }
        let surface = if self.chats.side_input.focus_handle(cx).is_focused(w)
            && self.active_side_chat_session().is_some()
        {
            ChatSurface::Side
        } else if self.view.library.active_group().is_some() {
            return;
        } else {
            ChatSurface::Main
        };
        let Some(task) = self.chat_surface_task(surface) else {
            return;
        };
        let Some(chat) = self.chats.tasks.get(&task.slug) else {
            return;
        };
        if !chat.can_steer() || task.draft {
            return;
        }
        let has_queued = self
            .chats
            .queues
            .as_ref()
            .ok()
            .and_then(|q| q.get(&task.slug))
            .is_some_and(|queue| queue.iter().any(|m| !m.notification));
        if has_queued {
            self.click(
                Click::Chat(ChatAction::Steer(task.slug.clone(), chat.generation, false)),
                w,
                cx,
            );
        }
    }

    pub(super) fn open_chat_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.chats.search_open = true;
        self.update_chat_search(0, cx);
        self.chats.search_input.focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    pub(super) fn close_chat_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.chats.search_open = false;
        self.chats.search_matches.clear();
        self.chats.search_cursor = 0;
        self.chats.input.focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    fn update_chat_search(&mut self, step: isize, cx: &Context<Self>) {
        let query = self.chats.search_input.read(cx).value().to_string();
        let Some(slug) = task(&self.view).map(|t| t.slug.clone()) else {
            self.chats.search_matches.clear();
            self.chats.search_cursor = 0;
            return;
        };
        let Some(chat) = self.chats.tasks.get_mut(&slug) else {
            self.chats.search_matches.clear();
            self.chats.search_cursor = 0;
            return;
        };
        let matches = chat.transcript.search_rows_with_subagents(
            &chat.entries,
            &chat.tools,
            &chat.subagent_states,
            &query,
        );
        if matches.is_empty() {
            self.chats.search_matches.clear();
            self.chats.search_cursor = 0;
            return;
        }
        let len = matches.len();
        let next = if step == 0 {
            self.chats.search_cursor.min(len - 1)
        } else {
            (self.chats.search_cursor as isize + step).rem_euclid(len as isize) as usize
        };
        let target_row = matches[next];
        self.chats.search_matches = matches;
        self.chats.search_cursor = next;
        self.chats.search_jump_seq = self.chats.search_jump_seq.wrapping_add(1);
        chat.reading = ReadingState::History;
        chat.transcript.scroll_to_row(target_row);
    }

    fn render_chat_search_bar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let query_empty = self.chats.search_input.read(cx).value().trim().is_empty();
        let total = self.chats.search_matches.len();
        let focused = self.chats.search_input.focus_handle(cx).is_focused(window);
        let status = if query_empty {
            String::new()
        } else if total == 0 {
            "无匹配".to_owned()
        } else {
            format!("{} / {total}", self.chats.search_cursor + 1)
        };
        let border = if focused {
            cx.theme().ring
        } else if total > 0 {
            surfaces.accent_edge
        } else {
            surfaces.line
        };
        chat_column().pt_2().pb_1().child(
            row()
                .w_full()
                .h(px(36.))
                .px_2p5()
                .gap_1p5()
                .rounded(px(11.))
                .bg(surfaces.card)
                .border_1()
                .border_color(border)
                .child(
                    Icon::new(gpui::assets::IconName::Search)
                        .with_size(px(14.))
                        .text_color(if focused || total > 0 {
                            cx.theme().ring
                        } else {
                            surfaces.sub
                        }),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.chats.search_input)
                            .appearance(false)
                            .cleanable(true)
                            .aria_label("搜索当前会话消息"),
                    ),
                )
                .when(!status.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .px_1()
                            .text_xs()
                            .font_family(mono_font(cx))
                            .text_color(if total == 0 {
                                surfaces.negative
                            } else {
                                surfaces.sub
                            })
                            .child(status),
                    )
                })
                .child(
                    Button::new("chat-search-prev")
                        .ghost()
                        .xsmall()
                        .size(px(24.))
                        .rounded(px(6.))
                        .icon(gpui::assets::IconName::ChevronUp)
                        .tooltip("上一条（Shift+Enter）")
                        .accessibility_label("上一条匹配")
                        .disabled(total == 0)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.click(Click::Chat(ChatAction::SearchStep(-1)), w, cx);
                        })),
                )
                .child(
                    Button::new("chat-search-next")
                        .ghost()
                        .xsmall()
                        .size(px(24.))
                        .rounded(px(6.))
                        .icon(gpui::assets::IconName::ChevronDown)
                        .tooltip("下一条（Enter）")
                        .accessibility_label("下一条匹配")
                        .disabled(total == 0)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.click(Click::Chat(ChatAction::SearchStep(1)), w, cx);
                        })),
                )
                .child(
                    Button::new("chat-search-close")
                        .ghost()
                        .xsmall()
                        .size(px(24.))
                        .rounded(px(6.))
                        .icon(IconName::Close)
                        .tooltip("关闭搜索（Esc）")
                        .accessibility_label("关闭搜索")
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.click(Click::Chat(ChatAction::CloseSearch), w, cx);
                        })),
                ),
        )
    }

    pub(super) fn stop_active_chat(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let side_focused = self.chats.side_input.focus_handle(cx).is_focused(w);
        if side_focused
            && let Some(task) = self.active_side_chat_session()
            && let Some(chat) = self.chats.tasks.get(&task.slug)
            && chat.phase == Phase::Prompting
        {
            self.click(
                Click::Chat(ChatAction::Cancel(task.slug.clone(), chat.generation)),
                w,
                cx,
            );
            return;
        }
        if let Some(task) = task(&self.view)
            && let Some(chat) = self.chats.tasks.get(&task.slug)
            && chat.phase == Phase::Prompting
        {
            self.click(
                Click::Chat(ChatAction::Cancel(task.slug.clone(), chat.generation)),
                w,
                cx,
            );
            return;
        }
        if self.panels.open
            && self.active_side_tab() == Some(SideTab::SideChat)
            && let Some(task) = self.active_side_chat_session()
            && let Some(chat) = self.chats.tasks.get(&task.slug)
            && chat.phase == Phase::Prompting
        {
            self.click(
                Click::Chat(ChatAction::Cancel(task.slug.clone(), chat.generation)),
                w,
                cx,
            );
        }
    }

    pub(super) fn change_chat_selection(
        &mut self,
        view: &View,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let previous = task(&self.view).map(|t| t.slug.clone());
        let next = task(view).map(|t| t.slug.clone());
        if previous == next {
            return false;
        }
        if let Some(previous) = previous {
            let text = self.chats.input.read(cx).value().to_string();
            self.chats.tasks.entry(previous.clone()).or_default().draft = text.clone();
            if self.ui_state.set_draft(&previous, &text) {
                self.schedule_ui_state_save(cx);
            }
        }
        if let Some(next) = &next {
            let next_acp = task(view).and_then(|t| t.acp.clone());
            let should_hydrate = next_acp.is_some()
                && !self.ui_state.background_sessions.contains_key(next)
                && self
                    .chats
                    .tasks
                    .get(next)
                    .is_none_or(|chat| chat.phase == Phase::Offline && chat.entries.is_empty());
            if should_hydrate && let Some(saved) = &next_acp {
                self.hydrate_cached_chat(next, saved, cx);
            }
            let chat = self.chats.tasks.entry(next.clone()).or_default();
            if self.form.is_none() {
                chat.unread_completed_at = None;
                if !self.settings.open {
                    self.notices.mark_read_for_session(next);
                }
            }
            let draft = chat.draft.as_str();
            self.chats
                .input
                .update(cx, |i, cx| references::restore(i, draft, w, cx));
        }
        self.chats.popup.close();
        self.chats.details_expanded.clear();
        self.chats.search_open = false;
        self.chats.search_matches.clear();
        self.chats.search_cursor = 0;
        next.is_some()
    }

    fn chat_host(&self, slug: &str) -> Option<acp::ChatHost> {
        let (project, workspace, task) = self.view.library.session_workspace(slug)?;
        let mut cli = yi_code::cli::HostContext::new(self.cli_dir.as_ref()?, &workspace.id, slug)?;
        let bot = task.bot_id.and_then(|id| self.view.library.global_bot(id));
        if let Some(bot) = bot {
            cli.set_capabilities(bot.defaults.skills.clone(), bot.defaults.tools.clone());
            let prompt = bot.prompt.trim();
            if !prompt.is_empty() {
                cli = cli.with_persona_section(format!(
                    "[Bot 角色设定]\n当前身份：{}\n请始终遵循以下角色设定与工作准则响应用户：\n{}",
                    bot.name, prompt
                ));
            }
        }
        Some(acp::ChatHost {
            cli,
            memory: crate::memory::SessionMemory {
                store: crate::memory::MemoryStore::new(&self.ui_state_dir),
                project: (!project.scratch).then(|| (project.memory_key(), project.name())),
                bot: bot.map(|bot| (bot.id, bot.name.clone())),
            },
        })
    }

    fn bind_transcript_scroll(slug: &str, transcript: &Transcript, cx: &mut Context<Self>) {
        let scroll_slug = slug.to_owned();
        transcript.list.set_scroll_handler(cx.listener(
            move |s, event: &ListScrollEvent, _, cx| {
                if !event.is_following_tail
                    && let Some(chat) = s.chats.tasks.get_mut(&scroll_slug)
                    && chat.reading == ReadingState::Following
                {
                    chat.reading = ReadingState::History;
                    cx.notify();
                }
            },
        ));
    }

    fn prewarm_chat_diagrams(&self, slug: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.tasks.get(slug) else {
            return;
        };
        let diagram_texts: Vec<String> = chat
            .entries
            .iter()
            .rev()
            .take(16)
            .filter_map(|entry| match entry {
                Entry::Message(_, _, text, _)
                    if crate::ui::diagram::contains_diagram_fence(text) =>
                {
                    Some(text.clone())
                }
                _ => None,
            })
            .collect();
        if !diagram_texts.is_empty() {
            let dark = cx.theme().is_dark();
            cx.background_executor()
                .spawn(async move {
                    for text in diagram_texts {
                        crate::ui::diagram::prewarm_markdown(&text, dark);
                    }
                })
                .detach();
        }
    }

    fn apply_hydrated_cache(
        &mut self,
        slug: &str,
        cached: cache::HydratedCache,
        cx: &mut Context<Self>,
    ) {
        let chat = self.chats.tasks.entry(slug.to_owned()).or_default();
        chat.activity_expanded.clear();
        chat.reading = ReadingState::Following;
        chat.transcript = Transcript::default();
        Self::bind_transcript_scroll(slug, &chat.transcript, cx);
        cached.apply_to(chat);
        self.prewarm_chat_diagrams(slug, cx);
        self.sync_antigravity_subagents(slug, cx);
    }

    fn hydrate_cached_chat(
        &mut self,
        slug: &str,
        saved: &acp::SavedSession,
        cx: &mut Context<Self>,
    ) -> bool {
        let already_loaded = self.chats.tasks.get(slug).is_some_and(|chat| {
            !chat.entries.is_empty()
                && (chat.cache_session.as_ref() == Some(&saved.id)
                    || chat.session.as_ref().map(|s| &s.id) == Some(&saved.id))
        });
        if already_loaded {
            if let Some(chat) = self.chats.tasks.get_mut(slug) {
                chat.showing_cache = true;
                chat.cache_session = Some(saved.id.clone());
                chat.cache_loading_session = None;
                Self::bind_transcript_scroll(slug, &chat.transcript, cx);
            }
            self.sync_antigravity_subagents(slug, cx);
            return true;
        }
        let Some(writer) = &self.chats.session_cache else {
            return false;
        };
        let cache_dir = writer.dir().to_path_buf();
        let Some(file_len) = cache::file_size(&cache_dir, slug) else {
            return false;
        };
        let reply_timing_dir = self.chats.reply_timing_dir.clone();
        let has_images = cache::has_user_images(reply_timing_dir.as_deref(), slug);
        if file_len <= cache::SYNC_LOAD_MAX_BYTES {
            // Hydrate JSON synchronously on Frame 0 so text renders instantly with zero
            // spinner flash; decode persisted user PNGs asynchronously in the background
            // and patch only those rows in-place.
            let Some(cached) = cache::load_hydrated(&cache_dir, None, slug, &saved.id) else {
                return false;
            };
            self.apply_hydrated_cache(slug, cached, cx);
            if has_images
                && let Some(timing_dir) = reply_timing_dir
                && let Some(chat) = self.chats.tasks.get(slug)
            {
                let requests = cache::extract_user_image_requests(&chat.entries);
                if !requests.is_empty() {
                    let slug_owned = slug.to_owned();
                    let session_id = saved.id.clone();
                    cx.spawn(async move |this, cx| {
                        let slug_for_io = slug_owned.clone();
                        let sid_for_io = session_id.clone();
                        let loaded = cx
                            .background_executor()
                            .spawn(async move {
                                cache::load_user_images(
                                    &timing_dir,
                                    &slug_for_io,
                                    &sid_for_io,
                                    requests,
                                )
                            })
                            .await;
                        if loaded.is_empty() {
                            return;
                        }
                        let _ = this.update(cx, |s, cx| {
                            let Some(chat) = s.chats.tasks.get_mut(&slug_owned) else {
                                return;
                            };
                            let same_session = chat.cache_session.as_ref() == Some(&session_id)
                                || chat.session.as_ref().map(|s| &s.id) == Some(&session_id);
                            if !same_session {
                                return;
                            }
                            let updated =
                                cache::apply_loaded_user_images(&mut chat.entries, loaded);
                            if !updated.is_empty() {
                                let rows: HashSet<usize> = updated
                                    .into_iter()
                                    .filter_map(|idx| chat.transcript.row_for_entry(idx))
                                    .collect();
                                chat.transcript.remeasure_rows(rows);
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            return true;
        }
        // Oversized cache file: read, parse, and decode PNGs off the UI thread so loading
        // animations stay smooth.
        let already_loading = self
            .chats
            .tasks
            .get(slug)
            .is_some_and(|chat| chat.cache_loading_session.as_ref() == Some(&saved.id));
        if already_loading {
            return false;
        }
        let slug_owned = slug.to_owned();
        let session_id = saved.id.clone();
        self.chats
            .tasks
            .entry(slug_owned.clone())
            .or_default()
            .cache_loading_session = Some(session_id.clone());
        cx.spawn(async move |this, cx| {
            let slug_for_io = slug_owned.clone();
            let sid_for_io = session_id.clone();
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    cache::load_hydrated(
                        &cache_dir,
                        reply_timing_dir.as_deref(),
                        &slug_for_io,
                        &sid_for_io,
                    )
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(chat) = s.chats.tasks.get_mut(&slug_owned) else {
                    return;
                };
                if chat.cache_loading_session.as_ref() != Some(&session_id) {
                    return;
                }
                chat.cache_loading_session = None;
                let Some(cached) = loaded else {
                    return;
                };
                if chat.showing_cache
                    || !matches!(
                        chat.phase,
                        Phase::Offline | Phase::Connecting | Phase::LoadingConfig
                    )
                {
                    return;
                }
                s.apply_hydrated_cache(&slug_owned, cached, cx);
                cx.notify();
            });
        })
        .detach();
        false
    }

    pub(super) fn sync_antigravity_subagents(&mut self, slug: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.tasks.get_mut(slug) else {
            return;
        };
        let queries = chat.antigravity_invoke_queries();
        let Some(session_id) = chat.antigravity_session_id() else {
            chat.subagent_poll = None;
            chat.subagent_poll_count = 0;
            return;
        };
        if !chat.needs_subagent_sync(&queries) {
            chat.subagent_poll = None;
            chat.subagent_poll_generation = Uuid::nil();
            chat.subagent_poll_count = queries.len();
            return;
        }
        let generation = chat.generation;
        if chat.subagent_poll.is_some()
            && chat.subagent_poll_generation == generation
            && chat.subagent_poll_count == queries.len()
        {
            return;
        }
        chat.subagent_poll_generation = generation;
        chat.subagent_poll_count = queries.len();
        let slug_owned = slug.to_owned();
        chat.subagent_poll = Some(cx.spawn(async move |this, cx| {
            let mut active_queries = queries;
            loop {
                let sid = session_id.clone();
                let qs = active_queries.clone();
                let resolved = cx
                    .background_executor()
                    .spawn(async move {
                        transcript::subagents::resolve_antigravity_subagents(&sid, &qs)
                    })
                    .await;
                let next_queries = this
                    .update(cx, |s, cx| {
                        let Some(chat) = s
                            .chats
                            .tasks
                            .get_mut(&slug_owned)
                            .filter(|chat| chat.generation == generation)
                        else {
                            return None;
                        };
                        let mut changed_ids = HashSet::new();
                        for (id, next) in resolved {
                            if chat.subagent_states.get(&id) != Some(&next) {
                                chat.subagent_states.insert(id.clone(), next);
                                changed_ids.insert(id);
                            }
                        }
                        if !changed_ids.is_empty() {
                            for row in chat
                                .transcript
                                .rows_containing_tools(&chat.entries, &changed_ids)
                            {
                                chat.transcript.list.remeasure_items(row..row + 1);
                            }
                            cx.notify();
                        }
                        let latest = chat.antigravity_invoke_queries();
                        if chat.needs_subagent_sync(&latest) {
                            chat.subagent_poll_count = latest.len();
                            Some(latest)
                        } else {
                            chat.subagent_poll = None;
                            chat.subagent_poll_count = latest.len();
                            None
                        }
                    })
                    .ok()
                    .flatten();
                let Some(next) = next_queries else {
                    break;
                };
                active_queries = next;
                cx.background_executor()
                    .timer(Duration::from_millis(1000))
                    .await;
            }
        }));
    }

    pub(super) fn open_chat(&mut self, slug: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some((project, workspace, task)) = self.view.library.session_workspace(slug) else {
            return;
        };
        if task.archived || !self.settings.can_use_provider(task.agent) {
            return;
        }
        let dir = if self
            .view
            .library
            .workspace()
            .is_some_and(|active| active.id == workspace.id)
        {
            let Some(dir) = self.view.work_dir.clone() else {
                return;
            };
            dir
        } else {
            workspace.directory(project).to_owned()
        };
        let mut task = task.clone();
        let has_bot = task
            .bot_id
            .is_some_and(|id| self.view.library.global_bot(id).is_some());
        if task.agent == Agent::AntigravityChat
            && task.permission_mode.is_none()
            && ((task.is_group_member() && has_bot)
                || (task.acp.is_none()
                    && (has_bot || self.settings.chat_defaults.default_full_access)))
        {
            task.permission_mode = Some(PermissionMode {
                id: SessionConfigId::new("mode"),
                value: SessionConfigValueId::new(acp::ANTIGRAVITY_FULL_ACCESS),
            });
        }
        let slug = slug.to_owned();
        let host = self.chat_host(&slug);
        let chat = self.chats.tasks.entry(slug.clone()).or_default();
        if chat.phase != Phase::Offline {
            return;
        }
        if chat
            .restore
            .is_some_and(|restore| restore != acp::Restore::Unavailable)
        {
            task.acp = task.acp.or_else(|| chat.session.clone());
        }
        let agent = task.agent;
        let saved_acp = task.acp.clone();
        let reply_timing_dir = self.chats.reply_timing_dir.clone();
        let resume = self.ui_state.background_sessions.get(&slug).copied();
        let (connection, events) = match acp::worker::Client::open(
            task,
            dir,
            host,
            UiState::path(&self.ui_state_dir),
            resume,
        ) {
            Ok(connection) => connection,
            Err(error) => {
                chat.disconnect(format!("{error:#}"));
                return;
            }
        };
        let using_cache = resume.is_none()
            && saved_acp
                .as_ref()
                .is_some_and(|saved| self.hydrate_cached_chat(&slug, saved, cx));
        let chat = self.chats.tasks.entry(slug.clone()).or_default();
        if resume.is_some() {
            chat.cache_loading_session = None;
        }
        chat.phase = Phase::Connecting;
        chat.error = None;
        chat.injected_prompt = None;
        chat.connected_at = Some(chrono::Local::now());
        chat.active_turn = None;
        chat.reply_keys = ReplyKeys::default();
        chat.reply_timings = None;
        chat.timing_error = None;
        chat.pending_defaults.clear();
        chat.fallback_model = None;
        chat.applying_default = false;
        chat.defaults_enqueued = false;
        chat.replay_staging = None;
        chat.ready_buffer = None;
        if !using_cache {
            chat.showing_cache = false;
            chat.cache_session = None;
            chat.usage = acp::ContextUsage::default();
            chat.entries.clear();
            chat.activity_expanded.clear();
            chat.turn_timings.clear();
            chat.tools.clear();
            chat.subagent_states.clear();
            chat.subagent_poll = None;
            chat.subagent_poll_count = 0;
            chat.plan.clear();
            chat.reading = ReadingState::Following;
            chat.transcript = Transcript::default();
            Self::bind_transcript_scroll(&slug, &chat.transcript, cx);
        }
        let generation = Uuid::new_v4();
        chat.generation = generation;
        chat.subagent_poll = None;
        chat.subagent_poll_generation = Uuid::nil();
        chat.subagent_poll_count = 0;
        chat.attachment_import = None;
        chat.connection = Some(connection);
        self.sync_antigravity_subagents(&slug, cx);
        if resume.is_none() {
            // Cold open / session restore: accumulate all replay events, diffs, and
            // persisted image decodes inside a background ReplayBuffer so the GPUI UI
            // thread never stalls while recovering huge sessions.
            enum OpeningPacket {
                Forward(acp::worker::Delivery),
                HistoryLoaded,
                Ready {
                    session: acp::SavedSession,
                    restore: acp::Restore,
                    config: Option<Vec<SessionConfigOption>>,
                    buffer: Box<replay::ReplayBuffer>,
                    remaining: async_channel::Receiver<acp::worker::Delivery>,
                },
            }

            let (opening_tx, opening_rx) = async_channel::unbounded::<OpeningPacket>();
            let bg_slug = slug.clone();
            cx.background_executor()
                .spawn(async move {
                    let mut buffer = replay::ReplayBuffer::default();
                    while let Ok(delivery) = events.recv().await {
                        match delivery.record {
                            acp::worker::Record::Event(acp::Event::Update(update)) => {
                                match update.as_ref() {
                                    SessionUpdate::ConfigOptionUpdate(_)
                                    | SessionUpdate::AvailableCommandsUpdate(_) => {
                                        if opening_tx
                                            .send(OpeningPacket::Forward(acp::worker::Delivery {
                                                record: acp::worker::Record::Event(
                                                    acp::Event::Update(update),
                                                ),
                                                previous: delivery.previous,
                                            }))
                                            .await
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                    _ => buffer.apply_update(*update),
                                }
                            }
                            acp::worker::Record::Event(acp::Event::HistoryReply {
                                id,
                                completed_at,
                                elapsed,
                            }) => {
                                buffer.apply_history_reply(id, completed_at, elapsed);
                            }
                            acp::worker::Record::Event(acp::Event::Usage(usage)) => {
                                buffer.usage.merge(usage);
                            }
                            acp::worker::Record::Event(acp::Event::HistoryLoaded) => {
                                if !buffer.entries.is_empty()
                                    && opening_tx.send(OpeningPacket::HistoryLoaded).await.is_err()
                                {
                                    return;
                                }
                            }
                            acp::worker::Record::Event(acp::Event::Ready(
                                session,
                                restore,
                                config,
                            )) => {
                                buffer.finalize_ready(
                                    &bg_slug,
                                    &session,
                                    restore,
                                    agent,
                                    reply_timing_dir.as_deref(),
                                );
                                let _ = opening_tx
                                    .send(OpeningPacket::Ready {
                                        session,
                                        restore,
                                        config,
                                        buffer: Box::new(buffer),
                                        remaining: events,
                                    })
                                    .await;
                                return;
                            }
                            acp::worker::Record::Event(acp::Event::Disconnected(error)) => {
                                let _ = opening_tx
                                    .send(OpeningPacket::Forward(acp::worker::Delivery {
                                        record: acp::worker::Record::Event(
                                            acp::Event::Disconnected(error),
                                        ),
                                        previous: delivery.previous,
                                    }))
                                    .await;
                                return;
                            }
                            other => {
                                if opening_tx
                                    .send(OpeningPacket::Forward(acp::worker::Delivery {
                                        record: other,
                                        previous: delivery.previous,
                                    }))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        }
                    }
                })
                .detach();

            cx.spawn_in(w, async move |this, cx| {
                let mut live_events = None;
                while let Ok(packet) = opening_rx.recv().await {
                    match packet {
                        OpeningPacket::Forward(delivery) => {
                            if this
                                .update_in(cx, |s, w, cx| {
                                    s.deliver_chat(&slug, generation, delivery, w, cx);
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        OpeningPacket::HistoryLoaded => {
                            if this
                                .update_in(cx, |s, _, cx| {
                                    if let Some(chat) = s.chats.tasks.get_mut(&slug).filter(|c| {
                                        c.generation == generation && c.phase == Phase::Connecting
                                    }) {
                                        chat.phase = Phase::LoadingConfig;
                                        cx.notify();
                                    }
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        OpeningPacket::Ready {
                            session,
                            restore,
                            config,
                            buffer,
                            remaining,
                        } => {
                            if this
                                .update_in(cx, |s, w, cx| {
                                    if let Some(chat) = s
                                        .chats
                                        .tasks
                                        .get_mut(&slug)
                                        .filter(|c| c.generation == generation)
                                    {
                                        chat.ready_buffer = Some(buffer);
                                    }
                                    s.deliver_chat(
                                        &slug,
                                        generation,
                                        acp::worker::Delivery {
                                            record: acp::worker::Record::Event(acp::Event::Ready(
                                                session, restore, config,
                                            )),
                                            previous: false,
                                        },
                                        w,
                                        cx,
                                    );
                                })
                                .is_err()
                            {
                                return;
                            }
                            live_events = Some(remaining);
                            break;
                        }
                    }
                }
                if let Some(live_events) = live_events {
                    while let Ok(delivery) = live_events.recv().await {
                        if this
                            .update_in(cx, |s, w, cx| {
                                s.deliver_chat(&slug, generation, delivery, w, cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            })
            .detach();
        } else {
            // Rejoining a detached background worker: yield periodically across bursts so
            // window animations keep advancing while previous records catch up.
            cx.spawn_in(w, async move |this, cx| {
                const REPLAY_SLICE_BUDGET: Duration = Duration::from_millis(4);
                const REPLAY_SLICE_MAX_EVENTS: usize = 128;
                while let Ok(first) = events.recv().await {
                    let mut should_yield = false;
                    let keep_going = this
                        .update_in(cx, |s, w, cx| {
                            let started = Instant::now();
                            let mut delivered = 1usize;
                            let mut batched = first.previous
                                || s.chats
                                    .tasks
                                    .get(&slug)
                                    .is_some_and(|chat| chat.phase.is_opening());
                            s.deliver_chat(&slug, generation, first, w, cx);
                            if batched {
                                while delivered < REPLAY_SLICE_MAX_EVENTS
                                    && started.elapsed() < REPLAY_SLICE_BUDGET
                                {
                                    let Ok(next) = events.try_recv() else {
                                        break;
                                    };
                                    let still_opening = next.previous
                                        || s.chats
                                            .tasks
                                            .get(&slug)
                                            .is_some_and(|chat| chat.phase.is_opening());
                                    s.deliver_chat(&slug, generation, next, w, cx);
                                    delivered += 1;
                                    if !still_opening {
                                        batched = false;
                                        break;
                                    }
                                }
                                if batched
                                    && (delivered >= REPLAY_SLICE_MAX_EVENTS
                                        || started.elapsed() >= REPLAY_SLICE_BUDGET)
                                {
                                    should_yield = true;
                                }
                            }
                        })
                        .is_ok();
                    if !keep_going {
                        break;
                    }
                    if should_yield {
                        cx.background_executor()
                            .timer(Duration::from_millis(8))
                            .await;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn chat_action(
        &mut self,
        action: ChatAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let ChatAction::ExportMarkdown(target) = &action {
            self.export_chat_to_file(target, w, cx);
            return;
        }
        if self.form.is_some()
            || (self.pending_command.is_some()
                && !matches!(
                    action,
                    ChatAction::ScrollToBottom(_)
                        | ChatAction::SearchStep(_)
                        | ChatAction::CloseSearch
                        | ChatAction::TogglePlan(_)
                        | ChatAction::SelectPlan(_, _)
                        | ChatAction::DismissPlan(_)
                ))
        {
            return;
        }
        if matches!(action, ChatAction::CloseSearch) {
            self.close_chat_search(w, cx);
            return;
        }
        if let ChatAction::SearchStep(step) = action {
            self.update_chat_search(step, cx);
            cx.notify();
            return;
        }
        if let ChatAction::ClearForkSeed(target) = action {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                chat.pending_fork = None;
                cx.notify();
            }
            return;
        }
        if let ChatAction::ToggleForkHistory(target) = action {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                chat.fork_expanded = !chat.fork_expanded;
                cx.notify();
            }
            return;
        }
        if let ChatAction::TogglePlan(target) = action {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                chat.plan.toggle();
                chat.sync_transcript();
                cx.notify();
            }
            return;
        }
        if let ChatAction::SelectPlan(target, index) = action {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                chat.plan.select(index);
                chat.sync_transcript();
                cx.notify();
            }
            return;
        }
        if let ChatAction::DismissPlan(target) = action {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                chat.plan.dismiss();
                chat.sync_transcript();
                cx.notify();
            }
            return;
        }
        if let ChatAction::OpenForkOrigin(origin_slug) = action {
            if notices::session_is_navigable(&self.view.library, &origin_slug) {
                self.open_session_target(origin_slug, w, cx);
            }
            return;
        }
        if let ChatAction::Regenerate(target, generation, index) = action {
            self.regenerate_from_message(&target, generation, index, cx);
            return;
        }
        if let ChatAction::ForkFrom(target, generation, index) = action {
            self.fork_from_message(&target, generation, index, cx);
            return;
        }
        let target_slug = match &action {
            ChatAction::Open(s)
            | ChatAction::Send(s, _)
            | ChatAction::Steer(s, ..)
            | ChatAction::AddAttachments(s, _)
            | ChatAction::TriggerMention(s)
            | ChatAction::Queued(s, ..)
            | ChatAction::ReorderQueued(s, ..)
            | ChatAction::ResumeQueue(s, _)
            | ChatAction::SetConfig(s, ..)
            | ChatAction::Cancel(s, _)
            | ChatAction::Decide(s, ..)
            | ChatAction::SelectQuestionTab(s, ..)
            | ChatAction::SelectAnswer(s, ..)
            | ChatAction::SubmitAnswer(s, ..)
            | ChatAction::ScrollToBottom(s)
            | ChatAction::ToggleActivity(s, ..)
            | ChatAction::ToggleThought(s, ..)
            | ChatAction::ToggleTool(s, ..) => s.clone(),
            _ => return,
        };
        let Some((_, _, task)) = self
            .view
            .library
            .session_workspace(&target_slug)
            .filter(|(_, _, t)| !t.archived)
        else {
            return;
        };
        let slug = task.slug.clone();
        let surface = self.surface_for_slug(&slug).unwrap_or(ChatSurface::Main);
        let input = self.chat_surface_input(surface).clone();
        if self.form.is_none() {
            self.notices.mark_read_for_session(&slug);
        }
        let provider_available = self.settings.can_use_provider(task.agent);
        if matches!(action, ChatAction::Open(_)) {
            self.open_chat(&slug, w, cx);
            return;
        }
        let task_draft = task.draft;
        let task_name = task.name.clone();
        let task_can_configure = task.can_configure();
        let task_agent = task.agent;
        let task_bot_id = task.bot_id;
        let task_snapshot = task.clone();
        let chat = self.chats.tasks.entry(slug.clone()).or_default();
        match action {
            ChatAction::SetConfig(target, generation, id, value)
                if provider_available
                    && target == slug
                    && generation == chat.generation
                    && chat.phase == Phase::Idle =>
            {
                let mut fallback_selection = false;
                let selected = [
                    chat.models.as_ref(),
                    chat.thoughts.as_ref(),
                    chat.speeds.as_ref(),
                    chat.modes.as_ref(),
                ]
                .into_iter()
                .flatten()
                .find(|m| {
                    m.id == id
                        && m.current != value
                        && m.choices.iter().any(|option| option.value == value)
                })
                .map(|m| m.category.clone())
                .or_else(|| {
                    let fallback = fallback_model_config_for(
                        &self.view.library,
                        &self.settings.chat_defaults,
                        &self.ui_state.known_models,
                        &self.chats.provider_configs,
                        &task_snapshot,
                        chat,
                    )?;
                    (fallback.id == id
                        && fallback.choices.iter().any(|option| option.value == value))
                    .then(|| {
                        fallback_selection = true;
                        fallback.category.clone()
                    })
                });
                if let Some(category) = selected
                    && chat.send(acp::Input::SetConfig(
                        id.clone(),
                        value.clone(),
                        category.clone(),
                    ))
                {
                    if fallback_selection {
                        chat.fallback_model = Some(value.clone());
                    }
                    chat.phase = if category == SessionConfigOptionCategory::Mode {
                        chat.requested_mode = Some(PermissionMode { id, value });
                        Phase::SwitchingMode
                    } else {
                        Phase::SwitchingModel
                    };
                    chat.error = None;
                }
            }
            ChatAction::Steer(target, generation, from_input)
                if provider_available
                    && target == slug
                    && generation == chat.generation
                    && chat.can_steer()
                    && !task_draft
                    && chat.attachment_import.is_none() =>
            {
                if from_input {
                    let text = input.read(cx).value().to_string();
                    let has_attachments = !chat.draft_attachments.is_empty();
                    if text.trim().is_empty() && !has_attachments {
                        return;
                    }
                    self.chats.popup.close();
                    let (attachments, previews) = attachments::payload(&chat.draft_attachments);
                    if chat.send_steer(Uuid::new_v4(), text, attachments, previews) {
                        attachments::keep(std::mem::take(&mut chat.draft_attachments));
                        chat.attachment_error = None;
                        input.update(cx, |i, cx| i.set_value("", w, cx));
                        if self.ui_state.set_draft(&slug, "") {
                            self.ui_state_save_task = None;
                            let _ = self.ui_state.save(&self.ui_state_dir);
                        }
                    }
                } else if let Ok(queues) = &mut self.chats.queues
                    && let Some(index) = queues
                        .get(&slug)
                        .and_then(|queue| queue.iter().position(|message| !message.notification))
                {
                    chat.send_queued(queues, &slug, index, true);
                }
            }
            ChatAction::Send(target, generation)
                if provider_available
                    && target == slug
                    && generation == chat.generation
                    && chat.phase.accepts_input()
                    && chat.attachment_import.is_none() =>
            {
                let text = input.read(cx).value().to_string();
                let has_attachments = !chat.draft_attachments.is_empty();
                if text.trim().is_empty() && !has_attachments {
                    return;
                }
                self.chats.popup.close();
                let (attachments, previews) = attachments::payload(&chat.draft_attachments);
                let queue = self.chats.queues.as_ref().ok().and_then(|q| q.get(&slug));
                if chat.phase.is_running() || queue.is_some() {
                    if task_draft {
                        return;
                    }
                    let mut next = queue.cloned().unwrap_or_default();
                    next.push_back(QueuedMessage {
                        id: Uuid::new_v4(),
                        text,
                        notification: false,
                        attachments,
                    });
                    match &mut self.chats.queues {
                        Ok(queues) => {
                            if chat.save_queue(queues, &slug, next) {
                                attachments::keep(std::mem::take(&mut chat.draft_attachments));
                                chat.attachment_error = None;
                                input.update(cx, |i, cx| i.set_value("", w, cx));
                                if self.ui_state.set_draft(&slug, "") {
                                    self.ui_state_save_task = None;
                                    let _ = self.ui_state.save(&self.ui_state_dir);
                                }
                            }
                        }
                        Err(error) => chat.queue_error = Some(error.clone()),
                    }
                    return;
                }
                let current_name = task_name;
                let is_draft = task_can_configure;
                let was_empty = chat.entries.is_empty();
                let attachment_title = attachments
                    .files
                    .first()
                    .map(|file| file.name.clone())
                    .or_else(|| {
                        attachments.contexts.first().map(|ctx| {
                            if ctx.summary.trim().is_empty() {
                                ctx.label.clone()
                            } else {
                                ctx.summary.clone()
                            }
                        })
                    });
                let fork_seed = chat.pending_fork.take();
                let display = attachments.prompt_text(&text).into_owned();
                let wire_text = if let Some(fork) = &fork_seed {
                    format!("{}{FORK_PROMPT_DELIMITER}{text}", fork.context_prompt)
                } else {
                    text.clone()
                };
                if chat.start_prompt_with_display(
                    wire_text,
                    display,
                    attachments,
                    previews,
                    None,
                    None,
                ) {
                    if let Some(fork) = fork_seed {
                        chat.set_fork_context_preserving_origin(fork);
                    }
                    attachments::keep(std::mem::take(&mut chat.draft_attachments));
                    chat.attachment_error = None;
                    chat.follow_reply();
                    if was_empty {
                        chat.exiting_landing = true;
                        let clear_slug = slug.clone();
                        cx.spawn_in(w, async move |this, cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(520))
                                .await;
                            let _ = this.update(cx, |s, cx| {
                                if let Some(chat) = s.chats.tasks.get_mut(&clear_slug)
                                    && chat.exiting_landing
                                {
                                    chat.exiting_landing = false;
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                    input.update(cx, |i, cx| i.set_value("", w, cx));
                    if self.ui_state.set_draft(&slug, "") {
                        self.ui_state_save_task = None;
                        let _ = self.ui_state.save(&self.ui_state_dir);
                    }
                    let next_title = if current_name == "新会话"
                        || current_name.starts_with("快速会话 ")
                    {
                        let title = if text.trim().is_empty() && has_attachments {
                            attachment_title
                                .map_or_else(|| "图片消息".into(), |name| derive_title(&name))
                        } else {
                            derive_title(&references::display(&text))
                        };
                        (title != current_name).then_some(title)
                    } else if let Some(bot_prefix) = current_name.strip_suffix(" · 新话题") {
                        let topic = if text.trim().is_empty() && has_attachments {
                            attachment_title
                                .map_or_else(|| "图片消息".into(), |name| derive_title(&name))
                        } else {
                            derive_title(&references::display(&text))
                        };
                        let title = format!("{bot_prefix} · {topic}");
                        (title != current_name).then_some(title)
                    } else {
                        None
                    };
                    if is_draft && task_bot_id.is_none() {
                        self.agent = task_agent;
                    }
                    if (is_draft || next_title.is_some())
                        && let Some(tx) = &self.tx
                    {
                        let _ = tx.send(Command::CommitDraft(slug, next_title));
                    }
                } else if let Some(fork) = fork_seed {
                    chat.pending_fork = Some(fork);
                }
            }
            ChatAction::AddAttachments(target, generation)
                if provider_available
                    && target == slug
                    && generation == chat.generation
                    && chat.phase.accepts_draft()
                    && chat.attachment_import.is_none() =>
            {
                self.choose_chat_attachments(slug, generation, cx);
                return;
            }
            ChatAction::TriggerMention(target)
                if provider_available && target == slug && chat.phase.accepts_input() =>
            {
                self.chats.popup.dismissed = None;
                input.update(cx, |input, cx| {
                    input.focus(w, cx);
                    let current = input.value();
                    let before = &current[..input.selected_range().start];
                    if !matches!(composer::detect_trigger(before, before.len()), Some(t) if t.kind == composer::TriggerKind::Mention && t.query.is_empty()) {
                        let trigger = if before.is_empty() || before.ends_with(char::is_whitespace) { "@" } else { " @" };
                        input.replace_text_in_range(None, trigger, w, cx);
                    }
                });
                self.sync_composer_popup_for(surface, w, cx);
                cx.notify();
                return;
            }
            ChatAction::ReorderQueued(target, generation, from_id, to_id)
                if target == slug
                    && generation == chat.generation
                    && from_id != to_id
                    && let Ok(queues) = &mut self.chats.queues
                    && let Some(mut next) = queues.get(&slug).cloned()
                    && let Some(from) = next.iter().position(|message| message.id == from_id)
                    && let Some(to) = next.iter().position(|message| message.id == to_id) =>
            {
                if let Some(message) = next.remove(from) {
                    next.insert(to, message);
                    chat.save_queue(queues, &slug, next);
                }
                cx.notify();
                return;
            }
            ChatAction::Queued(target, generation, id, action)
                if target == slug
                    && generation == chat.generation
                    && let Ok(queues) = &mut self.chats.queues
                    && let Some(mut next) = queues.get(&slug).cloned()
                    && let Some(index) = next.iter().position(|message| message.id == id) =>
            {
                let message = next.remove(index).unwrap();
                match action {
                    QueuedAction::Steer if provider_available && chat.can_steer() => {
                        chat.send_queued(queues, &slug, index, true);
                    }
                    QueuedAction::MoveToFront if index != 0 => {
                        next.push_front(message);
                        chat.save_queue(queues, &slug, next);
                    }
                    QueuedAction::Edit
                        if input.read(cx).value().is_empty()
                            && chat.draft_attachments.is_empty()
                            && chat.attachment_import.is_none()
                            && chat.phase.accepts_input() =>
                    {
                        if chat.save_queue(queues, &slug, next) {
                            chat.draft_attachments = DraftAttachment::restored(message.attachments);
                            input.update(cx, |i, cx| {
                                references::restore(i, &message.text, w, cx);
                            });
                            if surface == ChatSurface::Side {
                                self.persist_side_draft(cx);
                            } else {
                                self.persist_active_draft(cx);
                            }
                            input.focus_handle(cx).focus(w, cx);
                            self.drive_notifications(w, cx);
                            return;
                        }
                    }
                    QueuedAction::Remove => {
                        chat.save_queue(queues, &slug, next);
                        self.drive_notifications(w, cx);
                        return;
                    }
                    _ => {}
                }
            }
            ChatAction::ResumeQueue(target, generation)
                if provider_available
                    && target == slug
                    && generation == chat.generation
                    && chat.phase == Phase::Idle
                    && let Ok(queues) = &mut self.chats.queues =>
            {
                chat.send_queued(queues, &slug, 0, false);
            }
            ChatAction::Cancel(target, generation)
                if target == slug
                    && generation == chat.generation
                    && chat.phase == Phase::Prompting =>
            {
                if chat.send(acp::Input::Cancel) {
                    chat.phase = Phase::Cancelling;
                    chat.permissions.clear();
                    chat.questions.clear();
                }
            }
            ChatAction::Decide(target, generation, token, option)
                if target == slug
                    && generation == chat.generation
                    && chat.phase == Phase::Prompting =>
            {
                if chat.permissions.iter().any(|p| {
                    p.token == token && p.request.options.iter().any(|o| o.option_id == option)
                }) && chat.send(acp::Input::Decide(token, option))
                {
                    chat.permissions.retain(|p| p.token != token);
                }
            }
            ChatAction::SelectQuestionTab(target, generation, token, index)
                if target == slug
                    && generation == chat.generation
                    && chat.phase == Phase::Prompting =>
            {
                if let Some(card) = chat
                    .questions
                    .front_mut()
                    .filter(|card| card.token == token)
                {
                    card.set_active(index, cx);
                }
            }
            ChatAction::SelectAnswer(target, generation, token, field, option)
                if target == slug
                    && generation == chat.generation
                    && chat.phase == Phase::Prompting =>
            {
                if let Some(card) = chat
                    .questions
                    .front_mut()
                    .filter(|card| card.token == token)
                {
                    card.select(field, option, w, cx);
                }
            }
            ChatAction::SubmitAnswer(target, generation, token, skip)
                if target == slug
                    && generation == chat.generation
                    && chat.phase == Phase::Prompting =>
            {
                if let Some(card) = chat
                    .questions
                    .front_mut()
                    .filter(|card| card.token == token)
                {
                    let answer = if skip {
                        Some(Answer::Decline)
                    } else {
                        card.answer(cx)
                    };
                    if let Some(answer) = answer
                        && chat.send(acp::Input::Answer(token, answer))
                    {
                        chat.questions.pop_front();
                    }
                }
            }
            ChatAction::ToggleActivity(target, generation, first, open)
                if target == slug && chat.generation == generation =>
            {
                chat.activity_expanded.insert(first, open);
            }
            ChatAction::ToggleThought(target, generation, index)
                if target == slug && chat.generation == generation =>
            {
                if let Some(Entry::Thought { expanded, .. }) = chat.entries.get_mut(index) {
                    *expanded = !*expanded;
                }
            }
            ChatAction::ToggleTool(target, generation, id)
                if target == slug && chat.generation == generation =>
            {
                if let Some(tool) = chat.tools.get_mut(&id) {
                    tool.expanded = !tool.expanded;
                }
            }
            ChatAction::ScrollToBottom(target) if target == slug => {
                chat.follow_reply();
            }
            _ => {}
        }
        chat.sync_transcript();
    }

    fn chat_event(
        &mut self,
        slug: &str,
        generation: Uuid,
        event: acp::Event,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.is_session_visible(slug);
        let Some(chat) = self
            .chats
            .tasks
            .get_mut(slug)
            .filter(|chat| chat.generation == generation)
        else {
            return;
        };
        let conversation = self.view.library.sessions().find(|task| task.slug == slug);
        let agent = conversation.map(|task| task.agent);
        let check_callbacks = matches!(
            event,
            acp::Event::End(_)
                | acp::Event::PromptError(_)
                | acp::Event::Disconnected(_)
                | acp::Event::SteerResult(..)
                | acp::Event::Ready(..)
                | acp::Event::ConfigSet(_)
        );
        let refresh_git = matches!(event, acp::Event::End(_))
            && chat.active_turn.is_some()
            && self.view.is_git
            && selected;
        let check_subagents = match &event {
            acp::Event::Ready(..) | acp::Event::End(_) => true,
            acp::Event::Update(update) => matches!(
                update.as_ref(),
                SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_)
            ),
            _ => false,
        };
        let mut config_updated = false;
        let mut cli_error: Option<String> = None;
        let mut disconnected: Option<String> = None;
        let mut alert_kind: Option<crate::notify::AlertKind> = None;
        let mut quota_activity = false;
        let mut save_cache_after = false;
        let mut rebind_scroll = false;
        let mut prewarm_diagrams = false;
        let background = !selected || !w.is_window_active();
        match event {
            acp::Event::InjectedPrompt(prompt) => {
                chat.injected_prompt = Some(prompt);
                cx.notify();
                return;
            }
            acp::Event::HistoryLoaded => {
                if chat.phase != Phase::Connecting {
                    return;
                }
                if let Some(staging) = chat.replay_staging.as_deref_mut() {
                    if staging.entries.is_empty() {
                        return;
                    }
                    staging.extract_fork_context_from_history(&self.view.library, slug);
                    chat.phase = Phase::LoadingConfig;
                } else {
                    if chat.entries.is_empty() {
                        return;
                    }
                    chat.extract_fork_context_from_history(&self.view.library, slug);
                    chat.phase = Phase::LoadingConfig;
                }
            }
            acp::Event::Ready(session, restore, config) => {
                chat.cache_loading_session = None;
                if let Some(config) = config {
                    chat.apply_config(config);
                    config_updated = true;
                }
                chat.session = Some(session.clone());
                chat.restore = Some(restore);
                let task = conversation;
                if let Some(buffer) = chat.ready_buffer.take() {
                    let was_cached = chat.showing_cache;
                    let outcome = chat.reconcile_replay_buffer(
                        slug,
                        &session,
                        restore,
                        &self.view.library,
                        *buffer,
                    );
                    rebind_scroll = outcome.transcript_replaced;
                    save_cache_after = outcome.should_save_cache;
                    if !was_cached || outcome.transcript_replaced {
                        prewarm_diagrams = true;
                    }
                } else if chat.replay_staging.is_some() {
                    let outcome = chat.reconcile_replay_staging(
                        slug,
                        &session,
                        restore,
                        agent,
                        &self.view.library,
                        self.chats.reply_timing_dir.as_deref(),
                    );
                    rebind_scroll = outcome.transcript_replaced;
                    save_cache_after = outcome.should_save_cache;
                    if outcome.transcript_replaced {
                        prewarm_diagrams = true;
                    }
                } else {
                    chat.extract_fork_context_from_history(&self.view.library, slug);
                    if restore == acp::Restore::Load
                        && let Some(task) = task
                    {
                        if task.agent != Agent::CodexChat {
                            chat.mark_acp_history_replies();
                            chat.reply_keys = ReplyKeys::antigravity();
                        }
                        if let Some(dir) = &self.chats.reply_timing_dir {
                            match ReplyTimings::load(dir, slug, &session.id) {
                                Ok(timings) => chat.restore_reply_timings(timings),
                                Err(error) => chat.timing_error = Some(format!("{error:#}")),
                            }
                        }
                    }
                    if restore != acp::Restore::Unavailable && !chat.entries.is_empty() {
                        save_cache_after = true;
                    }
                }
                let is_brand_new =
                    task.and_then(|task| task.acp.as_ref()).is_none() && chat.entries.is_empty();
                let bot = task
                    .and_then(|task| task.bot_id)
                    .and_then(|id| self.view.library.global_bot(id));
                let group_bot = bot.is_some() && task.is_some_and(Conversation::is_group_member);
                let saved_mode = task
                    .filter(|_| !group_bot)
                    .and_then(|task| task.permission_mode.as_ref());
                if (is_brand_new || group_bot)
                    && let Some(agent) = agent
                {
                    chat.enqueue_defaults(
                        agent,
                        &self.settings.chat_defaults,
                        bot,
                        saved_mode.is_some(),
                    );
                    if chat.models.is_none() {
                        for step in &mut chat.pending_defaults {
                            if let DefaultConfigStep::Model(target) = step {
                                *target = resolve_known_model_value(
                                    &self.ui_state.known_models,
                                    agent,
                                    target,
                                );
                            }
                        }
                    }
                } else if chat.models.is_none()
                    && chat.supports_fallback_model()
                    && let Some(task) = task
                    && let Some(model) = configured_default_model_for(
                        &self.view.library,
                        &self.settings.chat_defaults,
                        task,
                    )
                {
                    let resolved =
                        resolve_known_model_value(&self.ui_state.known_models, task.agent, model);
                    chat.enqueue_missing_model_default(&resolved);
                }
                if restore == acp::Restore::Unavailable
                    || task.and_then(|task| task.acp.as_ref()) == Some(&session)
                {
                    chat.phase = Phase::Idle;
                    chat.restore_mode(saved_mode);
                    chat.drive_defaults();
                } else {
                    chat.phase = Phase::Saving;
                    if self.tx.as_ref().is_none_or(|tx| {
                        tx.send(Command::SaveAcp(slug.to_owned(), session, generation))
                            .is_err()
                    }) {
                        chat.disconnect("保存 ACP 会话失败，后台工作线程已关闭".into());
                    }
                }
            }
            acp::Event::HistoryReply {
                id,
                completed_at,
                elapsed,
            } if chat.phase.is_opening() => {
                let target_entries = chat
                    .replay_staging
                    .as_deref_mut()
                    .map_or(&mut chat.entries, |staging| &mut staging.entries);
                if let Some(Entry::Message(_, _, _, details)) = target_entries.iter_mut().rev().find(|entry| {
                    matches!(entry, Entry::Message(RoleInChat::Agent, Some(key), ..) if *key == id)
                }) {
                    *details = Some(MessageDetails {
                        ended_at: completed_at.map(|time| time.with_timezone(&chrono::Local)),
                        elapsed,
                        steer: None,
                        ..MessageDetails::default()
                    });
                }
                return;
            }
            acp::Event::HistoryReply { .. } => {}
            acp::Event::Update(update) if chat.phase != Phase::Offline => {
                if matches!(update.as_ref(), SessionUpdate::ConfigOptionUpdate(_)) {
                    config_updated = true;
                }
                if chat.phase.is_opening()
                    && let Some(staging) = chat.replay_staging.as_deref_mut()
                {
                    match update.as_ref() {
                        SessionUpdate::ConfigOptionUpdate(_)
                        | SessionUpdate::AvailableCommandsUpdate(_) => chat.update(*update),
                        _ => staging.update(*update),
                    }
                    if config_updated && let Some(agent) = agent {
                        let snapshot = cli::chat_config_json(chat);
                        self.chats.cache_provider_config(agent, snapshot);
                    }
                    return;
                }
                chat.update(*update);
                if chat.phase.is_opening() {
                    if config_updated && let Some(agent) = agent {
                        let snapshot = cli::chat_config_json(chat);
                        self.chats.cache_provider_config(agent, snapshot);
                    }
                    return;
                }
            }
            acp::Event::Update(_) => {}
            acp::Event::Usage(usage) => {
                if chat.phase.is_opening()
                    && let Some(staging) = chat.replay_staging.as_deref_mut()
                {
                    staging.usage.merge(usage);
                    return;
                }
                chat.usage.merge(usage);
            }
            acp::Event::SteerResult(entry, result) => {
                chat.message_replies
                    .confirm_steer(entry, result.as_ref().err().map(String::as_str));
                if let Some(Entry::Message(RoleInChat::User, _, _, Some(timing))) =
                    chat.entries.get_mut(entry)
                {
                    timing.steer = Some(if result.is_ok() {
                        SteerStatus::Confirmed
                    } else {
                        SteerStatus::Unconfirmed
                    });
                }
                if let Err(error) = result {
                    chat.error = Some(format!("插话未确认 · {error}"));
                }
            }
            acp::Event::ConfigSet(result) => {
                let restoring = chat.phase == Phase::RestoringMode;
                let was_default = std::mem::take(&mut chat.applying_default);
                chat.phase = Phase::Idle;
                let requested = chat.requested_mode.take();
                match result {
                    Ok(config) => {
                        chat.apply_config(config);
                        config_updated = true;
                        if let Some(mode) = requested {
                            if !chat.modes.as_ref().is_some_and(|active| {
                                active.id == mode.id && active.current == mode.value
                            }) {
                                if !was_default {
                                    let message =
                                        "运行时未确认所选权限模式，请检查当前模式。".to_owned();
                                    chat.error = Some(message.clone());
                                    cli_error = Some(message);
                                }
                            } else if !restoring
                                && !conversation.is_some_and(|task| {
                                    task.is_group_member() && task.bot_id.is_some()
                                })
                            {
                                let task = conversation.filter(|task| !task.archived);
                                if let Some((task, tx)) = task.zip(self.tx.as_ref())
                                    && tx
                                        .send(Command::SavePermissionMode(
                                            slug.to_owned(),
                                            task.agent,
                                            task.acp.clone(),
                                            mode,
                                            generation,
                                        ))
                                        .is_ok()
                                {
                                    chat.phase = Phase::SwitchingMode;
                                } else if !was_default {
                                    let message = "权限模式已切换，但无法保存。".to_owned();
                                    chat.error = Some(message.clone());
                                    cli_error = Some(message);
                                }
                            }
                        }
                        if chat.phase == Phase::Idle {
                            chat.drive_defaults();
                        }
                    }
                    Err(error) => {
                        if was_default {
                            chat.drive_defaults();
                        } else {
                            let message = if restoring {
                                format!("无法恢复上次的权限模式。{error}")
                            } else {
                                error
                            };
                            chat.error = Some(message.clone());
                            cli_error = Some(message);
                        }
                    }
                }
            }
            acp::Event::Permission(token, request) => {
                if chat.phase == Phase::Prompting {
                    chat.permissions.push(Permission { token, request });
                    if background {
                        alert_kind = Some(crate::notify::AlertKind::Approval);
                    }
                }
            }
            acp::Event::PermissionClosed(token) => chat.permissions.retain(|p| p.token != token),
            acp::Event::Question(token, question) => {
                if chat.phase == Phase::Prompting {
                    chat.questions
                        .push_back(questions::QuestionCard::new(token, question, w, cx));
                    if background {
                        alert_kind = Some(crate::notify::AlertKind::Question);
                    }
                } else {
                    chat.send(acp::Input::Answer(token, Answer::Cancel));
                }
            }
            acp::Event::QuestionClosed(token) => chat.questions.retain(|card| card.token != token),
            acp::Event::End(reason) if chat.active_turn.is_some() => {
                let cancelling = chat.phase == Phase::Cancelling;
                let network_interrupted = !cancelling
                    && reason == StopReason::EndTurn
                    && chat.active_turn.as_ref().is_some_and(|turn| {
                        replies::detect_network_interruption(&chat.entries[turn.first_entry..])
                            .is_some()
                    });
                let outcome = if cancelling && reason == StopReason::EndTurn {
                    ReplyOutcome::Cancelled
                } else {
                    chat.active_turn
                        .as_ref()
                        .map(|turn| {
                            replies::turn_outcome(reason, &chat.entries[turn.first_entry..])
                        })
                        .unwrap_or_else(|| ReplyOutcome::from(reason))
                };
                let advance_queue = !cancelling && matches!(outcome, ReplyOutcome::Completed);
                let failed = !cancelling && matches!(outcome, ReplyOutcome::Failed(_));
                chat.helper_finished = advance_queue
                    && conversation.is_some_and(|task| task.helper_for.is_some() && task.side_chat);
                if !advance_queue {
                    chat.send_on_connect = false;
                }
                if advance_queue && !chat.helper_finished && chat.group_turn.is_none() {
                    if !selected {
                        chat.unread_completed_at = Some(chrono::Local::now());
                    }
                    if background {
                        alert_kind = Some(crate::notify::AlertKind::Completed);
                    }
                } else if failed && chat.group_turn.is_none() {
                    chat.unread_completed_at = None;
                    if background {
                        alert_kind = Some(crate::notify::AlertKind::Failed);
                    }
                }
                chat.permissions.clear();
                chat.questions.clear();
                chat.phase = Phase::Idle;
                let interrupt_label = match &outcome {
                    ReplyOutcome::Cancelled => "本轮已取消",
                    ReplyOutcome::Failed(_) if network_interrupted => "网络中断，结果待核对",
                    ReplyOutcome::Failed(_) => "请求失败，结果待核对",
                    ReplyOutcome::Completed => "已中断",
                };
                if let ReplyOutcome::Failed(error) = &outcome {
                    chat.error = Some(error.clone());
                }
                chat.finish_turn(outcome);
                quota_activity = true;
                save_cache_after = true;
                chat.interrupt_tools(interrupt_label);
                if advance_queue
                    && self
                        .view
                        .library
                        .sessions()
                        .find(|task| task.slug == slug)
                        .is_some_and(|task| self.settings.can_use_provider(task.agent))
                    && let Ok(queues) = &mut self.chats.queues
                    && !queues.notification_first(slug)
                {
                    if chat.drive_defaults() {
                        chat.send_on_connect = true;
                    } else {
                        chat.send_queued(queues, slug, 0, false);
                    }
                }
            }
            acp::Event::End(_) => {}
            acp::Event::PromptError(error) => {
                let had_active_turn = chat.active_turn.is_some();
                let in_group = chat.group_turn.is_some();
                chat.send_on_connect = false;
                chat.unread_completed_at = None;
                chat.finish_turn(ReplyOutcome::Failed(error.clone()));
                chat.interrupt_tools("请求失败，结果待核对");
                chat.permissions.clear();
                chat.questions.clear();
                chat.phase = Phase::Idle;
                chat.error = Some(error);
                save_cache_after = true;
                if had_active_turn && !in_group && background {
                    alert_kind = Some(crate::notify::AlertKind::Failed);
                }
            }
            acp::Event::Disconnected(error) => {
                if chat.active_turn.is_some() && chat.group_turn.is_none() && background {
                    alert_kind = Some(crate::notify::AlertKind::Failed);
                }
                if !chat.phase.is_opening() && !chat.showing_cache && !chat.entries.is_empty() {
                    save_cache_after = true;
                }
                disconnected = Some(error);
            }
        }
        let cached_snapshot = config_updated.then(|| cli::chat_config_json(chat));
        let discovered_models = config_updated.then(|| chat.models.clone()).flatten();
        let supports_fast = config_updated
            && chat.speeds.as_ref().is_some_and(|slot| {
                slot.speed_value(true).is_some() && slot.speed_value(false).is_some()
            });
        let ready_to_send = chat.phase == Phase::Idle;
        if let (Some(agent), Some(snapshot)) = (agent, cached_snapshot) {
            self.chats.cache_provider_config(agent, snapshot);
        }
        if quota_activity && let Some(agent) = agent {
            self.note_quota_activity(agent, cx);
        }
        if let (Some(agent), Some(models)) = (agent, discovered_models) {
            self.cache_discovered_models(
                agent,
                &models.choices,
                Some((&models.current, supports_fast)),
                cx,
            );
        }
        if ready_to_send
            && let Some(chat) = self.chats.tasks.get_mut(slug)
            && chat.send_on_connect(&mut self.chats.queues, slug)
        {
            chat.sync_transcript_running(true);
        }
        if let Some(error) = disconnected {
            self.chats.fail_cli_job(slug, &error);
            if let Some(chat) = self.chats.tasks.get_mut(slug) {
                chat.disconnect(error);
            }
        } else if let Some(message) = cli_error {
            self.chats.fail_cli_job(slug, &message);
        } else {
            self.chats.drive_cli_job(slug);
        }
        if let Some(chat) = self.chats.tasks.get_mut(slug) {
            chat.send_on_connect(&mut self.chats.queues, slug);
            if rebind_scroll {
                Self::bind_transcript_scroll(slug, &chat.transcript, cx);
            }
            chat.sync_transcript();
        }
        if prewarm_diagrams {
            self.prewarm_chat_diagrams(slug, cx);
        }
        if check_subagents {
            self.sync_antigravity_subagents(slug, cx);
        }
        if save_cache_after {
            let saved_acp = self
                .view
                .library
                .sessions()
                .find(|task| task.slug == slug)
                .and_then(|task| task.acp.as_ref());
            self.chats.save_session_cache(slug, saved_acp);
        }
        if check_callbacks {
            self.drive_notifications(w, cx);
        }
        if self
            .chats
            .tasks
            .get(slug)
            .is_some_and(|chat| chat.helper_finished)
        {
            self.archive_finished_helpers(cx);
        }
        self.drive_member(slug, w, cx);
        if refresh_git {
            self.run_silent(Command::RefreshGit);
        }
        if let Some(kind) = alert_kind {
            self.notify_chat_event(slug, kind, w, cx);
        }
        cx.notify();
    }

    pub(super) fn open_notification_session(
        &mut self,
        slug: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::notify::clear_session_toasts(&slug);
        if !notices::session_is_navigable(&self.view.library, &slug) {
            self.notices.mark_read_for_session(&slug);
            cx.notify();
            return;
        }
        if self.settings.open {
            self.close_settings(w, cx);
        }
        self.image_preview = None;
        self.set_diff_modal_open(false, cx);
        self.context_menu = None;
        if self.form.is_some() || self.form_backdrop.is_some() {
            self.clear_forms(w, cx);
        }
        if let Some(group_id) = self.view.library.member_group(&slug).map(|g| g.id) {
            self.panels.expanded = false;
            self.run(Command::SelectGroup(Some(group_id)), cx);
            return;
        }
        if let Some((_, workspace, session)) = self.view.library.session_workspace(&slug)
            && !session.archived
            && session.side_chat
        {
            if self
                .view
                .library
                .workspace()
                .is_some_and(|active| active.id == workspace.id)
            {
                self.open_side_chat_session(&slug, true, w, cx);
            } else {
                self.click(Click::Run(Command::SelectSession(slug)), w, cx);
            }
            return;
        }
        self.panels.expanded = false;
        if task(&self.view).is_some_and(|t| t.slug == slug) {
            if let Some(chat) = self.chats.tasks.get_mut(&slug) {
                chat.unread_completed_at = None;
            }
            self.notices.mark_read_for_session(&slug);
            self.open_chat(&slug, w, cx);
            if !self.settings.open && self.form.is_none() {
                self.chats.input.focus_handle(cx).focus(w, cx);
            }
            cx.notify();
            return;
        }
        self.click(Click::Run(Command::SelectSession(slug)), w, cx);
    }

    fn notify_chat_event(
        &mut self,
        slug: &str,
        kind: crate::notify::AlertKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !notices::session_is_navigable(&self.view.library, slug) {
            return;
        }
        let general = self.settings.general;
        let enabled_for_kind = match kind {
            crate::notify::AlertKind::Completed
            | crate::notify::AlertKind::Failed
            | crate::notify::AlertKind::Mention => general.notify_on_complete,
            crate::notify::AlertKind::Approval => general.notify_on_approval,
            crate::notify::AlertKind::Question => general.notify_on_question,
        };
        if !enabled_for_kind {
            return;
        }
        if general.notification_sound {
            crate::notify::play_sound(kind);
        }
        if !general.desktop_notifications {
            return;
        }
        let session_name = self
            .view
            .library
            .sessions()
            .find(|task| task.slug == slug)
            .map(|task| task.name.as_str())
            .unwrap_or("会话");
        let (level, title, body) = match kind {
            crate::notify::AlertKind::Mention => (
                notices::NoticeLevel::Info,
                "群聊中有人 @ 我",
                format!("{session_name} 提到了你"),
            ),
            crate::notify::AlertKind::Approval => (
                notices::NoticeLevel::Warning,
                "需要审批",
                format!("{session_name} 正在等待你的权限确认"),
            ),
            crate::notify::AlertKind::Question => (
                notices::NoticeLevel::Warning,
                "等待回答",
                format!("{session_name} 提出了需要回答的问题"),
            ),
            crate::notify::AlertKind::Completed => (
                notices::NoticeLevel::Info,
                "回复已完成",
                format!("{session_name} 已完成本轮回复"),
            ),
            crate::notify::AlertKind::Failed => {
                let detail = self
                    .chats
                    .tasks
                    .get(slug)
                    .and_then(|chat| chat.error.as_deref())
                    .map(str::trim)
                    .filter(|text| !text.is_empty());
                let body = match detail {
                    Some(detail) => format!("{session_name}：{detail}"),
                    None => format!("{session_name} 本轮回复已中断"),
                };
                (notices::NoticeLevel::Error, "回复中断", body)
            }
        };
        if !window.is_window_active() {
            crate::notify::send_windows_toast(title, &body, Some(slug));
        }
        self.push_notice_with(
            level,
            Some(title.to_owned()),
            body,
            Some(notices::NoticeTarget::Session(slug.to_owned())),
            cx,
        );
    }

    pub(super) fn render_chat(
        &self,
        task: &Conversation,
        show_floating_details: bool,
        transcript_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.render_chat_surface(
            task,
            ChatSurface::Main,
            show_floating_details,
            transcript_width,
            window,
            cx,
        )
    }

    pub(super) fn render_chat_surface(
        &self,
        task: &Conversation,
        surface: ChatSurface,
        show_floating_details: bool,
        transcript_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let compact = surface.is_compact();
        let input_entity = self.chat_surface_input(surface);
        let chat = self.chats.tasks.get(&task.slug);
        let queue = self
            .chats
            .queues
            .as_ref()
            .ok()
            .and_then(|q| q.get(&task.slug));
        let phase = chat.map_or(&Phase::Offline, |chat| &chat.phase);
        let busy = self.is_processing() || self.form.is_some();
        let provider_enabled = self.settings.provider_enabled(task.agent);
        let provider_available = self.settings.can_use_provider(task.agent);
        let provider_notice = if provider_enabled {
            "正在管理供应商…"
        } else {
            "供应商已停用"
        };
        let send_ready = *phase == Phase::Idle && !busy && provider_available;
        let input_enabled = !busy && provider_available && phase.accepts_input();
        let can_type = !busy && provider_available && phase.accepts_draft();
        let saved = task.acp.as_ref().or_else(|| {
            chat.and_then(|chat| {
                chat.session
                    .as_ref()
                    .filter(|_| chat.restore != Some(acp::Restore::Unavailable))
            })
        });
        let mut transcript = col()
            .id(surface.id("acp-transcript"))
            .role(Role::Log)
            .aria_label(if compact { "协作聊天记录" } else { "聊天记录" })
            .relative()
            .flex_1()
            .min_h_0()
            .gap_2()
            .items_center()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|s, event, w, cx| s.show_chat_selection_menu(event, w, cx)),
            );
        let visible_chat = chat.filter(|chat| {
            !phase.is_opening()
                || matches!(phase, Phase::LoadingConfig | Phase::Saving)
                || chat.showing_cache
        });
        let empty_entries = visible_chat.is_none_or(|chat| chat.transcript.list.item_count() == 0);
        if let Some(chat) = visible_chat.filter(|_| !empty_entries) {
            let slug = task.slug.clone();
            let list_state = chat.transcript.list.clone();
            let item_count = list_state.item_count();
            let scroll_slug = slug.clone();
            let render_row = cx.processor(move |s, index, window, cx| {
                s.transcript_row_for(
                    &slug,
                    &s.chats.tasks[&slug],
                    index,
                    item_count,
                    surface,
                    window,
                    cx,
                )
                .into_any_element()
            });
            transcript = transcript
                .on_scroll(cx.listener(move |s, event: &ScrollEvent, _, cx| {
                    let viewport = list_state.viewport_bounds();
                    if viewport.size.width > px(0.) && viewport.contains(&event.position) {
                        return;
                    }
                    let dy = event.delta.pixel_delta(px(20.)).y;
                    if dy == px(0.) {
                        return;
                    }
                    list_state.scroll_by(-dy);
                    if dy > px(0.)
                        && let Some(chat) = s.chats.tasks.get_mut(&scroll_slug)
                        && chat.reading == ReadingState::Following
                    {
                        chat.reading = ReadingState::History;
                    }
                    cx.notify();
                }))
                .child(
                    // Keep padding on the first/last rows instead of on `list(...)`:
                    // gpui's `ListState::max_scroll_offset()` omits list padding while
                    // `set_offset_from_scrollbar()` includes it, leaving a dead zone at the bottom.
                    list(chat.transcript.list.clone(), render_row)
                        .w(px(transcript_width))
                        .flex_shrink_0()
                        .flex_1()
                        .min_h_0(),
                )
                .vertical_scrollbar(&chat.transcript.list);
        }
        let landing_latched = chat.is_some_and(|chat| chat.landing_latched.get());
        let restoring = !landing_latched
            && empty_entries
            && saved.is_some()
            && (*phase == Phase::Offline || phase.is_opening());
        if let Some(chat) = chat {
            chat.landing_latched.set(empty_entries && !restoring);
        }
        let landing = !compact && empty_entries && !restoring;
        let exiting_landing = !compact && chat.is_some_and(|chat| chat.exiting_landing);
        let switching_provider_target = match self.pending_command.as_ref() {
            Some(PendingCommand::ConfigureSession(slug, target)) if slug == &task.slug => {
                Some(*target)
            }
            _ => None,
        };
        let can_configure = task.can_configure()
            && empty_entries
            && !busy
            && queue.is_none()
            && matches!(
                phase,
                Phase::Idle | Phase::Connecting | Phase::LoadingConfig | Phase::Offline
            )
            && (*phase != Phase::Offline || saved.is_none());
        let can_switch_provider = task.can_configure()
            && empty_entries
            && queue.is_none()
            && self.form.is_none()
            && (!self.is_processing() || switching_provider_target.is_some())
            && matches!(
                phase,
                Phase::Idle
                    | Phase::Connecting
                    | Phase::LoadingConfig
                    | Phase::SwitchingModel
                    | Phase::Offline
            )
            && (*phase != Phase::Offline || saved.is_none());
        let dock_h = self.chats.dock_height(surface);
        if restoring {
            if phase.is_opening() {
                transcript = transcript
                    .justify_center()
                    .pb(px(dock_h))
                    .child(connection_indicator("正在恢复会话…", false, cx));
            } else {
                transcript = transcript
                    .justify_center()
                    .pb(px(dock_h))
                    .child(agent_icon(task.agent, cx).with_size(px(30.)))
                    .child(heading("恢复已保存的会话"))
                    .child(hint("从原工作目录恢复已保存的会话。", cx));
            }
        } else if compact && empty_entries {
            transcript = transcript
                .justify_center()
                .pb(px(dock_h))
                .px_4()
                .py_6()
                .gap_2()
                .child(
                col()
                    .id("side-chat-empty-state")
                    .debug_selector(|| "side-chat-empty-state".into())
                    .items_center()
                    .gap_2()
                    .child(agent_icon(task.agent, cx).with_size(px(28.)))
                    .child(hint(
                        if phase.is_opening() {
                            "正在连接协作会话…"
                        } else {
                            "暂无消息记录，可在下方继续协作"
                        },
                        cx,
                    )),
            );
        }
        let send_button = if *phase == Phase::Offline {
            if !provider_available {
                hint(provider_notice, cx).into_any_element()
            } else if self.view.work_dir.is_some() {
                self.button(
                    surface.id("chat-open"),
                    if saved.is_some() {
                        "恢复原会话"
                    } else {
                        "开始新对话"
                    },
                    Click::Chat(ChatAction::Open(task.slug.clone())),
                    busy,
                    cx,
                )
                .primary()
                .into_any_element()
            } else {
                self.button(
                    surface.id("chat-retry-worktree"),
                    "刷新工作区",
                    Click::Run(Command::Refresh),
                    busy,
                    cx,
                )
                .primary()
                .into_any_element()
            }
        } else {
            let chat = chat.unwrap();
            let generation = chat.generation;
            let running = phase.is_running();
            let enqueue = running || queue.is_some();
            let has_text = !input_entity.read(cx).value().trim().is_empty();
            let has_payload = has_text || !chat.draft_attachments.is_empty();
            let stop = ChatAction::Cancel(task.slug.clone(), generation);
            let send_key = self.settings.general.send_key.label();
            let stop_tooltip = if self.settings.general.escape_stops_agent {
                "取消本轮（Esc）"
            } else {
                "取消本轮"
            };
            let (icon, label, tooltip, action, disabled) = if running && !has_payload {
                (
                    gpui::assets::IconName::Pause,
                    "取消本轮",
                    stop_tooltip.to_owned(),
                    stop.clone(),
                    busy || *phase == Phase::Cancelling,
                )
            } else {
                (
                    gpui::assets::IconName::CornerDownLeft,
                    if enqueue {
                        "加入队列"
                    } else {
                        "发送消息"
                    },
                    if enqueue && task.draft {
                        "正在保存会话".into()
                    } else if enqueue {
                        if chat.can_steer() && self.settings.general.send_key == SendKey::Enter {
                            format!("加入队列（{send_key}）· Ctrl+Enter 插话")
                        } else {
                            format!("加入队列（{send_key}）")
                        }
                    } else {
                        format!("发送消息（{send_key}）")
                    },
                    ChatAction::Send(task.slug.clone(), generation),
                    !has_payload
                        || !input_enabled
                        || chat.attachment_import.is_some()
                        || (enqueue && task.draft),
                )
            };
            let primary = Button::new(surface.id("chat-action"))
                .primary()
                .icon(icon)
                .w(px(48.))
                .h(px(34.))
                .rounded(px(10.))
                .accessibility_label(label)
                .tooltip(tooltip)
                .disabled(disabled)
                .on_click(
                    cx.listener(move |s, _, w, cx| s.click(Click::Chat(action.clone()), w, cx)),
                );
            row()
                .gap_1()
                .when(running && has_payload, |d| {
                    d.child(
                        Button::new(surface.id("chat-stop"))
                            .ghost()
                            .icon(gpui::assets::IconName::Pause)
                            .size(px(32.))
                            .rounded(px(8.))
                            .accessibility_label("取消本轮")
                            .tooltip(stop_tooltip)
                            .disabled(busy || *phase == Phase::Cancelling)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(Click::Chat(stop.clone()), w, cx)
                            })),
                    )
                })
                .child(primary)
                .into_any_element()
        };
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let popup_panel = if *phase != Phase::Offline && input_enabled {
            self.render_composer_popup_for(surface, cx)
        } else {
            None
        };
        let popup_open = popup_panel.is_some();
        let composer_focused = input_entity.focus_handle(cx).is_focused(window);
        let composer_focus = transition(
            surface.id("chat-composer-focus"),
            if composer_focused { 1.0_f32 } else { 0.0 },
            Transition::new(Duration::from_millis(220)),
            window,
            cx,
        );
        let composer_running = transition(
            surface.id("chat-composer-running"),
            if phase.is_running() { 1.0_f32 } else { 0.0 },
            Transition::new(Duration::from_millis(260)),
            window,
            cx,
        );
        let floor_energy = transition(
            SharedString::from(format!("chat-floor-energy-{}", task.slug)),
            if phase.is_running() { 1.0_f32 } else { 0.0 },
            Transition::new(Duration::from_millis(950)).easing(Easing::EaseInOut),
            window,
            cx,
        );
        // Keep the calm idle swell alive only while the window is focused; a
        // running turn (or its wind-down) always animates.
        let floor_animate =
            !cx.reduce_motion() && (floor_energy > 0.001 || window.is_window_active());
        let composer_ring = cx.theme().ring;
        let composer_dark = cx.theme().is_dark();
        let composer_radius = px(18.);
        let composer_border =
            composer_glass_border(&surfaces, composer_ring, composer_focus, composer_dark);
        let composer_selector = surface.id("chat-composer").to_string();
        let composer = col()
            .id(surface.id("chat-composer"))
            .debug_selector(move || composer_selector.clone())
            .flex_shrink_0()
            .px_3p5()
            .pt_3()
            .pb_2p5()
            .gap_2()
            .rounded(composer_radius)
            .bg(surfaces.composer)
            .border_1()
            .border_color(composer_border)
            .shadow(effects::composer_glass_shadows(
                Surfaces::pane_shadow(cx),
                composer_focus,
                composer_dark,
            ))
            .when(can_type, |d| {
                d.on_drop(cx.listener(move |s, paths: &ExternalPaths, _, cx| {
                    if let Some((slug, generation)) = s.attachment_target_for(surface) {
                        let sources = paths
                            .paths()
                            .iter()
                            .cloned()
                            .map(AttachmentSource::File)
                            .collect();
                        s.import_chat_attachments(
                            slug,
                            generation,
                            std::future::ready(Ok(sources)),
                            cx,
                        );
                    }
                }))
            })
            .when_some(
                chat.and_then(|chat| chat.pending_fork.as_ref()),
                |d, fork| {
                    let clear_slug = task.slug.clone();
                    d.child(
                        row()
                            .id(surface.id("fork-context-banner"))
                            .w_full()
                            .px_2p5()
                            .py_1p5()
                            .gap_2()
                            .rounded(px(9.))
                            .bg(surfaces.tint)
                            .border_1()
                            .border_color(surfaces.accent_edge)
                            .child(
                                Icon::new(gpui::assets::IconName::GitBranch)
                                    .with_size(px(13.))
                                    .text_color(cx.theme().ring)
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .id(surface.id("fork-context-banner-text"))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .tooltip({
                                        let tip = format!(
                                            "已从「{}」分叉 · 首条消息将自动附带前 {} 条历史上下文",
                                            fork.origin_name, fork.message_count
                                        );
                                        move |w, cx| Tooltip::new(tip.clone()).build(w, cx)
                                    })
                                    .child(format!(
                                        "已从「{}」分叉 · 首条消息将自动附带前 {} 条历史上下文",
                                        fork.origin_name, fork.message_count
                                    )),
                            )
                            .child(
                                Button::new(surface.id("clear-fork-seed"))
                                    .ghost()
                                    .xsmall()
                                    .size(px(20.))
                                    .rounded(px(5.))
                                    .icon(IconName::Close)
                                    .tooltip("移除分叉上下文（作为全新会话发送）")
                                    .accessibility_label("移除分叉上下文")
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::ClearForkSeed(
                                                clear_slug.clone(),
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                },
            )
            .when_some(chat.filter(|_| *phase != Phase::Offline), |d, chat| {
                d.when(!chat.draft_attachments.is_empty(), |d| {
                    d.child(
                        row()
                            .id(surface.id("draft-attachments"))
                            .role(Role::Group)
                            .aria_label("待发附件")
                            .flex_wrap()
                            .items_end()
                            .gap_2()
                            .children(
                                chat.draft_attachments
                                    .iter()
                                    .map(|draft| self.draft_attachment(draft, &task.slug, cx)),
                            ),
                    )
                })
                .when(chat.attachment_import.is_some(), |d| {
                    d.child(hint("正在添加附件…", cx))
                })
                .when_some(chat.attachment_error.as_ref(), |d, error| {
                    d.child(error_message("attachment-error", error, cx))
                })
            })
            .when(*phase != Phase::Offline, |d| {
                d.child(
                    self.composer_input_for(surface, cx)
                        .capture_action(cx.listener(
                            move |s, _: &gpui::component::input::Paste, _, cx| {
                                if s.paste_chat_attachments_for(surface, cx) {
                                    cx.stop_propagation();
                                }
                            },
                        ))
                        .child(
                            Textarea::new(input_entity)
                                .token(move |token, _, _| {
                                    let text = token.token().text().clone();
                                    let trailing_gap = if text.ends_with(char::is_whitespace) {
                                        px(8.)
                                    } else {
                                        px(0.)
                                    };
                                    let max_pill_width =
                                        (token.available_width() - trailing_gap).max(px(1.));
                                    div().pr(trailing_gap).child(
                                        div()
                                            .id((
                                                if compact {
                                                    "side-chat-reference"
                                                } else {
                                                    "chat-reference"
                                                },
                                                token.range().start,
                                            ))
                                            .tooltip(move |w, cx| {
                                                Tooltip::new(text.clone()).build(w, cx)
                                            })
                                            .child(
                                                gpui::component::input::InputToken::new(token)
                                                    .px_2()
                                                    .max_w(max_pill_width),
                                            ),
                                    )
                                })
                                .appearance(false)
                                .aria_label(if compact { "协作消息" } else { "聊天消息" })
                                .disabled(!can_type),
                        ),
                )
            })
            .when(*phase != Phase::Offline && !provider_available, |d| {
                d.child(hint(provider_notice, cx))
            })
            .child(
                row()
                    .gap_1p5()
                    .items_end()
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .min_h(px(34.))
                            .flex_wrap()
                            .content_center()
                            .gap_1()
                            .when_some(chat.filter(|_| *phase != Phase::Offline), |d, chat| {
                                let action =
                                    ChatAction::AddAttachments(task.slug.clone(), chat.generation);
                                let mention_slug = task.slug.clone();
                                d.child(
                                    Button::new(surface.id("chat-add-attachments"))
                                        .ghost()
                                        .icon(gpui::assets::IconName::Paperclip)
                                        .size(px(30.))
                                        .rounded(px(8.))
                                        .accessibility_label("添加附件")
                                        .tooltip("添加附件 · 支持多选、拖入、Ctrl+V")
                                        .disabled(
                                            !can_type || chat.attachment_import.is_some(),
                                        )
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(Click::Chat(action.clone()), w, cx)
                                        })),
                                )
                                .child(
                                    Button::new(surface.id("chat-trigger-mention"))
                                        .ghost()
                                        .icon(gpui::assets::IconName::AtSign)
                                        .size(px(30.))
                                        .rounded(px(8.))
                                        .accessibility_label("引用工作台数据")
                                        .tooltip("引用会话、模型、文件等（@）")
                                        .disabled(!input_enabled)
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(
                                                Click::Chat(ChatAction::TriggerMention(
                                                    mention_slug.clone(),
                                                )),
                                                w,
                                                cx,
                                            )
                                        })),
                                )
                                .child(div().w(px(1.)).h(px(16.)).mx_1().bg(surfaces.line))
                            })
                            .child(self.model_selector(
                                task,
                                chat,
                                send_ready,
                                can_switch_provider,
                                switching_provider_target,
                                compact,
                                cx,
                            ))
                            .when(
                                chat.is_some_and(|c| c.showing_cache && c.phase.is_opening()),
                                |d| {
                                    d.child(
                                        row()
                                            .pl_1()
                                            .gap_1p5()
                                            .items_center()
                                            .child(loading_bars(cx.theme().ring, 0.45))
                                            .child(hint("后台恢复中…", cx).text_xs()),
                                    )
                                },
                            )
                            .when_some(
                                self.thought_selector(task, chat, send_ready, compact, cx),
                                |d, el| d.child(el),
                            )
                            .when_some(
                                self.speed_selector(task, chat, send_ready, compact, cx),
                                |d, el| d.child(el),
                            ),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .min_h(px(34.))
                            .gap_1p5()
                            .when_some(
                                self.mode_selector(task, chat, send_ready, compact, cx),
                                |d, el| d.child(el),
                            )
                            .child(send_button),
                    ),
            );
        let dock_spring = SpringAnimation::new(SpringConfig::new(220.0, 28.0, 1.0))
            .to(if landing { 1.0_f32 } else { 0.0_f32 })
            .with_epsilon(0.001);
        let floor_dock_spring = SpringAnimation::new(SpringConfig::new(220.0, 28.0, 1.0))
            .to(if landing { 1.0_f32 } else { 0.0_f32 })
            .with_epsilon(0.001);
        let hero_spring = SpringAnimation::new(SpringConfig::new(220.0, 28.0, 1.0))
            .to(if landing { 1.0_f32 } else { 0.0_f32 })
            .with_epsilon(0.001);
        let viewport_h = f32::from(window.viewport_size().height);
        let bottom_lift = if compact {
            0.0
        } else {
            (viewport_h - 360.0).max(0.0) * 0.50
        };
        // While a saved session is still being restored we don't yet know whether the
        // floor belongs docked or centered, so keep it hidden and fade it in from
        // nothing once the layout settles (also replays on every session switch).
        let floor_element = (!compact && !restoring).then(|| {
            let fade = effects::mount_fade(
                SharedString::from(format!("ambient-floor-enter-{}", task.slug)),
                Duration::from_millis(900),
                window,
                cx,
            );
            div()
                .absolute()
                .inset_0()
                .opacity(fade)
                .child(ambient_floor::ambient_floor(
                    surface.id("chat-ambient-floor"),
                    SharedString::from(format!("ambient-floor-dock-{}", task.slug)),
                    floor_dock_spring,
                    bottom_lift,
                    viewport_h,
                    cx.theme().ring,
                    floor_energy,
                    cx.theme().is_dark(),
                    floor_animate,
                    window,
                    cx,
                ))
        });
        let active_bot_present = task
            .bot_id
            .and_then(|id| self.view.library.global_bot(id))
            .is_some();
        // Keep the Bot row's space stable while the session connects / loads config
        // (pills only toggle disabled), so the hero never jumps by a row.
        let show_bot_capsule =
            task.can_configure() && empty_entries && !self.view.library.global_bots.is_empty();
        let hero_h = 136.0_f32
            + if active_bot_present { 26.0 } else { 0.0 }
            + if show_bot_capsule { 46.0 } else { 0.0 };
        let show_hero = landing || exiting_landing;
        let composer_veil = Hsla {
            a: if composer_dark { 0.56 } else { 0.62 },
            ..surfaces.content
        };
        let composer_box = div()
            .relative()
            .w_full()
            .flex_shrink_0()
            .occlude()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(composer_radius)
                    .bg(composer_veil),
            )
            .child(composer)
            .child(effects::glass_rim(
                composer_ring,
                composer_radius,
                composer_focus,
                composer_dark,
            ))
            // Paint the border comet as a sibling after `composer` so it sits
            // directly on top of the rounded 1px border without corner clipping.
            .when(composer_running > 0.001, |d| {
                d.child(effects::border_comet(
                    surface.id("chat-composer-comet"),
                    composer_ring,
                    composer_radius,
                    composer_running,
                    composer_dark,
                ))
            });
        let steady_dock = col()
            .w_full()
            .when_some(chat.and_then(|chat| chat.error.as_ref()), |d, error| {
                if is_auth_error(error) {
                    let agent = task.agent;
                    let (logging_in, busy) = self.settings.provider_login_state(agent);
                    let wait_hint = if agent.supports_quota() {
                        "正在等待登录完成，请在打开的浏览器中完成认证…"
                    } else if matches!(agent, Agent::CodeBuddyChat | Agent::PiChat) {
                        "请在弹出的终端中输入 /login 完成认证，登录成功后将自动关闭终端并刷新状态…"
                    } else {
                        "正在等待登录完成，请在弹出的终端中完成认证，完成后将自动刷新状态…"
                    };
                    let banner = row()
                        .w_full()
                        .occlude()
                        .rounded(px(14.))
                        .border_1()
                        .border_color(cx.theme().danger.opacity(0.28))
                        .bg(surfaces.content.blend(cx.theme().danger.opacity(0.06)))
                        .px_3p5()
                        .py_2p5()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .child(
                            col()
                                .flex_1()
                                .min_w(px(if compact { 160. } else { 220. }))
                                .gap_1()
                                .child(error_message("acp-error", error, cx))
                                .when(logging_in, |c| c.child(hint(wait_hint, cx).text_xs())),
                        )
                        .child(
                            row()
                                .gap_2()
                                .flex_shrink_0()
                                .child(
                                    Button::new(surface.id("chat-auth-login"))
                                        .small()
                                        .primary()
                                        .rounded(px(8.))
                                        .loading(logging_in)
                                        .disabled(busy)
                                        .label(if logging_in {
                                            "登录中…"
                                        } else {
                                            "立即登录"
                                        })
                                        .accessibility_label(format!("立即登录 {}", agent.name()))
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.request_provider_action(
                                                agent,
                                                crate::providers::Action::Login,
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new(surface.id("chat-auth-settings"))
                                        .small()
                                        .ghost()
                                        .rounded(px(8.))
                                        .label("供应商设置")
                                        .accessibility_label("打开供应商设置")
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            s.open_providers_settings(w, cx);
                                        })),
                                ),
                        );
                    d.child(chat_column_for(surface).py_2().child(banner))
                } else {
                    d.child(
                        chat_column_for(surface)
                            .py_2()
                            .child(div().w_full().occlude().child(error_message(
                                "acp-error",
                                error,
                                cx,
                            ))),
                    )
                }
            })
            .when_some(
                chat.and_then(|chat| chat.queue_error.as_ref()),
                |d, error| {
                    d.child(
                        chat_column_for(surface)
                            .py_2()
                            .child(div().w_full().occlude().child(error_message(
                                "queue-error",
                                error,
                                cx,
                            ))),
                    )
                },
            )
            .when_some(
                chat.and_then(|chat| chat.timing_error.as_ref()),
                |d, error| {
                    d.child(
                        chat_column_for(surface)
                            .py_2()
                            .child(div().w_full().occlude().child(error_message(
                                "reply-timing-error",
                                error,
                                cx,
                            ))),
                    )
                },
            )
            .child(
                self.composer_panels(task, chat, surface, cx)
                    .when_some(chat.zip(queue), |d, (chat, queue)| {
                        d.child(
                            div().w_full().flex_shrink_0().occlude().child(
                                self.message_queue(
                                    &task.slug,
                                    surface,
                                    chat,
                                    queue,
                                    busy,
                                    provider_available,
                                    window,
                                    cx,
                                ),
                            ),
                        )
                    })
                    .child(composer_box),
            );
        let measure_slug = task.slug.clone();
        let measured_steady_dock = div()
            .w_full()
            .on_children_prepainted(cx.processor(
                move |s, bounds: Vec<Bounds<Pixels>>, w, cx| {
                if landing {
                    return;
                }
                if let Some(first) = bounds.first() {
                    let h = f32::from(first.size.height);
                    if h > 20.0 && s.chats.set_dock_height(surface, h) {
                        if let Some(chat) = s.chats.tasks.get(&measure_slug) {
                            chat.transcript.remeasure_tail();
                        }
                        cx.defer_in(w, |_, _, cx| cx.notify());
                    }
                }
            }))
            .child(steady_dock);
        let dock_overlay = col()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .max_h_full()
            .justify_end()
            .when(show_hero, |d| {
                let active_bot = task
                    .bot_id
                    .and_then(|id| self.view.library.global_bot(id));
                let in_project = self
                    .view
                    .library
                    .session_workspace(&task.slug)
                    .is_some_and(|(project, _, _)| !project.scratch);
                let bot_capsule = show_bot_capsule.then(|| {
                    let pills = self
                        .view
                        .library
                        .global_bots
                        .iter()
                        .enumerate()
                        .map(|(i, bot)| {
                            let selected = task.bot_id == Some(bot.id);
                            let next = (!selected).then_some(bot.id);
                            let tip = if selected {
                                format!("取消使用 Bot「{}」", bot.name)
                            } else if in_project {
                                format!(
                                    "在当前项目中以 Bot「{}」身份对话（{} · 携带项目记忆与专属记忆）",
                                    bot.name,
                                    bot.agent.name()
                                )
                            } else {
                                format!(
                                    "以 Bot「{}」身份对话（{}）",
                                    bot.name,
                                    bot.agent.name()
                                )
                            };
                            self.segment_pill(
                                ("chat-hero-bot", i),
                                bot.name.clone(),
                                Icon::new(gpui::assets::IconName::Bot),
                                selected,
                                !can_configure || !self.settings.can_use_provider(bot.agent),
                                Some(tip),
                                Click::AssignSessionBot(task.slug.clone(), next),
                                cx,
                            )
                        });
                    row()
                        .gap_2()
                        .flex_wrap()
                        .justify_center()
                        .items_center()
                        .child(hint("以 Bot 身份", cx).text_xs())
                        .child(segment_group(cx).flex_wrap().justify_center().children(pills))
                });
                let hero_icon = if active_bot.is_some() {
                    div()
                        .size(px(38.))
                        .rounded_xl()
                        .bg(cx.theme().primary.opacity(0.12))
                        .border_1()
                        .border_color(cx.theme().primary.opacity(0.28))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(gpui::assets::IconName::Bot)
                                .with_size(px(19.))
                                .text_color(cx.theme().primary),
                        )
                } else {
                    div()
                        .size(px(38.))
                        .rounded_xl()
                        .bg(Surfaces::new(cx).card)
                        .border_1()
                        .border_color(cx.theme().border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(agent_icon(task.agent, cx).with_size(px(19.)))
                };
                let hero_title = match active_bot {
                    Some(bot) => format!("与 {} 对话", bot.name),
                    None => "有什么可以帮你？".to_owned(),
                };
                let hero_subtitle = active_bot.map(|_| {
                    if in_project {
                        "已启用角色设定、专属记忆与当前项目记忆"
                    } else {
                        "已启用角色设定与专属记忆"
                    }
                });
                let hero = chat_column()
                    .pt(px(36.))
                    .pb_3p5()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(hero_icon)
                    .child(
                        div()
                            .text_size(rems(1.3125))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(hero_title),
                    )
                    .when_some(hero_subtitle, |col, sub| {
                        col.child(hint(sub, cx).text_xs().text_center())
                    })
                    .children(bot_capsule);
                d.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .justify_end()
                        .child(hero)
                        .with_spring(
                            SharedString::from(format!("composer-hero-{}", task.slug)),
                            hero_spring,
                            move |el, p| {
                                let t = p.clamp(0.0, 1.0);
                                let fade = ((t - 0.25) / 0.75).clamp(0.0, 1.0);
                                if t <= 0.002 {
                                    el.overflow_hidden().h(px(0.)).opacity(0.)
                                } else if t >= 0.995 {
                                    el.opacity(1.)
                                } else {
                                    el.overflow_hidden().h(px(hero_h * t)).opacity(fade)
                                }
                            },
                        ),
                )
            })
            .when_some(popup_panel, |d, panel| {
                d.child(
                    chat_column_for(surface)
                        .pb_2()
                        .child(div().w_full().occlude().child(panel)),
                )
            })
            .child(measured_steady_dock)
            .when(!compact, |d| {
                d.child(div().w_full().flex_shrink_0().with_spring(
                    SharedString::from(format!("composer-dock-{}", task.slug)),
                    dock_spring,
                    move |el, p| {
                        let t = p.clamp(0.0, 1.0);
                        el.h(px((bottom_lift * t).max(0.0)))
                    },
                ))
            });
        col()
            .key_context("YiChat")
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .when(!compact, |d| {
                d.when_some(self.view.library.member_group(&task.slug), |d, group| {
                    d.child(
                        row().px_3().py_1().child(
                            self.button(
                                "return-to-group",
                                format!("返回群聊 · {}", group.name),
                                Click::Run(Command::SelectGroup(Some(group.id))),
                                busy,
                                cx,
                            )
                            .small()
                            .ghost(),
                        ),
                    )
                })
                .when_some(self.collaboration_origin(task, cx), |d, link| d.child(link))
                .when(self.chats.search_open, |d| {
                    d.child(self.render_chat_search_bar(window, cx))
                })
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(transcript_viewport(
                        transcript,
                        visible_chat,
                        task,
                        surface,
                        &surfaces,
                        cx,
                    ))
                    // Ambient optical horizon mist sits over the dissolving bottom
                    // of scrolling messages and below the floating composer dock.
                    .children(floor_element)
                    .children(scroll_to_bottom_overlay(
                        visible_chat,
                        task,
                        surface,
                        dock_h,
                        popup_open,
                        &surfaces,
                        window,
                        cx,
                    ))
                    .child(dock_overlay),
            )
            .when(!compact && show_floating_details, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_2p5()
                        .right_3()
                        .child(self.session_details_button(task, cx)),
                )
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn segment_pill(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        icon: Icon,
        selected: bool,
        disabled: bool,
        tip: Option<String>,
        action: Click,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let label = label.into();
        let clickable =
            !disabled && (!selected || matches!(action, Click::AssignSessionBot(_, None)));
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .h(px(26.))
            .px_3()
            .rounded_full()
            .border_1()
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(rems(0.78125))
            .when(selected, |d| {
                d.bg(cx.theme().ring.opacity(0.15))
                    .border_color(cx.theme().ring.opacity(0.19))
                    .text_color(cx.theme().foreground)
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .when(!selected, |d| {
                d.border_color(transparent_black())
                    .text_color(cx.theme().muted_foreground)
                    .when(!disabled, |d| {
                        d.cursor_pointer()
                            .hover(|s| {
                                s.bg(cx.theme().secondary_hover)
                                    .text_color(cx.theme().foreground)
                            })
                            .active(|s| s.bg(cx.theme().button_active))
                    })
            })
            .when(disabled, |d| d.opacity(0.55))
            .child(icon.xsmall())
            .child(label)
            .when(clickable, |d| {
                d.cursor_pointer()
                    .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
            })
            .when_some(tip, |d, tip| {
                d.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
            })
    }

    fn composer_panels(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        surface: ChatSurface,
        cx: &Context<Self>,
    ) -> Div {
        let column = chat_column_for(surface).pb_3().gap_2().min_h_0();
        let Some(chat) = chat else { return column };
        if chat.permissions.is_empty() {
            return column.when_some(chat.questions.front(), |d, card| {
                d.child(
                    div()
                        .w_full()
                        .min_h_0()
                        .occlude()
                        .child(self.question_card(card, chat, task, cx)),
                )
            });
        }
        let approvals = col()
            .id(SharedString::from(format!("approvals-{}", task.slug)))
            .role(Role::Group)
            .aria_label("会话审批")
            .min_h_0()
            .max_h(px(APPROVAL_MAX_HEIGHT))
            .overflow_hidden()
            .occlude();
        if let [permission] = chat.permissions.as_slice() {
            return column.child(approvals.child(self.permission(0, permission, chat, task, cx)));
        }
        let cards = chat.permissions.iter().enumerate().map(|(i, permission)| {
            div()
                .w_full()
                .flex_shrink_0()
                .child(self.permission(i, permission, chat, task, cx))
        });
        column.child(
            div().w_full().min_h_0().occlude().child(
                scroll_edges::VerticalScroll::new(approvals.gap_2().children(cards))
                    .max_h(px(APPROVAL_MAX_HEIGHT)),
            ),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn model_selector(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        enabled: bool,
        can_switch_provider: bool,
        switching_provider_target: Option<Agent>,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let display_agent = switching_provider_target.unwrap_or(task.agent);
        let phase = chat.map_or(&Phase::Offline, |chat| &chat.phase);
        let is_connecting = switching_provider_target.is_some()
            || matches!(phase, Phase::Connecting | Phase::LoadingConfig);
        let is_switching_model =
            matches!(phase, Phase::SwitchingModel) || chat.is_some_and(|c| c.applying_default);
        let runtime_models = (!is_connecting)
            .then(|| chat.and_then(|chat| chat.models.as_ref()))
            .flatten();
        let fallback_models = if !is_connecting && runtime_models.is_none() {
            chat.and_then(|chat| {
                fallback_model_config_for(
                    &self.view.library,
                    &self.settings.chat_defaults,
                    &self.ui_state.known_models,
                    &self.chats.provider_configs,
                    task,
                    chat,
                )
            })
        } else {
            None
        };
        let models = runtime_models.or(fallback_models.as_ref());
        let name = models
            .map(|m| m.current_name())
            .filter(|name| !name.is_empty());
        let trigger_state = model_selector_trigger_state(
            display_agent,
            phase,
            chat.is_some_and(|c| c.showing_cache),
            switching_provider_target.is_some(),
            is_switching_model,
            name,
            can_switch_provider,
            enabled && models.is_some_and(|m| !m.choices.is_empty()),
        );
        let tooltip = if can_switch_provider {
            format!(
                "{} · {}（点击切换供应商或模型）",
                display_agent.name(),
                trigger_state.label
            )
        } else {
            format!("{} · {}", display_agent.name(), trigger_state.label)
        };
        let trigger = Button::new(SharedString::from(format!("chat-model-{}", task.slug)))
            .debug_selector(|| "chat-model-trigger".into())
            .small()
            .ghost()
            .icon(agent_icon(display_agent, cx).with_size(px(15.)))
            .child(
                row()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        div()
                            .max_w(px(180.))
                            .truncate()
                            .child(trigger_state.label.clone()),
                    )
                    .when(trigger_state.loading, |r| {
                        r.child(Spinner::new().xsmall().color(cx.theme().ring))
                    }),
            )
            .accessibility_label(format!("选择模型 · {}", trigger_state.label))
            .tooltip(tooltip)
            .dropdown_caret(true);

        if !trigger_state.can_open {
            return trigger.disabled(true).into_any_element();
        }

        let slug = task.slug.clone();
        let slug_open = task.slug.clone();
        let default_open = self.chats.model_popover_open.as_deref() == Some(task.slug.as_str());
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let popover_bg = cx.theme().popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let weak_open = cx.weak_entity();
        let weak_content = cx.weak_entity();

        Popover::new(SharedString::from(format!(
            "chat-model-popover-{}",
            task.slug
        )))
        .anchor(if compact {
            Anchor::BottomRight
        } else {
            Anchor::BottomLeft
        })
        .offset(px(6.))
        .default_open(default_open)
        .p_0()
        .w(px(if compact { 286. } else { 344. }))
        .bg(popover_bg)
        .rounded(px(14.))
        .border_1()
        .border_color(line)
        .shadow(shadow)
        .trigger(trigger)
        .on_open_change(move |open, _, cx| {
            let open = *open;
            let slug_open = slug_open.clone();
            let _ = weak_open.update(cx, |s, _| {
                if open {
                    s.chats.model_popover_open = Some(slug_open);
                } else if s.chats.model_popover_open.as_deref() == Some(slug_open.as_str()) {
                    s.chats.model_popover_open = None;
                }
            });
        })
        .content(move |_, window, cx| {
            let popover = cx.weak_entity();
            let Some(workspace) = weak_content.upgrade() else {
                return div().into_any_element();
            };
            let max_body_h = (f32::from(window.viewport_size().height) - 220.).clamp(150., 280.);
            workspace
                .read(cx)
                .render_model_popover(&slug, weak_content.clone(), popover, max_body_h, cx)
                .into_any_element()
        })
        .into_any_element()
    }

    fn render_model_popover(
        &self,
        slug: &str,
        weak: WeakEntity<Self>,
        popover: WeakEntity<PopoverState>,
        max_body_h: f32,
        cx: &App,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let Some((_, _, task)) = self.view.library.session_workspace(slug) else {
            return col().p_3().child(hint("会话不可用", cx).text_xs());
        };
        let chat = self.chats.tasks.get(slug);
        let phase = chat.map_or(&Phase::Offline, |chat| &chat.phase);
        let switching_provider_target = match self.pending_command.as_ref() {
            Some(PendingCommand::ConfigureSession(target_slug, target)) if target_slug == slug => {
                Some(*target)
            }
            _ => None,
        };
        let display_agent = switching_provider_target.unwrap_or(task.agent);
        let empty_entries = chat.is_none_or(|chat| chat.transcript.list.item_count() == 0);
        let queue = self
            .chats
            .queues
            .as_ref()
            .ok()
            .and_then(|q| q.get(slug));
        let saved = task.acp.as_ref().or_else(|| {
            chat.and_then(|chat| {
                chat.session
                    .as_ref()
                    .filter(|_| chat.restore != Some(acp::Restore::Unavailable))
            })
        });
        let can_switch_provider = task.can_configure()
            && empty_entries
            && queue.is_none()
            && self.form.is_none()
            && (!self.is_processing() || switching_provider_target.is_some())
            && matches!(
                phase,
                Phase::Idle
                    | Phase::Connecting
                    | Phase::LoadingConfig
                    | Phase::SwitchingModel
                    | Phase::Offline
            )
            && (*phase != Phase::Offline || saved.is_none());
        let is_connecting = switching_provider_target.is_some()
            || matches!(phase, Phase::Connecting | Phase::LoadingConfig);
        let is_switching_model =
            matches!(phase, Phase::SwitchingModel) || chat.is_some_and(|c| c.applying_default);
        let provider_available = self.settings.can_use_provider(display_agent);

        let runtime_models = (!is_connecting)
            .then(|| chat.and_then(|chat| chat.models.as_ref()))
            .flatten();
        let fallback_models = if !is_connecting && runtime_models.is_none() {
            chat.and_then(|chat| {
                fallback_model_config_for(
                    &self.view.library,
                    &self.settings.chat_defaults,
                    &self.ui_state.known_models,
                    &self.chats.provider_configs,
                    task,
                    chat,
                )
            })
        } else {
            None
        };
        let models = runtime_models.or(fallback_models.as_ref());
        let can_select_model = *phase == Phase::Idle
            && !self.is_processing()
            && self.form.is_none()
            && provider_available
            && !is_switching_model;

        let slug_owned = slug.to_owned();
        let header = if can_switch_provider {
            let status_badge: Option<AnyElement> = if is_connecting {
                Some(
                    row()
                        .gap_1p5()
                        .items_center()
                        .child(Spinner::new().xsmall().color(cx.theme().ring))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().ring)
                                .child(if switching_provider_target.is_some() {
                                    "切换中…"
                                } else {
                                    "连接中…"
                                }),
                        )
                        .into_any_element(),
                )
            } else if is_switching_model {
                Some(
                    row()
                        .gap_1p5()
                        .items_center()
                        .child(Spinner::new().xsmall().color(cx.theme().ring))
                        .child(div().text_xs().text_color(cx.theme().ring).child("切换中…"))
                        .into_any_element(),
                )
            } else if chat.and_then(|c| c.error.as_ref()).is_some() {
                Some(
                    div()
                        .text_xs()
                        .text_color(surfaces.negative)
                        .child("连接异常")
                        .into_any_element(),
                )
            } else {
                models.map(|m| {
                    div()
                        .text_xs()
                        .text_color(surfaces.soft)
                        .child(format!("{} 个模型", m.choices.len()))
                        .into_any_element()
                })
            };

            let provider_pills = Agent::ALL
                .into_iter()
                .enumerate()
                .filter(|(_, agent)| self.settings.provider_enabled(*agent))
                .map(|(i, agent)| {
                    let selected = display_agent == agent;
                    let available = self.settings.can_use_provider(agent);
                    let loading_this = selected && is_connecting;
                    let clickable = available && !selected && self.pending_command.is_none();
                    let weak_click = weak.clone();
                    let slug_click = slug_owned.clone();
                    let tip = if !available {
                        format!("{} 正在管理中，暂不可切换", agent.name())
                    } else if selected {
                        format!("当前供应商：{}", agent.name())
                    } else {
                        format!("切换到 {}", agent.name())
                    };
                    div()
                        .id(("model-popover-provider", i))
                        .debug_selector(move || format!("model-popover-provider-{i}"))
                        .role(Role::Button)
                        .aria_label(format!("切换到 {}", agent.name()))
                        .h(px(28.))
                        .px_2p5()
                        .rounded(px(8.))
                        .border_1()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_xs()
                        .when(selected, |d| {
                            d.bg(cx.theme().ring.opacity(0.14))
                                .border_color(cx.theme().ring.opacity(0.32))
                                .text_color(cx.theme().foreground)
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!selected, |d| {
                            d.bg(surfaces.content)
                                .border_color(surfaces.line)
                                .text_color(surfaces.soft)
                                .when(clickable, |d| {
                                    d.cursor_pointer().hover(|s| {
                                        s.border_color(surfaces.accent_edge)
                                            .bg(surfaces.tint)
                                            .text_color(cx.theme().foreground)
                                    })
                                })
                        })
                        .when(!available, |d| d.opacity(0.5))
                        .child(agent_icon(agent, cx).with_size(px(14.)))
                        .child(agent.name())
                        .when(loading_this, |d| {
                            d.child(Spinner::new().xsmall().color(cx.theme().ring))
                        })
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .when(clickable, |d| {
                            d.on_click(move |_, w, cx| {
                                let _ = weak_click.update(cx, |s, cx| {
                                    s.click(
                                        Click::ConfigureSession(slug_click.clone(), agent),
                                        w,
                                        cx,
                                    );
                                });
                            })
                        })
                });

            col()
                .w_full()
                .px_3()
                .pt_3()
                .pb_2p5()
                .gap_2()
                .border_b_1()
                .border_color(surfaces.line)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(surfaces.soft)
                                .child("供应商"),
                        )
                        .children(status_badge),
                )
                .child(row().w_full().flex_wrap().gap_1p5().children(provider_pills))
        } else {
            row()
                .w_full()
                .px_3()
                .py_2p5()
                .justify_between()
                .items_center()
                .border_b_1()
                .border_color(surfaces.line)
                .child(
                    row()
                        .items_center()
                        .gap_1p5()
                        .child(agent_icon(display_agent, cx).with_size(px(14.)))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(display_agent.name()),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(surfaces.soft)
                        .child("会话已绑定供应商"),
                )
        };

        let body = if is_connecting {
            let loading_text = if switching_provider_target.is_some() {
                format!("正在切换至 {}…", display_agent.name())
            } else if matches!(phase, Phase::LoadingConfig) {
                format!("正在加载 {} 可用模型…", display_agent.name())
            } else {
                format!("正在连接 {} 并获取模型列表…", display_agent.name())
            };
            let cached_preview = self
                .ui_state
                .known_models
                .get(settings::provider_config_key(display_agent))
                .filter(|list| !list.is_empty());
            let default_for_agent = self.settings.chat_defaults.default_model(display_agent);

            let preview = if let Some(cached) = cached_preview {
                let rows = cached.iter().map(|choice| {
                    let is_default = default_for_agent
                        .is_some_and(|v| v.eq_ignore_ascii_case(&choice.value));
                    row()
                        .w_full()
                        .min_h(px(30.))
                        .px_2p5()
                        .py_1()
                        .rounded(px(8.))
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .text_color(surfaces.soft)
                                .child(choice.name.clone()),
                        )
                        .when(is_default, |r| {
                            r.child(
                                div()
                                    .text_xs()
                                    .text_color(surfaces.soft)
                                    .flex_shrink_0()
                                    .child("默认"),
                            )
                        })
                });
                scroll_edges::VerticalScroll::new(
                    col()
                        .id("model-popover-preview-list")
                        .w_full()
                        .gap_0p5()
                        .opacity(0.6)
                        .children(rows),
                )
                .max_h(px((max_body_h - 38.).clamp(110., 220.)))
                .into_any_element()
            } else {
                col()
                    .w_full()
                    .gap_1p5()
                    .px_1()
                    .py_1()
                    .children([0.62_f32, 0.48, 0.72, 0.42].into_iter().map(|ratio| {
                        row()
                            .w_full()
                            .h(px(30.))
                            .px_2()
                            .items_center()
                            .child(
                                Skeleton::new()
                                    .w(relative(ratio))
                                    .h(px(12.))
                                    .rounded_md(),
                            )
                    }))
                    .into_any_element()
            };

            col()
                .w_full()
                .p_2()
                .gap_1p5()
                .child(
                    row()
                        .w_full()
                        .px_2()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .child(Spinner::new().xsmall().color(cx.theme().ring))
                        .child(hint(loading_text, cx).text_xs()),
                )
                .child(preview)
        } else if let Some((chat, models)) = chat.zip(models).filter(|(_, m)| !m.choices.is_empty())
        {
            let generation = chat.generation;
            let model_id = models.id.clone();
            let current = models.current.clone();
            let rows = models.choices.iter().enumerate().map(|(idx, choice)| {
                let selected = choice.value == current;
                let value = choice.value.clone();
                let name = choice.name.clone();
                let weak_click = weak.clone();
                let pop_click = popover.clone();
                let slug_click = slug_owned.clone();
                let model_id_click = model_id.clone();
                div()
                    .id(("model-popover-choice", idx))
                    .role(Role::MenuItem)
                    .aria_label(name.clone())
                    .w_full()
                    .min_h(px(32.))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .when(selected, |d| {
                        d.bg(cx.theme().ring.opacity(0.11))
                            .text_color(cx.theme().foreground)
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!selected, |d| d.text_color(cx.theme().foreground))
                    .when(can_select_model, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(surfaces.tint))
                            .on_click(move |_, w, cx| {
                                let _ = pop_click.update(cx, |st, cx| st.dismiss(w, cx));
                                if !selected {
                                    let action = ChatAction::SetConfig(
                                        slug_click.clone(),
                                        generation,
                                        model_id_click.clone(),
                                        value.clone(),
                                    );
                                    let _ = weak_click.update(cx, |s, cx| {
                                        s.click(Click::Chat(action.clone()), w, cx);
                                    });
                                }
                            })
                    })
                    .when(!can_select_model, |d| d.opacity(0.55))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(name))
                    .when(selected, |d| {
                        d.child(
                            Icon::new(gpui::assets::IconName::Check)
                                .xsmall()
                                .text_color(cx.theme().ring)
                                .flex_shrink_0(),
                        )
                    })
            });
            col()
                .w_full()
                .p_2()
                .gap_1()
                .when(is_switching_model, |c| {
                    c.child(
                        row()
                            .w_full()
                            .px_2()
                            .py_1()
                            .gap_2()
                            .items_center()
                            .child(Spinner::new().xsmall().color(cx.theme().ring))
                            .child(hint("正在切换模型…", cx).text_xs()),
                    )
                })
                .child(
                    scroll_edges::VerticalScroll::new(
                        col()
                            .id("model-popover-choices")
                            .w_full()
                            .gap_0p5()
                            .children(rows),
                    )
                    .max_h(px(max_body_h)),
                )
        } else if let Some(error) = chat.and_then(|c| c.error.as_ref()) {
            let auth_err = is_auth_error(error);
            let weak_retry = weak.clone();
            let slug_retry = slug_owned.clone();
            let weak_settings = weak.clone();
            let pop_settings = popover.clone();
            col()
                .w_full()
                .p_3()
                .gap_2p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(surfaces.negative)
                        .child(error.clone()),
                )
                .child(
                    row()
                        .gap_2()
                        .items_center()
                        .when(provider_available && self.view.work_dir.is_some(), |r| {
                            r.child(
                                Button::new("model-popover-retry")
                                    .small()
                                    .ghost()
                                    .icon(gpui::assets::IconName::RotateCcw)
                                    .label("重试连接")
                                    .on_click(move |_, w, cx| {
                                        let _ = weak_retry.update(cx, |s, cx| {
                                            s.click(
                                                Click::Chat(ChatAction::Open(slug_retry.clone())),
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                        })
                        .when(auth_err, |r| {
                            r.child(
                                Button::new("model-popover-open-providers")
                                    .small()
                                    .primary()
                                    .label("前往登录")
                                    .on_click(move |_, w, cx| {
                                        let _ = pop_settings.update(cx, |st, cx| st.dismiss(w, cx));
                                        let _ = weak_settings.update(cx, |s, cx| {
                                            s.open_providers_settings(w, cx);
                                        });
                                    }),
                            )
                        }),
                )
        } else if *phase == Phase::Offline {
            let weak_open = weak.clone();
            let slug_open = slug_owned.clone();
            col()
                .w_full()
                .p_3()
                .gap_2()
                .child(
                    hint(
                        format!("{} 尚未连接，连接后即可选择模型。", display_agent.name()),
                        cx,
                    )
                    .text_xs(),
                )
                .when(provider_available && self.view.work_dir.is_some(), |c| {
                    c.child(
                        row().child(
                            Button::new("model-popover-connect")
                                .small()
                                .primary()
                                .label("立即连接")
                                .on_click(move |_, w, cx| {
                                    let _ = weak_open.update(cx, |s, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Open(slug_open.clone())),
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                    )
                })
        } else {
            col().w_full().p_3().child(
                hint("当前供应商暂无可切换模型，将使用运行时默认模型。", cx).text_xs(),
            )
        };

        col()
            .debug_selector(|| "model-popover-content".into())
            .w_full()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(header)
            .child(body)
    }

    fn thought_selector(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        enabled: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let chat = chat?;
        let thoughts = chat.thoughts.as_ref().filter(|t| !t.choices.is_empty())?;
        let name = thoughts
            .choices
            .iter()
            .find(|c| c.value == thoughts.current)
            .map_or(thoughts.current.0.as_ref(), |c| c.name.as_str());
        let button = Button::new(SharedString::from(format!("chat-thought-{}", task.slug)))
            .small()
            .ghost()
            .icon(gpui::assets::IconName::Brain)
            .label(name.to_owned())
            .accessibility_label(format!("选择思考程度 · {name}"))
            .tooltip(format!("思考程度 · {name}"))
            .dropdown_caret(true);
        if !enabled {
            return Some(button.disabled(true).into_any_element());
        }
        let thoughts = thoughts.clone();
        let slug = task.slug.clone();
        let generation = chat.generation;
        let workspace = cx.weak_entity();
        Some(
            button
                .dropdown_menu_with_anchor(
                    if compact {
                        Anchor::BottomRight
                    } else {
                        Anchor::BottomLeft
                    },
                    move |mut menu, _, _| {
                        menu = menu.scrollable(true).max_h(px(220.));
                        for choice in &thoughts.choices {
                            let action = ChatAction::SetConfig(
                                slug.clone(),
                                generation,
                                thoughts.id.clone(),
                                choice.value.clone(),
                            );
                            let workspace = workspace.clone();
                            menu = menu.item(
                                PopupMenuItem::new(choice.name.clone())
                                    .checked(choice.value == thoughts.current)
                                    .on_click(move |_, w, cx| {
                                        let _ = workspace.update(cx, |s, cx| {
                                            s.click(Click::Chat(action.clone()), w, cx)
                                        });
                                    }),
                            );
                        }
                        menu
                    },
                )
                .into_any_element(),
        )
    }

    fn speed_selector(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        enabled: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let chat = chat?;
        let speeds = chat.speeds.as_ref().filter(|s| s.choices.len() > 1)?;
        let name = speeds
            .choices
            .iter()
            .find(|c| c.value == speeds.current)
            .map_or(speeds.current.0.as_ref(), |c| c.name.as_str());
        let fast_on = speeds.current.0.as_ref() != "default";
        let button = Button::new(SharedString::from(format!("chat-speed-{}", task.slug)))
            .small()
            .ghost()
            .selected(fast_on)
            .icon(gpui::assets::IconName::Zap)
            .child(name.to_owned())
            .accessibility_label(format!("选择速度模式 · {name}"))
            .tooltip(format!("速度模式 · {name}"))
            .dropdown_caret(true);
        if !enabled {
            return Some(button.disabled(true).into_any_element());
        }
        let speeds = speeds.clone();
        let slug = task.slug.clone();
        let generation = chat.generation;
        let workspace = cx.weak_entity();
        Some(
            button
                .dropdown_menu_with_anchor(
                    if compact {
                        Anchor::BottomRight
                    } else {
                        Anchor::BottomLeft
                    },
                    move |mut menu, _, _| {
                        menu = menu.scrollable(true).max_h(px(220.));
                        for choice in &speeds.choices {
                            let action = ChatAction::SetConfig(
                                slug.clone(),
                                generation,
                                speeds.id.clone(),
                                choice.value.clone(),
                            );
                            let workspace = workspace.clone();
                            menu = menu.item(
                                PopupMenuItem::new(choice.name.clone())
                                    .checked(choice.value == speeds.current)
                                    .on_click(move |_, w, cx| {
                                        let _ = workspace.update(cx, |s, cx| {
                                            s.click(Click::Chat(action.clone()), w, cx)
                                        });
                                    }),
                            );
                        }
                        menu
                    },
                )
                .into_any_element(),
        )
    }

    fn mode_selector(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        enabled: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let chat = chat?;
        let modes = chat.modes.as_ref().filter(|m| !m.choices.is_empty())?;
        let current = modes
            .choices
            .iter()
            .find(|choice| choice.value == modes.current);
        let warning = Surfaces::new(cx).warning;
        let (name, icon) = mode_presentation(
            modes.current.0.as_ref(),
            current.map(|c| c.name.as_str()),
            warning,
        );
        let tooltip = current
            .and_then(|c| c.description.as_deref())
            .unwrap_or("选择当前会话的权限模式");
        let button = Button::new(SharedString::from(format!("chat-mode-{}", task.slug)))
            .small()
            .ghost()
            .icon(icon)
            .child(div().max_w(px(104.)).truncate().child(name.to_owned()))
            .accessibility_label(format!("权限模式 · {name}"))
            .tooltip(tooltip.to_owned())
            .dropdown_caret(true);
        if !enabled {
            return Some(button.disabled(true).into_any_element());
        }
        let modes = modes.clone();
        let slug = task.slug.clone();
        let generation = chat.generation;
        let workspace = cx.weak_entity();
        Some(
            button
                .dropdown_menu_with_anchor(
                    if compact {
                        Anchor::BottomRight
                    } else {
                        Anchor::BottomLeft
                    },
                    move |mut menu, _, _| {
                    menu = menu
                        .check_side(Side::Right)
                        .scrollable(true)
                        .max_h(px(260.));
                    for choice in &modes.choices {
                        let (name, icon) =
                            mode_presentation(choice.value.0.as_ref(), Some(&choice.name), warning);
                        let action = ChatAction::SetConfig(
                            slug.clone(),
                            generation,
                            modes.id.clone(),
                            choice.value.clone(),
                        );
                        let workspace = workspace.clone();
                        menu = menu.item(
                            PopupMenuItem::new(name.to_owned())
                                .icon(icon)
                                .checked(choice.value == modes.current)
                                .on_click(move |_, w, cx| {
                                    let _ = workspace.update(cx, |s, cx| {
                                        s.click(Click::Chat(action.clone()), w, cx)
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    fn permission(
        &self,
        index: usize,
        permission: &Permission,
        chat: &Chat,
        task: &Conversation,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let p = &permission.request;
        let fields = &p.tool_call.fields;
        let known = chat.tools.get(&p.tool_call.tool_call_id);
        let title = fields
            .title
            .as_deref()
            .or_else(|| known.map(|t| t.title.as_str()))
            .filter(|title| !title.is_empty())
            .unwrap_or("运行时请求执行工具");
        let operation = fields
            .kind
            .map(tool_kind)
            .or_else(|| known.map(|t| tool_kind(t.kind)));
        let mut paths = fields
            .locations
            .as_ref()
            .map(|locations| file_locations(locations))
            .or_else(|| known.map(Tool::paths))
            .unwrap_or_default();
        if let Some(content) = &fields.content {
            append_diff_paths(&mut paths, content);
        }
        let mut details = fields
            .raw_input
            .as_ref()
            .map(|value| scope(Some(value)))
            .or_else(|| known.map(|t| scope(t.input.as_ref())))
            .unwrap_or_default();
        details.retain(|detail| {
            !paths
                .iter()
                .any(|path| detail.strip_prefix("路径　") == Some(path))
        });
        if !paths.is_empty() {
            details.push(format!("文件位置　{}", paths.join(" · ")));
        }
        let choices = p.options.iter().enumerate().map(|(i, option)| {
            let caption = match option.kind {
                _ if p
                    .options
                    .iter()
                    .enumerate()
                    .any(|(other, choice)| other != i && choice.kind == option.kind) =>
                {
                    option.name.as_str()
                }
                PermissionOptionKind::AllowOnce => "允许一次",
                PermissionOptionKind::AllowAlways if task.agent == Agent::CodexChat => {
                    "本会话持续允许"
                }
                PermissionOptionKind::AllowAlways => "持续允许",
                PermissionOptionKind::RejectOnce => "拒绝一次",
                PermissionOptionKind::RejectAlways => "持续拒绝",
                _ => option.name.as_str(),
            };
            self.button(
                (
                    SharedString::from(format!("acp-choice-{}", permission.token)),
                    i,
                ),
                caption.to_owned(),
                Click::Chat(ChatAction::Decide(
                    task.slug.clone(),
                    chat.generation,
                    permission.token,
                    option.option_id.clone(),
                )),
                self.is_processing(),
                cx,
            )
        });
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let dark = cx.theme().is_dark();
        let base_border = composer_glass_border(&surfaces, cx.theme().ring, 0., dark);
        let card = composer_panel(&surfaces, cx)
            .min_h_0()
            .max_h(px(APPROVAL_MAX_HEIGHT))
            .child(
                scroll_edges::VerticalScroll::new(
                    col()
                        .min_h_0()
                        .gap_1()
                        .overflow_x_hidden()
                        .id(SharedString::from(format!(
                            "approval-details-{}",
                            permission.token
                        )))
                        .child(
                            panel_header(gpui::assets::IconName::ShieldAlert, surfaces.warning)
                                .child(
                                    label(("acp-approval", index), format!("请求审批 · {title}"))
                                        .flex_1()
                                        .min_w_0(),
                                ),
                        )
                        .when_some(operation, |d, operation| {
                            d.child(hint(format!("操作类型　{operation}"), cx).px_1p5())
                        })
                        .child(
                            label(
                                ("acp-approval-root", index),
                                format!(
                                    "工作区目录　{}",
                                    self.view.work_dir.as_deref().map_or(String::new(), |dir| {
                                        dunce::simplified(dir).display().to_string()
                                    })
                                ),
                            )
                            .px_1p5()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            label(
                                ("acp-approval-scope", index),
                                if details.is_empty() {
                                    "运行时未提供具体文件或命令范围".into()
                                } else {
                                    details.join("\n")
                                },
                            )
                            .px_1p5()
                            .text_sm(),
                        ),
                )
                .scrollbar(),
            )
            .child(panel_footer().flex_wrap().justify_end().children(choices));

        effects::rise_in(
            div().w_full().min_h_0().child(effects::attention_card(
                card,
                SharedString::from(format!("approval-glow-{}", permission.token)),
                base_border,
                surfaces.warning,
                Surfaces::pane_shadow(cx),
                dark,
            )),
            SharedString::from(format!("approval-enter-{}", permission.token)),
        )
    }
}

fn mode_presentation<'a>(id: &str, name: Option<&'a str>, warning: Hsla) -> (&'a str, Icon) {
    use gpui::assets::IconName;
    let (label, icon) = match id {
        "default" | "ask" => ("请求批准", IconName::Hand),
        "accept-edits" | "workspace" => ("接受编辑", IconName::FilePen),
        "auto" => ("自动审批", IconName::ShieldCheck),
        "auto-review" => ("替我批准", IconName::ShieldCheck),
        "plan" => ("计划模式", IconName::ClipboardList),
        "full-access" => ("完全访问", IconName::ShieldAlert),
        _ => (name.unwrap_or("当前配置"), IconName::Shield),
    };
    (
        label,
        Icon::new(icon).when(id == "full-access", |icon| icon.text_color(warning)),
    )
}

fn user_message_column(column: Div) -> Div {
    column.self_end().max_w(relative(0.88))
}

fn user_message_bubble(surfaces: &Surfaces) -> Div {
    col()
        .min_w_0()
        .gap_1p5()
        .self_end()
        .max_w_full()
        .px_4()
        .py_2p5()
        .rounded_t(px(16.))
        .rounded_bl(px(16.))
        .rounded_br(px(5.))
        .border_1()
        .border_color(surfaces.accent_edge)
        .bg(surfaces.bubble)
}

pub(super) const CHAT_COLUMN_MAX_WIDTH: f32 = 820.;

pub(super) fn chat_column() -> Div {
    chat_column_for(ChatSurface::Main)
}

pub(super) fn chat_column_for(_surface: ChatSurface) -> Div {
    col()
        .w_full()
        .min_w_0()
        .max_w(px(CHAT_COLUMN_MAX_WIDTH))
        .mx_auto()
        .px_5()
}

pub(super) fn composer_surface_bg(surfaces: &Surfaces, dark: bool) -> Hsla {
    // Note: GPUI's `Hsla::blend` preserves the receiver's alpha rather than
    // combining alphas, so set the final high opacity explicitly to match the
    // two-layer composer stack (~95%+) and prevent sharp transcript text from
    // ghosting through floating popups and panels.
    let blended = surfaces.content.blend(surfaces.composer);
    Hsla {
        a: if dark { 0.95 } else { 0.97 },
        ..blended
    }
}

pub(super) fn composer_glass_border(
    surfaces: &Surfaces,
    ring: Hsla,
    focus: f32,
    dark: bool,
) -> Hsla {
    let base: Hsla = if dark {
        rgba(0xdce4ff24).into()
    } else {
        rgba(0x2836561c).into()
    };
    base.blend(surfaces.accent_edge.opacity(0.35))
        .blend(ring.opacity(if dark { 0.36 } else { 0.32 } * focus.clamp(0., 1.)))
}

fn composer_panel(surfaces: &Surfaces, cx: &App) -> Div {
    let dark = cx.theme().is_dark();
    let ring = cx.theme().ring;
    let radius = px(16.);
    col()
        .relative()
        .w_full()
        .min_w_0()
        .rounded(radius)
        .border_1()
        .border_color(composer_glass_border(surfaces, ring, 0., dark))
        .bg(composer_surface_bg(surfaces, dark))
        .shadow(effects::composer_glass_shadows(
            Surfaces::pane_shadow(cx),
            0.,
            dark,
        ))
        .p_2()
        .gap_1()
        .child(effects::glass_rim(ring, radius, 0., dark))
}

fn panel_header(icon: gpui::assets::IconName, color: Hsla) -> Div {
    row()
        .w_full()
        .min_w_0()
        .min_h(px(26.))
        .flex_shrink_0()
        .pl_1p5()
        .pr_1()
        .gap_2()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .child(
            Icon::new(icon)
                .with_size(px(16.))
                .text_color(color)
                .flex_shrink_0(),
        )
}

fn task_model_status(
    line: Div,
    model: Option<&str>,
    status: &'static str,
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    let color = match status {
        "已完成" | "已完成 · 未读" => surfaces.positive,
        "失败" | "有错误" | "未找到" | "已中断" => surfaces.negative,
        "待审批" | "待回答" | "已取消" => surfaces.warning,
        "已归档" | "已移除" => surfaces.sub,
        _ => cx.theme().ring,
    };
    line.when_some(model, |line, model| {
        line.child(
            div()
                .min_w_0()
                .max_w(relative(0.45))
                .text_xs()
                .text_color(surfaces.sub)
                .truncate()
                .child(model.to_owned()),
        )
    })
    .child(
        div()
            .flex_shrink_0()
            .text_xs()
            .text_color(color)
            .child(status),
    )
}

fn panel_footer() -> Div {
    row().px_1().pt_1p5().pb_1().gap_2().flex_shrink_0()
}

fn transcript_viewport(
    transcript: Stateful<Div>,
    chat: Option<&Chat>,
    task: &Conversation,
    surface: ChatSurface,
    surfaces: &Surfaces,
    cx: &mut Context<Workspace>,
) -> Div {
    let has_messages = chat.is_some_and(|chat| !chat.entries.is_empty());
    let dark = cx.theme().is_dark();
    let veil_bottom = Hsla {
        a: if dark { 0.52 } else { 0.58 },
        ..surfaces.content
    };
    let veil_clear = veil_bottom.opacity(0.);
    let slug = task.slug.clone();
    col()
        .relative()
        .size_full()
        .min_h_0()
        .overflow_hidden()
        .child(effects::fade_in(
            transcript,
            SharedString::from(format!("{}-{}", surface.id("chat-enter"), task.slug)),
            Duration::from_millis(220),
        ))
        .when(has_messages, |d| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(24.))
                    .rounded_b(PANE_RADIUS - px(1.))
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(veil_clear, 0.),
                        linear_color_stop(veil_bottom, 1.),
                    )),
            )
        })
        .on_children_prepainted(cx.processor(move |s, _, w, cx| {
            // Resizing or collapsing a message can also bring the bottom into view.
            if let Some(chat) = s.chats.tasks.get_mut(&slug)
                && chat.reading != ReadingState::Following
                && chat.transcript.list.is_following_tail()
            {
                chat.reading = ReadingState::Following;
                cx.defer_in(w, |_, _, cx| cx.notify());
            }
        }))
}

#[allow(clippy::too_many_arguments)]
fn scroll_to_bottom_overlay(
    chat: Option<&Chat>,
    task: &Conversation,
    surface: ChatSurface,
    dock_h: f32,
    popup_open: bool,
    surfaces: &Surfaces,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Div> {
    let has_messages = chat.is_some_and(|chat| !chat.entries.is_empty());
    let show = has_messages
        && !popup_open
        && chat.is_some_and(|chat| chat.reading != ReadingState::Following);
    let visibility = transition(
        ("chat-scroll-to-bottom", task.slug.clone()),
        if show { 1.0_f32 } else { 0.0 },
        Transition::new(Duration::from_millis(180)),
        window,
        cx,
    );
    if !show && visibility <= 0.001 {
        return None;
    }
    let unread = chat.is_some_and(|chat| chat.reading == ReadingState::UnreadReply);
    let dark = cx.theme().is_dark();
    let ring = cx.theme().ring;
    let glass_bg = if dark {
        Hsla::from(rgba(0x1b203ae8)).blend(ring.opacity(if unread { 0.14 } else { 0.05 }))
    } else {
        Hsla::from(rgba(0xffffffea)).blend(ring.opacity(if unread { 0.08 } else { 0.02 }))
    };
    let glass_hover = glass_bg.blend(ring.opacity(if dark { 0.16 } else { 0.10 }));
    let glass_active = glass_bg.blend(ring.opacity(if dark { 0.24 } else { 0.16 }));
    let glass_border: Hsla = if unread {
        ring.opacity(if dark { 0.42 } else { 0.34 })
    } else if dark {
        rgba(0xdce4ff28).into()
    } else {
        rgba(0x2836561a).into()
    };
    let glass_shadows = vec![
        BoxShadow {
            color: rgba(if dark { 0x05081644 } else { 0x15244914 }).into(),
            offset: point(px(0.), px(4.)),
            blur_radius: px(14.),
            spread_radius: px(0.),
            inset: false,
        },
        BoxShadow {
            color: gpui::white().opacity(if dark { 0.10 } else { 0.84 }),
            offset: point(px(0.), px(1.)),
            blur_radius: px(1.),
            spread_radius: px(0.),
            inset: true,
        },
    ];
    let action = Click::Chat(ChatAction::ScrollToBottom(task.slug.clone()));
    let pill = div()
        .id(surface.id("chat-scroll-to-bottom"))
        .role(Role::Button)
        .aria_label("回到底部")
        .occlude()
        .h(px(30.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(glass_bg)
        .border_1()
        .border_color(glass_border)
        .shadow(glass_shadows)
        .when(!unread, |d| {
            d.w(px(30.)).child(
                Icon::new(IconName::ArrowDown)
                    .with_size(px(14.))
                    .text_color(surfaces.soft),
            )
        })
        .when(unread, |d| {
            d.px_3()
                .gap_1p5()
                .child(effects::pulse_beacon(
                    surface.id("chat-unread-beacon"),
                    ring,
                    6.,
                ))
                .child(
                    label(surface.id("chat-unread"), "有新消息")
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground),
                )
                .child(
                    Icon::new(IconName::ArrowDown)
                        .with_size(px(13.))
                        .text_color(ring),
                )
        })
        .when(show, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(glass_hover))
                .active(move |s| s.bg(glass_active))
                .tooltip(|w, cx| Tooltip::new("回到底部").build(w, cx))
                .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
        });
    let pill_el: AnyElement = if unread {
        effects::compact_aura(
            div().rounded_full().child(pill),
            surface.id("chat-scroll-unread-aura"),
            ring,
            dark,
        )
        .into_any_element()
    } else {
        pill.into_any_element()
    };
    Some(
        row()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(dock_h + 10. - 6. * (1. - visibility)))
            .justify_center()
            .opacity(visibility)
            .child(pill_el),
    )
}

fn label(id: impl Into<ElementId>, value: impl Into<SharedString>) -> Stateful<Div> {
    let value = value.into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(value.clone())
        .aria_label(value.clone())
        .child(value)
}

fn derive_title(prompt: &str) -> String {
    let first = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let cleaned = first.trim_start_matches(['#', '-', '*', '>', ' ']);
    let compact: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = compact.trim();
    if trimmed.is_empty() {
        return "新会话".into();
    }
    if trimmed.chars().count() > 24 {
        format!("{}…", trimmed.chars().take(24).collect::<String>())
    } else {
        trimmed.to_owned()
    }
}

fn is_auth_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    error.contains("需要登录")
        || error.contains("登录已过期")
        || error.contains("尚未登录")
        || error.contains("尚未完成模型认证")
        || error.contains("尚未检测到登录凭据")
        || error.contains("登录失败")
        || error.contains("未登录")
        || error.contains("未认证")
        || lower.contains("401")
        || lower.contains("unauthorized")
        || lower.contains("auth_required")
        || lower.contains("no api key")
}

fn content(block: ContentBlock) -> String {
    match block {
        ContentBlock::Text(text) => text.text,
        ContentBlock::ResourceLink(link) => {
            if !link.name.is_empty() {
                link.name
            } else {
                link.uri
            }
        }
        _ => "［非文本内容］".into(),
    }
}

fn file_locations(locations: &[ToolCallLocation]) -> Vec<String> {
    locations
        .iter()
        .map(|location| match location.line {
            Some(line) => format!("{}（第 {line} 行）", location.path.display()),
            None => location.path.display().to_string(),
        })
        .collect()
}

fn append_diff_paths(paths: &mut Vec<String>, contents: &[ToolCallContent]) {
    for content in contents {
        if let ToolCallContent::Diff(diff) = content {
            let path = diff.path.display().to_string();
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
}

fn scope(input: Option<&serde_json::Value>) -> Vec<String> {
    let Some(input) = input else {
        return Vec::new();
    };
    if let Some(text) = input.as_str() {
        return vec![text.into()];
    }
    [
        ("command", "命令"),
        ("cmd", "命令"),
        ("args", "参数"),
        ("cwd", "目录"),
        ("directory", "目录"),
        ("path", "路径"),
        ("paths", "路径"),
        ("filePath", "路径"),
        ("file_path", "路径"),
    ]
    .into_iter()
    .filter_map(|(key, label)| {
        let value = input.get(key)?;
        let text = if let Some(text) = value.as_str() {
            text.to_owned()
        } else {
            let values = value.as_array()?;
            values
                .iter()
                .map(|value| value.as_str())
                .collect::<Option<Vec<_>>>()?
                .join(" · ")
        };
        Some(format!("{label}　{text}"))
    })
    .collect()
}

fn tool_kind(kind: agent_client_protocol::v1::schema::ToolKind) -> String {
    use agent_client_protocol::v1::schema::ToolKind::*;
    match kind {
        Read => "读取",
        Edit => "编辑",
        Delete => "删除",
        Move => "移动",
        Search => "搜索",
        Execute => "执行命令",
        Think => "思考",
        Fetch => "获取",
        _ => "其他操作",
    }
    .into()
}

fn tool_status(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Pending => "待处理",
        ToolCallStatus::InProgress => "执行中",
        ToolCallStatus::Completed => "已完成",
        ToolCallStatus::Failed => "失败",
        _ => "状态未知",
    }
}

pub(super) fn segment_group(cx: &App) -> Div {
    row()
        .p(px(3.))
        .gap(px(2.))
        .rounded_full()
        .bg(cx.theme().foreground.opacity(0.06))
        .border_1()
        .border_color(cx.theme().foreground.opacity(0.08))
}

pub(super) fn segment_pill_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<Icon>,
    selected: bool,
    disabled: bool,
    aria: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(aria)
        .h(px(26.))
        .px_3()
        .rounded_full()
        .border_1()
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(rems(0.78125))
        .when(selected, |d| {
            d.bg(cx.theme().ring.opacity(0.15))
                .border_color(cx.theme().ring.opacity(0.19))
                .text_color(cx.theme().foreground)
                .font_weight(FontWeight::SEMIBOLD)
        })
        .when(!selected, |d| {
            d.border_color(transparent_black())
                .text_color(cx.theme().muted_foreground)
                .when(!disabled, |d| {
                    d.cursor_pointer()
                        .hover(|s| {
                            s.bg(cx.theme().secondary_hover)
                                .text_color(cx.theme().foreground)
                        })
                        .active(|s| s.bg(cx.theme().button_active))
                })
        })
        .when(disabled, |d| d.opacity(0.55))
        .when_some(icon, |d, icon| d.child(icon.xsmall()))
        .child(label.into())
}

impl Workspace {
    fn composer_input(&self, cx: &Context<Self>) -> Div {
        self.composer_input_for(ChatSurface::Main, cx)
    }

    fn composer_input_for(&self, surface: ChatSurface, cx: &Context<Self>) -> Div {
        let popup_active = self.chats.popup.is_open() && self.chats.popup_surface == surface;
        div()
            .key_context(if popup_active {
                "YiChatInput YiChatPopup"
            } else {
                "YiChatInput"
            })
            .on_action(cx.listener(|s, _: &PopupUp, _, cx| s.move_composer_popup(-1, cx)))
            .on_action(cx.listener(|s, _: &PopupDown, _, cx| s.move_composer_popup(1, cx)))
            .on_action(cx.listener(|s, _: &PopupConfirm, w, cx| {
                if !s.confirm_composer_popup(w, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|s, _: &PopupDismiss, _, cx| s.dismiss_composer_popup(cx)))
            .on_action(cx.listener(move |s, _: &SendChat, w, cx| {
                if s.chats.popup.is_open()
                    && s.chats.popup_surface == surface
                    && s.confirm_composer_popup(w, cx)
                {
                    return;
                }
                if surface == ChatSurface::Main && s.view.library.active_group().is_some() {
                    s.send_group_input(w, cx);
                } else {
                    s.ctrl_enter_chat_input_for(surface, w, cx);
                }
            }))
    }

    pub(super) fn dismiss_composer_popup(&mut self, cx: &mut Context<Self>) {
        if !self.chats.popup.is_open() {
            return;
        }
        let surface = self.chats.popup_surface;
        if surface == ChatSurface::Main && self.view.library.active_group().is_some() {
            self.chats.popup.close();
            cx.notify();
            return;
        }
        let (text, cursor) = {
            let input = self.chat_surface_input(surface).read(cx);
            (input.value().to_string(), input.cursor())
        };
        self.chats.popup.dismiss(&text, cursor);
        cx.notify();
    }

    fn move_composer_popup(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.chats.popup.is_open() {
            return;
        }
        let len = self.composer_popup_items(cx).len();
        if len == 0 {
            return;
        }
        let current = self.chats.popup.selected.min(len - 1);
        let next = if delta < 0 {
            if current == 0 { len - 1 } else { current - 1 }
        } else {
            (current + 1) % len
        };
        self.chats.popup.selected = next;
        self.chats
            .popup_scroll
            .scroll_to_item(next, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn confirm_composer_popup(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.chats.popup.is_open() {
            return false;
        }
        let items = self.composer_popup_items(cx);
        if items.is_empty() {
            if self
                .chats
                .popup
                .trigger
                .as_ref()
                .is_some_and(|t| t.kind == composer::TriggerKind::Mention)
            {
                self.dismiss_composer_popup(cx);
                return true;
            }
            return false;
        }
        let idx = self.chats.popup.selected.min(items.len() - 1);
        if let Some(item) = items[idx].resolve(self) {
            self.apply_popup_item(item, w, cx);
        } else {
            self.dismiss_composer_popup(cx);
        }
        true
    }

    fn sync_composer_popup_for(
        &mut self,
        surface: ChatSurface,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let accepts_input = self
            .chat_surface_task(surface)
            .and_then(|task| self.chats.tasks.get(&task.slug))
            .is_some_and(|chat| chat.phase.accepts_input());
        if !accepts_input {
            if self.chats.popup_surface == surface {
                self.chats.popup.close();
            }
            return;
        }
        let input = self.chat_surface_input(surface).clone();
        if input.update(cx, |input, cx| {
            !input.selected_range().is_empty() || input.marked_text_range(w, cx).is_some()
        }) {
            if self.chats.popup_surface == surface {
                self.chats.popup.close();
            }
            return;
        }
        if self.chats.popup_surface != surface {
            self.chats.popup.close();
            self.chats.popup_surface = surface;
        }
        let (value, cursor) = {
            let input = input.read(cx);
            (input.value(), input.cursor())
        };
        self.chats.popup.sync(&value, cursor);
        if self.chats.popup.is_open() {
            self.chats
                .popup_scroll
                .scroll_to_item(0, ScrollStrategy::Top);
        }
        match self
            .chats
            .popup
            .trigger
            .as_ref()
            .map(|trigger| trigger.kind)
        {
            Some(composer::TriggerKind::Mention) => self.sync_references(cx),
            Some(composer::TriggerKind::Context) => self.ensure_workspace_file_index(cx),
            _ => {}
        }
    }

    fn ensure_workspace_file_index(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.view.work_dir.clone() else {
            return;
        };
        if self.chats.file_index_dir.as_ref() == Some(&dir)
            || self.chats.file_index_loading.as_ref() == Some(&dir)
        {
            return;
        }
        self.chats.file_index_loading = Some(dir.clone());
        let scan_dir = dir.clone();
        cx.spawn(async move |this, cx| {
            let entries = cx
                .background_executor()
                .spawn(async move { composer::scan_workspace_files(&scan_dir) })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.chats.file_index_loading.as_ref() == Some(&dir) {
                    s.chats.file_index_loading = None;
                    s.chats.file_index_dir = Some(dir);
                    s.chats.file_index = entries;
                    s.refresh_references();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn composer_popup_items(&self, cx: &App) -> std::rc::Rc<[references::Row]> {
        let ready = |items: Vec<PopupItem>| items.into_iter().map(references::Row::Ready).collect();
        let Some(trigger) = &self.chats.popup.trigger else {
            return Default::default();
        };
        let surface = self.chats.popup_surface;
        if surface == ChatSurface::Main
            && let Some(id) = self.view.library.active_group()
            && let Some((_, group)) = self.view.library.group(id)
        {
            return ready(groups::mention_items(
                group,
                &self.groups.input.read(cx).value(),
                trigger,
            ));
        }
        if trigger.kind == composer::TriggerKind::Mention {
            if trigger.query.is_empty() {
                return references::categories();
            }
            return self
                .chats
                .popup
                .references
                .as_ref()
                .map(|c| c.matches.clone())
                .unwrap_or_default();
        }
        let Some(task) = self.chat_surface_task(surface) else {
            return Default::default();
        };
        if trigger.kind == composer::TriggerKind::Slash {
            let commands = self
                .chats
                .tasks
                .get(&task.slug)
                .map_or(&[][..], |c| c.available_commands.as_slice());
            return ready(composer::build_slash_items(
                &trigger.query,
                task.agent,
                self.view.is_git,
                commands,
            ));
        }
        let workspace = self.view.library.workspace();
        let siblings: Vec<&Conversation> = workspace
            .map(|ws| {
                ws.sessions
                    .iter()
                    .filter(|s| !s.archived && s.slug != task.slug)
                    .collect()
            })
            .unwrap_or_default();
        let bots = self.view.library.global_bots.as_slice();
        let files = if self.chats.file_index_dir == self.view.work_dir {
            self.chats.file_index.as_slice()
        } else {
            &[]
        };
        ready(composer::build_context_items(
            &trigger.query,
            self.view.is_git,
            &self.view.branch,
            &self.view.files,
            files,
            &siblings,
            bots,
        ))
    }

    fn regenerate_from_message(
        &mut self,
        slug: &str,
        generation: Uuid,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some((_, workspace, task)) = self.view.library.session_workspace(slug) else {
            return;
        };
        let workspace_id = workspace.id.clone();
        let origin_name = task.name.clone();
        let agent = task.agent;
        let bot_id = task.bot_id;
        let Some(chat) = self
            .chats
            .tasks
            .get(slug)
            .filter(|c| c.generation == generation && !c.phase.is_opening())
        else {
            return;
        };
        let Some((user_index, prompt_text, details)) = find_turn_prompt(&chat.entries, index)
        else {
            return;
        };
        let attachments = Attachments {
            images: details.map_or_else(Vec::new, |details| details.image_attachments.clone()),
            files: Vec::new(),
            contexts: Vec::new(),
        };
        let has_queue = self
            .chats
            .queues
            .as_ref()
            .ok()
            .and_then(|q| q.get(slug))
            .is_some();
        let can_inline = transcript::is_latest_turn_tail(&chat.entries, index + 1)
            && chat.phase == Phase::Idle
            && !has_queue
            && self.settings.can_use_provider(agent);
        if can_inline {
            let prompt_text = prompt_text
                .strip_prefix(REGENERATE_DISPLAY_PREFIX)
                .or_else(|| (prompt_text == REGENERATE_DISPLAY_PREFIX.trim_end()).then_some(""))
                .unwrap_or(prompt_text);
            let wire_text = format!("{REGENERATE_PROMPT_PREFIX}{prompt_text}");
            let display = format!("{REGENERATE_DISPLAY_PREFIX}{prompt_text}");
            let previews = details.map_or_else(Vec::new, |details| details.images.clone());
            if let Some(chat) = self.chats.tasks.get_mut(slug)
                && chat.start_prompt_with_display(
                    wire_text,
                    display,
                    attachments,
                    previews,
                    None,
                    None,
                )
            {
                chat.follow_reply();
                cx.notify();
            }
            return;
        }
        if !self.settings.can_use_provider(agent) {
            self.push_notice(
                notices::NoticeLevel::Error,
                format!("{} 当前不可用，请在供应商设置中检查。", agent.name()),
                cx,
            );
            return;
        }
        let prior = build_fork_context(
            &origin_name,
            Some(slug.to_owned()),
            &chat.entries[..user_index],
        );
        let wire_prompt = match &prior {
            Some(fork) => format!(
                "{}{FORK_PROMPT_DELIMITER}请基于以上上下文，针对以下请求重新生成回复（提供新的实现思路或更优方案）：\n\n{prompt_text}",
                fork.context_prompt
            ),
            None => prompt_text.to_owned(),
        };
        let new_slug = format!("fork-{}", Uuid::new_v4().simple());
        let title = build_fork_title(&origin_name, "重生成");
        if let Err(error) =
            self.chats
                .queue_first_prompt_with_attachments(&new_slug, wire_prompt, attachments)
        {
            self.push_notice(
                notices::NoticeLevel::Error,
                format!("无法创建重生成会话 · {error:#}"),
                cx,
            );
            return;
        }
        if let Some(fork) = prior {
            self.chats
                .tasks
                .entry(new_slug.clone())
                .or_default()
                .fork_context = Some(fork);
        }
        self.run(
            Command::ForkSession(workspace_id, new_slug.clone(), title, agent, bot_id),
            cx,
        );
        if self.pending_command.is_none() {
            self.discard_first_prompt(&new_slug, cx);
        }
    }

    fn fork_from_message(
        &mut self,
        slug: &str,
        generation: Uuid,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some((_, workspace, task)) = self.view.library.session_workspace(slug) else {
            return;
        };
        let workspace_id = workspace.id.clone();
        let origin_name = task.name.clone();
        let agent = task.agent;
        let bot_id = task.bot_id;
        if !self.settings.can_use_provider(agent) {
            self.push_notice(
                notices::NoticeLevel::Error,
                format!("{} 当前不可用，请在供应商设置中检查。", agent.name()),
                cx,
            );
            return;
        }
        let Some(chat) = self
            .chats
            .tasks
            .get(slug)
            .filter(|c| c.generation == generation && !c.phase.is_opening())
        else {
            return;
        };
        let Some(entry) = chat.entries.get(index) else {
            return;
        };
        let (context_slice, prefill_draft) = match entry {
            Entry::Message(RoleInChat::User, _, text, _) => (&chat.entries[..index], text.clone()),
            Entry::Message(RoleInChat::Agent, ..) | Entry::Thought { .. } | Entry::Tools { .. } => {
                (&chat.entries[..=index], String::new())
            }
            _ => return,
        };
        let fork_seed = build_fork_context(&origin_name, Some(slug.to_owned()), context_slice);
        let new_slug = format!("fork-{}", Uuid::new_v4().simple());
        let title = build_fork_title(&origin_name, "分叉");
        {
            let forked = self.chats.tasks.entry(new_slug.clone()).or_default();
            forked.pending_fork = fork_seed;
            if !prefill_draft.trim().is_empty() {
                forked.draft = prefill_draft.clone();
                if self.ui_state.set_draft(&new_slug, &prefill_draft) {
                    self.save_ui_state_now();
                }
            }
        }
        self.run(
            Command::ForkSession(workspace_id, new_slug, title, agent, bot_id),
            cx,
        );
    }

    fn apply_popup_item(&mut self, item: PopupItem, w: &mut Window, cx: &mut Context<Self>) {
        let Some(trigger) = self.chats.popup.trigger.clone() else {
            return;
        };
        let surface = self.chats.popup_surface;
        let input_entity = self.chat_surface_input(surface).clone();
        if !matches!(item.action, PopupAction::Insert(_))
            || trigger.kind != composer::TriggerKind::Mention
        {
            self.chats.popup.close();
        }
        if !matches!(item.action, PopupAction::GroupMention(_)) {
            let input = input_entity.read(cx);
            if composer::detect_trigger(&input.value(), input.cursor()).as_ref() != Some(&trigger) {
                return;
            }
        }
        match item.action {
            PopupAction::GroupMention(name) => self.apply_group_mention(trigger, &name, w, cx),
            PopupAction::Reference(text) => {
                let result = input_entity.update(cx, |input, cx| {
                    input.focus(w, cx);
                    input.replace_range_with_token(trigger.range, references::token(&text), w, cx)
                });
                if let Err(error) = result {
                    self.push_notice(
                        notices::NoticeLevel::Error,
                        format!("插入引用失败：{error}"),
                        cx,
                    );
                }
            }
            PopupAction::Insert(replacement) => {
                input_entity.update(cx, |input, cx| {
                    input.focus(w, cx);
                    input.set_selected_range(trigger.range, cx);
                    input.replace_text_in_range(None, &replacement, w, cx);
                });
            }
            PopupAction::Local(cmd) => {
                input_entity.update(cx, |input, cx| {
                    input.set_selected_range(trigger.range, cx);
                    input.replace_text_in_range(None, "", w, cx);
                });
                match cmd {
                    LocalCommand::NewSession => {
                        if let Some((p, ws)) = self
                            .view
                            .library
                            .selected
                            .zip(self.view.library.project().and_then(|p| p.selected))
                        {
                            self.click(Click::NewSession(p, ws), w, cx);
                        }
                    }
                    LocalCommand::ClearInput => {
                        input_entity.update(cx, |input, cx| input.set_value("", w, cx));
                        if let Some(slug) = self.chat_surface_task(surface).map(|t| t.slug.clone())
                            && let Some(chat) = self.chats.tasks.get_mut(&slug)
                        {
                            chat.draft_attachments.clear();
                            chat.attachment_import = None;
                            chat.attachment_error = None;
                        }
                    }
                    LocalCommand::OpenFiles => {
                        self.click(Click::SideTab(SideTab::Files), w, cx);
                    }
                    LocalCommand::OpenTerminal => {
                        self.click(Click::SideTab(SideTab::Terminal), w, cx);
                    }
                    LocalCommand::OpenReview => {
                        if self.view.is_git {
                            self.click(Click::SideTab(SideTab::Review), w, cx);
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    fn render_composer_popup(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        self.render_composer_popup_for(ChatSurface::Main, cx)
    }

    fn render_composer_popup_for(
        &self,
        surface: ChatSurface,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        if self.chats.popup_surface != surface {
            return None;
        }
        let trigger = self.chats.popup.trigger.as_ref()?;
        let in_group = surface == ChatSurface::Main && self.view.library.active_group().is_some();
        let title = if in_group {
            "群聊成员"
        } else {
            trigger.kind.title()
        };
        let items = self.composer_popup_items(cx);
        let selected = if items.is_empty() {
            0
        } else {
            self.chats.popup.selected.min(items.len() - 1)
        };
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let icon = match trigger.kind {
            composer::TriggerKind::Mention => gpui::assets::IconName::AtSign,
            composer::TriggerKind::Context => gpui::assets::IconName::Hash,
            composer::TriggerKind::Slash => gpui::assets::IconName::Terminal,
        };
        let loading = !in_group
            && (self.chats.file_index_loading.is_some()
                || self
                    .chats
                    .popup
                    .references
                    .as_ref()
                    .is_some_and(|catalog| catalog.loading())
                || self.settings.codex_models_probing);
        Some(
            composer_panel(&surfaces, cx)
                .id(surface.id("composer-trigger-popup"))
                .role(Role::List)
                .aria_label(title)
                .flex_shrink_0()
                .child(
                    panel_header(icon, cx.theme().ring)
                        .child(
                            label(
                                surface.id("composer-trigger-title"),
                                title.trim_start_matches(['@', '#', '/']).trim_start(),
                            )
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                        )
                        .when(!surface.is_compact(), |d| {
                            d.child(
                                hint("↑↓ 选择 · Enter/Tab 确认 · Esc 关闭", cx)
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::NORMAL),
                            )
                        }),
                )
                .child(if items.is_empty() {
                    div()
                        .px_2()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(if loading {
                            "正在搜索工作台…"
                        } else {
                            "没有匹配项"
                        })
                        .into_any_element()
                } else {
                    let height = (items.len() * 32).min(230) as f32;
                    uniform_list(
                        surface.id("composer-trigger-list"),
                        items.len(),
                        cx.processor(move |ws, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|index| {
                                    let Some(item) = items[index].resolve(ws) else {
                                        return row()
                                            .id(("composer-trigger-item", index))
                                            .h(px(32.))
                                            .px_2()
                                            .child(hint("消息已失效", cx));
                                    };
                                    let active = index == selected;
                                    let click_item = item.clone();
                                    let item_tip = if item.detail.trim().is_empty() {
                                        item.label.clone()
                                    } else {
                                        format!("{} · {}", item.label, item.detail)
                                    };
                                    row()
                                        .id(("composer-trigger-item", index))
                                        .w_full()
                                        .min_w_0()
                                        .role(Role::Button)
                                        .aria_label(item.label.clone())
                                        .tooltip(move |w, cx| {
                                            Tooltip::new(item_tip.clone()).build(w, cx)
                                        })
                                        .h(px(32.))
                                        .px_1p5()
                                        .gap_2()
                                        .rounded(px(8.))
                                        .cursor_pointer()
                                        .bg(if active {
                                            surfaces.tint
                                        } else {
                                            gpui::transparent_black()
                                        })
                                        .when(!active, |d| d.hover(|s| s.bg(surfaces.over)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |s, _, w, cx| {
                                                s.apply_popup_item(click_item.clone(), w, cx);
                                                cx.stop_propagation();
                                            }),
                                        )
                                        .child(Icon::new(item.icon).with_size(px(16.)).text_color(
                                            if active {
                                                cx.theme().ring
                                            } else {
                                                cx.theme().muted_foreground
                                            },
                                        ))
                                        .child(
                                            div()
                                                .max_w(relative(0.55))
                                                .text_sm()
                                                .font_weight(if active {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(cx.theme().foreground)
                                                .truncate()
                                                .child(item.label),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .truncate()
                                                .child(item.detail),
                                        )
                                        .when_some(item.badge, |d, badge| {
                                            d.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded_sm()
                                                    .bg(cx.theme().foreground.opacity(0.07))
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(badge),
                                            )
                                        })
                                })
                                .collect()
                        }),
                    )
                    .track_scroll(&self.chats.popup_scroll)
                    .h(px(height))
                    .w_full()
                    .into_any_element()
                }),
        )
    }
}

const MAX_FORK_CONTEXT_CHARS: usize = 16_000;
const MAX_FORK_MESSAGE_CHARS: usize = 3_000;
const FORK_CONTEXT_HEADER: &str = "[会话分叉上下文]\n";
const FORK_PROMPT_DELIMITER: &str = "\n\n[分叉后的新消息]\n";

fn resolve_fork_origin_slug(
    library: &Library,
    current_slug: &str,
    origin_name: &str,
) -> Option<String> {
    if let Some((_, workspace, _)) = library.session_workspace(current_slug)
        && let Some(found) = workspace
            .sessions
            .iter()
            .find(|s| s.slug != current_slug && s.name == origin_name)
    {
        return Some(found.slug.clone());
    }
    library
        .sessions()
        .find(|s| s.slug != current_slug && s.name == origin_name)
        .map(|s| s.slug.clone())
}

fn find_turn_prompt(
    entries: &[Entry],
    index: usize,
) -> Option<(usize, &str, Option<&MessageDetails>)> {
    entries
        .get(..=index)?
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, entry)| {
            let Entry::Message(RoleInChat::User, _, text, details) = entry else {
                return None;
            };
            Some((i, text.trim(), details.as_ref()))
        })
        .filter(|(_, text, details)| {
            !text.is_empty() || details.is_some_and(|details| !details.image_attachments.is_empty())
        })
}

fn build_fork_context(
    origin_name: &str,
    origin_slug: Option<String>,
    entries: &[Entry],
) -> Option<ForkSeed> {
    let mut turns: Vec<ForkTurn> = Vec::new();
    for entry in entries {
        if let Entry::Message(role, _, text, _) = entry
            && matches!(role, RoleInChat::User | RoleInChat::Agent)
        {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let speaker = if *role == RoleInChat::User {
                "用户"
            } else {
                "助手"
            };
            let snippet = truncate_chars(trimmed, MAX_FORK_MESSAGE_CHARS);
            turns.push(ForkTurn {
                speaker: speaker.to_owned(),
                body: snippet,
            });
        }
    }
    if turns.is_empty() {
        return None;
    }
    let total = turns.len();
    // Keep the most recent turns within MAX_FORK_CONTEXT_CHARS.
    let mut kept_turns = Vec::new();
    let mut kept_blocks = Vec::new();
    let mut used = 0usize;
    for turn in turns.into_iter().rev() {
        let block = format!("[{}]\n{}", turn.speaker, turn.body);
        let len = block.chars().count() + 2;
        if !kept_blocks.is_empty() && used + len > MAX_FORK_CONTEXT_CHARS {
            break;
        }
        used += len;
        kept_blocks.push(block);
        kept_turns.push(turn);
    }
    kept_blocks.reverse();
    kept_turns.reverse();
    let omitted = total.saturating_sub(kept_turns.len());
    let mut out = format!(
        "{FORK_CONTEXT_HEADER}以下为从原会话「{origin_name}」分叉前的历史对话（共 {total} 条消息"
    );
    if omitted > 0 {
        out.push_str(&format!("，已省略最早 {omitted} 条"));
    }
    out.push_str("），请基于此上下文继续或探索新的实现方案：\n\n");
    out.push_str(&kept_blocks.join("\n\n"));
    Some(ForkSeed {
        origin_name: origin_name.to_owned(),
        origin_slug,
        message_count: total,
        omitted_count: omitted,
        context_prompt: out,
        turns: kept_turns,
    })
}

fn parse_fork_context_message(raw: &str) -> Option<(ForkSeed, String)> {
    let stripped = raw.strip_prefix(FORK_CONTEXT_HEADER)?;
    let (body, user_prompt) = stripped
        .split_once(FORK_PROMPT_DELIMITER)
        .or_else(|| stripped.rsplit_once("\n\n---\n\n"))?;
    let context_prompt = format!("{FORK_CONTEXT_HEADER}{body}");
    let intro = body.lines().next().unwrap_or_default();
    let origin_name = intro
        .split_once("原会话「")
        .and_then(|(_, rest)| rest.split_once('」'))
        .map(|(name, _)| name.to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "原会话".to_owned());
    let parsed_total = intro
        .split_once("共 ")
        .and_then(|(_, rest)| rest.split_once(" 条消息"))
        .and_then(|(n, _)| n.trim().parse::<usize>().ok());
    let omitted_count = intro
        .split_once("已省略最早 ")
        .and_then(|(_, rest)| rest.split_once(" 条"))
        .and_then(|(n, _)| n.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let turns_text = body.split_once("\n\n").map_or("", |(_, rest)| rest);
    let turns = parse_fork_turns(turns_text);
    let message_count = parsed_total
        .unwrap_or(turns.len() + omitted_count)
        .max(turns.len());
    Some((
        ForkSeed {
            origin_name,
            origin_slug: None,
            message_count,
            omitted_count,
            context_prompt,
            turns,
        },
        user_prompt.trim_start_matches('\n').to_owned(),
    ))
}

fn parse_fork_turns(text: &str) -> Vec<ForkTurn> {
    let mut turns = Vec::new();
    let mut current_speaker: Option<&str> = None;
    let mut current_lines: Vec<&str> = Vec::new();
    let flush = |speaker: Option<&str>, lines: &mut Vec<&str>, out: &mut Vec<ForkTurn>| {
        if let Some(speaker) = speaker {
            let body = lines.join("\n").trim().to_owned();
            if !body.is_empty() {
                out.push(ForkTurn {
                    speaker: speaker.to_owned(),
                    body,
                });
            }
        }
        lines.clear();
    };
    for line in text.lines() {
        match line.trim() {
            "[用户]" => {
                flush(current_speaker, &mut current_lines, &mut turns);
                current_speaker = Some("用户");
            }
            "[助手]" => {
                flush(current_speaker, &mut current_lines, &mut turns);
                current_speaker = Some("助手");
            }
            _ => {
                if current_speaker.is_some() {
                    current_lines.push(line);
                }
            }
        }
    }
    flush(current_speaker, &mut current_lines, &mut turns);
    turns
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max_chars).collect();
        out.push_str("\n…（已截断）");
        out
    }
}

fn build_fork_title(origin_name: &str, suffix: &str) -> String {
    let base = origin_name
        .trim()
        .trim_end_matches(" · 分叉")
        .trim_end_matches(" · 重生成")
        .trim_end_matches(" · 重试")
        .trim();
    let base = if base.is_empty() { "会话" } else { base };
    let tail = format!(" · {suffix}");
    let max_base = 80usize.saturating_sub(tail.chars().count());
    let trimmed: String = base.chars().take(max_base).collect();
    format!("{trimmed}{tail}")
}

#[cfg(test)]
mod unread_tests {
    use super::select_next_unread;
    use crate::{
        agent::Agent,
        store::{Checkout, SessionLaunch, Store},
    };
    use std::collections::HashMap;

    #[test]
    fn next_unread_prefers_earliest_in_current_workspace_then_cross_workspace() -> anyhow::Result<()>
    {
        let temp = tempfile::tempdir()?;
        let project_dir = temp.path().join("demo");
        std::fs::create_dir(&project_dir)?;
        let mut store = Store::open(temp.path().join("data"))?;
        store.add(&project_dir)?;
        let p = store.library.selected.unwrap();
        store.create_workspace(p, "界面优化".into(), Checkout::Project)?;
        let ws0 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws0,
            "s-active".into(),
            "会话间通信".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        store.create_session(
            &ws0,
            "s-later".into(),
            "图片粘贴".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;
        store.create_session(
            &ws0,
            "s-early".into(),
            "侧栏交互".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;

        store.create_workspace(p, "会话恢复".into(), Checkout::Project)?;
        let ws1 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws1,
            "r-early".into(),
            "历史回放".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;
        store.create_session(
            &ws1,
            "r-later".into(),
            "缓存校验".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;

        store.select_session("s-active")?;
        let mut timestamps = HashMap::from([
            ("r-early".to_owned(), 10u64),
            ("s-early".to_owned(), 20u64),
            ("s-later".to_owned(), 30u64),
            ("r-later".to_owned(), 40u64),
        ]);

        let next =
            select_next_unread(&store.library, |s| timestamps.get(&s.slug).copied()).unwrap();
        assert!(next.same_workspace);
        assert_eq!(next.slug, "s-early");
        assert_eq!(next.session_name, "侧栏交互");

        timestamps.remove("s-early");
        timestamps.remove("s-later");
        let cross =
            select_next_unread(&store.library, |s| timestamps.get(&s.slug).copied()).unwrap();
        assert!(!cross.same_workspace);
        assert_eq!(cross.slug, "r-early");
        assert_eq!(cross.workspace_name, "会话恢复");
        assert_eq!(cross.session_name, "历史回放");

        // Closing a project session excludes it from next-unread until reopened.
        store.close_session("r-early")?;
        let next_after_close =
            select_next_unread(&store.library, |s| timestamps.get(&s.slug).copied()).unwrap();
        assert_eq!(next_after_close.slug, "r-later");
        Ok(())
    }

    #[test]
    fn fork_helpers_find_turn_prompt_build_context_and_trim_titles() {
        use super::{
            Entry, RoleInChat, build_fork_context, build_fork_title, find_turn_prompt,
            transcript::is_latest_turn_tail,
        };
        let entries = vec![
            Entry::Message(RoleInChat::User, None, "实现缓存层".into(), None),
            Entry::Message(RoleInChat::Agent, None, "可以用 LRU 缓存。".into(), None),
            Entry::Message(RoleInChat::User, None, "改成带 TTL 的".into(), None),
            Entry::Message(
                RoleInChat::Agent,
                None,
                "已补充 TTL 过期逻辑。".into(),
                None,
            ),
        ];

        assert_eq!(
            find_turn_prompt(&entries, 1).map(|(i, text, _)| (i, text)),
            Some((0, "实现缓存层"))
        );
        assert_eq!(
            find_turn_prompt(&entries, 3).map(|(i, text, _)| (i, text)),
            Some((2, "改成带 TTL 的"))
        );
        assert!(!is_latest_turn_tail(&entries, 2));
        assert!(is_latest_turn_tail(&entries, 4));

        let fork = build_fork_context("架构讨论", Some("s-origin".into()), &entries[..=1]).unwrap();
        assert_eq!(fork.message_count, 2);
        assert_eq!(fork.turns.len(), 2);
        assert!(fork.context_prompt.contains("架构讨论"));
        assert!(fork.context_prompt.contains("实现缓存层"));
        assert!(fork.context_prompt.contains("可以用 LRU 缓存。"));
        assert!(!fork.context_prompt.contains("TTL"));

        // Round-trip both new delimiter and legacy `---` delimiter for restored history.
        let wire_new = format!(
            "{}{}换个无锁方案",
            fork.context_prompt,
            super::FORK_PROMPT_DELIMITER
        );
        let (parsed_new, clean_new) = super::parse_fork_context_message(&wire_new).unwrap();
        assert_eq!(parsed_new.origin_name, "架构讨论");
        assert_eq!(parsed_new.message_count, 2);
        assert_eq!(parsed_new.turns.len(), 2);
        assert_eq!(parsed_new.turns[0].speaker, "用户");
        assert_eq!(parsed_new.turns[0].body, "实现缓存层");
        assert_eq!(parsed_new.turns[1].speaker, "助手");
        assert_eq!(clean_new, "换个无锁方案");

        let wire_legacy = format!("{}\n\n---\n\n你好", fork.context_prompt);
        let (parsed_legacy, clean_legacy) =
            super::parse_fork_context_message(&wire_legacy).unwrap();
        assert_eq!(parsed_legacy.origin_name, "架构讨论");
        assert_eq!(parsed_legacy.turns.len(), 2);
        assert_eq!(clean_legacy, "你好");

        assert_eq!(build_fork_title("架构讨论", "分叉"), "架构讨论 · 分叉");
        assert_eq!(
            build_fork_title("架构讨论 · 分叉", "重生成"),
            "架构讨论 · 重生成"
        );
        assert!(
            build_fork_title(&"很长的标题".repeat(30), "分叉")
                .chars()
                .count()
                <= 80
        );
    }

    #[test]
    fn bot_preferences_override_global_defaults_and_scope_model_to_provider() {
        use super::*;
        use crate::store::{BotDefaults, DefaultThoughtLevel};
        let mut defaults = settings::ChatDefaults {
            default_thought_level: DefaultThoughtLevel::Low,
            default_full_access: false,
            ..Default::default()
        };
        defaults.set_default_model(Agent::CodexChat, Some("global".into()));
        let bot = Bot {
            id: Uuid::new_v4(),
            name: "秘书".into(),
            agent: Agent::CodexChat,
            prompt: "记录待办".into(),
            defaults: BotDefaults {
                model: Some("deep".into()),
                effort: DefaultThoughtLevel::High,
                fast: Some(true),
                ..Default::default()
            },
        };
        let mut chat = Chat::default();
        chat.enqueue_defaults(bot.agent, &defaults, Some(&bot), false);
        assert!(matches!(chat.pending_defaults.make_contiguous(), [
            DefaultConfigStep::Model(name),
            DefaultConfigStep::ThoughtLevel(DefaultThoughtLevel::High),
            DefaultConfigStep::Fast(true),
            DefaultConfigStep::FullAccess,
        ] if name == "deep"));
        let mut other = Chat::default();
        other.enqueue_defaults(Agent::OpenCodeChat, &defaults, Some(&bot), false);
        assert!(matches!(
            other.pending_defaults.make_contiguous(),
            [
                DefaultConfigStep::ThoughtLevel(DefaultThoughtLevel::High),
                DefaultConfigStep::FullAccess,
            ]
        ));
        let mut saved = Chat::default();
        saved.enqueue_defaults(bot.agent, &defaults, Some(&bot), true);
        assert!(
            !saved
                .pending_defaults
                .iter()
                .any(|s| matches!(s, DefaultConfigStep::FullAccess))
        );
    }

    #[test]
    fn fallback_model_shows_configured_default_and_allows_manual_switch_when_runtime_omits_models()
    {
        use super::*;
        use crate::store::BotDefaults;

        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        let bot_id = Uuid::new_v4();
        store
            .save_global_bot(Bot {
                id: bot_id,
                name: "秘书".into(),
                agent: Agent::AntigravityChat,
                prompt: "协助整理日常事务".into(),
                defaults: BotDefaults {
                    model: Some("gemini-4-neon".into()),
                    ..Default::default()
                },
            })
            .unwrap();
        let global_bot_id = Uuid::new_v4();
        store
            .save_global_bot(Bot {
                id: global_bot_id,
                name: "专利".into(),
                agent: Agent::AntigravityChat,
                prompt: "协助专利审查".into(),
                defaults: BotDefaults::default(),
            })
            .unwrap();

        let mut defaults = settings::ChatDefaults::default();
        defaults.set_default_model(Agent::AntigravityChat, Some("gemini-4-carbon".into()));

        let mut known_models = BTreeMap::new();
        known_models.insert(
            "antigravity".to_owned(),
            vec![
                state_store::CachedModelChoice {
                    value: "gemini-4-neon".into(),
                    name: "Gemini 4 Neon".into(),
                    supports_fast: Some(false),
                },
                state_store::CachedModelChoice {
                    value: "gemini-4-carbon".into(),
                    name: "Gemini 4 Carbon".into(),
                    supports_fast: Some(false),
                },
            ],
        );
        let provider_configs = HashMap::new();

        let workspace_id = store.library.scratch_workspace().unwrap().id.clone();
        store
            .run_global_bot(
                &workspace_id,
                bot_id,
                "bot-secretary".into(),
                SessionLaunch::Active,
            )
            .unwrap();
        store
            .run_global_bot(
                &workspace_id,
                global_bot_id,
                "bot-patent".into(),
                SessionLaunch::Active,
            )
            .unwrap();
        let bot_task = store
            .library
            .sessions()
            .find(|s| s.slug == "bot-secretary")
            .unwrap()
            .clone();
        let global_bot_task = store
            .library
            .sessions()
            .find(|s| s.slug == "bot-patent")
            .unwrap()
            .clone();
        let mut chat = Chat {
            phase: Phase::Idle,
            restore: Some(acp::Restore::Load),
            modes: Some(Arc::new(SelectConfig {
                id: SessionConfigId::new("mode"),
                category: SessionConfigOptionCategory::Mode,
                current: SessionConfigValueId::new("full-access"),
                choices: vec![SessionConfigSelectOption::new("full-access", "Full access")],
            })),
            ..Chat::default()
        };

        // Bot default overrides global default and resolves display name from known_models.
        let fallback = fallback_model_config_for(
            &store.library,
            &defaults,
            &known_models,
            &provider_configs,
            &bot_task,
            &chat,
        )
        .expect("fallback model config should exist");
        assert_eq!(fallback.id.0.as_ref(), "model");
        assert_eq!(fallback.current.0.as_ref(), "gemini-4-neon");
        assert_eq!(fallback.current_name(), "Gemini 4 Neon");
        assert_eq!(fallback.choices.len(), 2);

        // Bot without explicit model inherits global default model.
        let inherited = fallback_model_config_for(
            &store.library,
            &defaults,
            &known_models,
            &provider_configs,
            &global_bot_task,
            &chat,
        )
        .expect("inherited fallback model config should exist");
        assert_eq!(inherited.current.0.as_ref(), "gemini-4-carbon");
        assert_eq!(inherited.current_name(), "Gemini 4 Carbon");

        // Manual fallback selection overrides default until runtime reports live models.
        chat.fallback_model = Some(SessionConfigValueId::new("gemini-4-carbon"));
        let manual = fallback_model_config_for(
            &store.library,
            &defaults,
            &known_models,
            &provider_configs,
            &bot_task,
            &chat,
        )
        .expect("manual fallback model should exist");
        assert_eq!(manual.current.0.as_ref(), "gemini-4-carbon");

        // DefaultConfigStep::Model still produces a SetConfig call when runtime omits models.
        let step = DefaultConfigStep::Model("gemini-4-neon".into());
        assert_eq!(
            step.selection(&chat),
            Some((
                SessionConfigId::new("model"),
                SessionConfigValueId::new("gemini-4-neon"),
            ))
        );

        // Once live runtime models arrive, fallback_model is cleared and fallback is unused.
        chat.apply_config(vec![
            SessionConfigOption::select(
                "model",
                "Model",
                "gemini-4-neon",
                vec![SessionConfigSelectOption::new(
                    "gemini-4-neon",
                    "Gemini 4 Neon",
                )],
            )
            .category(SessionConfigOptionCategory::Model),
        ]);
        assert!(chat.fallback_model.is_none());
        assert!(
            fallback_model_config_for(
                &store.library,
                &defaults,
                &known_models,
                &provider_configs,
                &bot_task,
                &chat,
            )
            .is_none()
        );

        // A configless non-restorable runtime with no configured default stays disabled.
        let mut plain_task = bot_task.clone();
        plain_task.bot_id = None;
        let unsupported_chat = Chat {
            phase: Phase::Idle,
            restore: Some(acp::Restore::Unavailable),
            ..Chat::default()
        };
        assert!(
            fallback_model_config_for(
                &store.library,
                &settings::ChatDefaults::default(),
                &known_models,
                &provider_configs,
                &plain_task,
                &unsupported_chat,
            )
            .is_none()
        );
        assert!(step.selection(&unsupported_chat).is_none());
    }

    #[test]
    fn new_cli_job_keeps_defaults_for_categories_without_explicit_values() {
        use super::*;
        use yi_code::cli::ConfigPair;

        let mut defaults = settings::ChatDefaults {
            default_thought_level: settings::DefaultThoughtLevel::High,
            default_full_access: true,
            ..Default::default()
        };
        defaults.set_default_model(Agent::AntigravityChat, Some("deep".into()));
        let (reply, _result) = tokio::sync::oneshot::channel();
        let mut chat = Chat {
            phase: Phase::Idle,
            models: Some(Arc::new(SelectConfig {
                id: SessionConfigId::new("test-provider"),
                category: SessionConfigOptionCategory::Model,
                current: SessionConfigValueId::new("fast"),
                choices: vec![
                    SessionConfigSelectOption::new("fast", "快速"),
                    SessionConfigSelectOption::new("deep", "深度"),
                ],
            })),
            cli_job: Some(cli::CliConfigJob {
                creation: Some(serde_json::json!({"workspace_id":"workspace"})),
                sender: None,
                pending: VecDeque::from([ConfigPair {
                    key: "TEST-PROVIDER".into(),
                    value: "fast".into(),
                }]),
                reply,
                first_message_id: None,
            }),
            ..Chat::default()
        };
        chat.enqueue_defaults(Agent::AntigravityChat, &defaults, None, false);
        assert!(!chat.drive_defaults());
        assert!(matches!(
            chat.pending_defaults.make_contiguous(),
            [
                DefaultConfigStep::ThoughtLevel(settings::DefaultThoughtLevel::High),
                DefaultConfigStep::FullAccess
            ]
        ));
    }

    #[gpui::test]
    fn historical_regeneration_queues_images_in_a_fork_of_the_original_bot(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        let workspace_id = store.library.scratch_workspace().unwrap().id.clone();
        let bot_id = Uuid::new_v4();
        let agent = Agent::AntigravityChat;
        store
            .save_global_bot(crate::store::Bot {
                id: bot_id,
                name: "图片助手".into(),
                agent,
                prompt: "描述图片".into(),
                defaults: Default::default(),
            })
            .unwrap();
        let slug = "bot-origin";
        store
            .run_global_bot(&workspace_id, bot_id, slug.into(), SessionLaunch::Active)
            .unwrap();

        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.tx = Some(tx);
            workspace.view.library = store.library.clone();
            workspace.chats.queues = Ok(store.open_message_queues().unwrap());
            workspace
        });

        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                let mut png = std::io::Cursor::new(Vec::new());
                image::DynamicImage::new_rgb8(4, 3)
                    .write_to(&mut png, image::ImageFormat::Png)
                    .unwrap();
                let uploaded = ImageAttachment {
                    name: "shot.png".into(),
                    mime_type: "image/png".into(),
                    data: composer::encode_base64(&png.into_inner()),
                    width: 4,
                    height: 3,
                };
                let chat = ws.chats.tasks.entry(slug.into()).or_default();
                chat.phase = Phase::Idle;
                chat.message(RoleInChat::User, None, "之前的文字请求".into());
                chat.message(RoleInChat::Agent, None, "第一轮回复".into());
                chat.add_user_message(String::new(), Vec::new(), vec![uploaded.clone()], None);
                chat.message(RoleInChat::Agent, None, "第二轮回复".into());
                chat.add_user_message("最后的请求".into(), Vec::new(), Vec::new(), None);
                chat.message(RoleInChat::Agent, None, "第三轮回复".into());
                let generation = chat.generation;
                ws.regenerate_from_message(slug, generation, 3, cx);

                let Command::ForkSession(id, fork_slug, _, fork_agent, fork_bot) =
                    rx.try_recv().unwrap()
                else {
                    panic!("应发送分叉会话命令");
                };
                assert_eq!(id, workspace_id);
                assert_eq!(fork_agent, agent);
                assert_eq!(fork_bot, Some(bot_id));
                let queue = ws.chats.queues.as_ref().unwrap().get(&fork_slug).unwrap();
                assert_eq!(queue[0].attachments.images, [uploaded]);
                assert!(queue[0].text.contains("第一轮回复"));
                assert!(!queue[0].text.contains("第二轮回复"));

                ws.pending_command = None;
                ws.fork_from_message(slug, generation, 3, cx);
                assert!(matches!(
                    rx.try_recv().unwrap(),
                    Command::ForkSession(id, _, _, fork_agent, Some(fork_bot))
                        if id == workspace_id && fork_agent == agent && fork_bot == bot_id
                ));
            })
        });
    }

    #[gpui::test]
    fn failed_or_cancelled_turn_leaves_the_next_message_queued(cx: &mut gpui::TestAppContext) {
        use super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.view.library = store.library.clone();
            workspace.chats.queues = Ok(store.open_message_queues().unwrap());
            workspace
        });

        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                let message_id = ws
                    .chats
                    .queue_first_prompt_with_attachments(
                        &slug,
                        "第二条消息".into(),
                        Attachments::default(),
                    )
                    .unwrap();
                for (phase, event) in [
                    (Phase::Prompting, acp::Event::End(StopReason::MaxTokens)),
                    (
                        Phase::Prompting,
                        acp::Event::End(StopReason::MaxTurnRequests),
                    ),
                    (Phase::Prompting, acp::Event::End(StopReason::Refusal)),
                    (Phase::Cancelling, acp::Event::End(StopReason::Cancelled)),
                    (Phase::Cancelling, acp::Event::End(StopReason::EndTurn)),
                    (Phase::Prompting, acp::Event::PromptError("模拟错误".into())),
                ] {
                    let chat = ws.chats.tasks.entry(slug.clone()).or_default();
                    chat.entries = vec![Entry::Message(
                        RoleInChat::User,
                        None,
                        "第一条消息".into(),
                        None,
                    )];
                    chat.phase = phase;
                    chat.active_turn = Some(ActiveTurn {
                        first_entry: 1,
                        started_at: Instant::now(),
                        finished: None,
                        messages: Vec::new(),
                    });
                    chat.send_on_connect = true;
                    let generation = chat.generation;
                    ws.chat_event(&slug, generation, event, w, cx);

                    assert!(ws.chats.tasks[&slug].phase == Phase::Idle);
                    let queue = ws.chats.queues.as_ref().unwrap().get(&slug).unwrap();
                    assert_eq!(queue.len(), 1);
                    assert_eq!(queue[0].id, message_id);
                }
            });
        });
    }

    #[gpui::test]
    fn network_interrupted_end_turn_marks_failed_notifies_error_and_stops_tool_loading(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let first_slug = store.library.session().unwrap().slug.clone();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.view.library = store.library.clone();
            workspace.chats.queues = Ok(store.open_message_queues().unwrap());
            workspace
        });

        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                let queued_id = ws
                    .chats
                    .queue_first_prompt_with_attachments(
                        &first_slug,
                        "排队中的下一条".into(),
                        Attachments::default(),
                    )
                    .unwrap();
                let reply_id = Uuid::new_v4();
                let tool_id = ToolCallId::new("tool-1");
                let chat = ws.chats.tasks.entry(first_slug.clone()).or_default();
                chat.entries = vec![Entry::Message(
                    RoleInChat::User,
                    None,
                    "请排查样式问题".into(),
                    None,
                )];
                chat.phase = Phase::Prompting;
                chat.message_replies.start(reply_id, None);
                chat.active_turn = Some(ActiveTurn {
                    first_entry: 1,
                    started_at: Instant::now(),
                    finished: None,
                    messages: vec![reply_id],
                });
                chat.update(SessionUpdate::ToolCall(
                    agent_client_protocol::v1::schema::ToolCall::new(tool_id.clone(), "读取文件")
                        .status(ToolCallStatus::InProgress),
                ));
                chat.update(SessionUpdate::AgentMessageChunk(
                    agent_client_protocol::v1::schema::ContentChunk::new(
                        agent_client_protocol::v1::schema::ContentBlock::Text(
                            agent_client_protocol::v1::schema::TextContent::new(
                                "⚠ There was a network issue connecting to the server, please try again.",
                            ),
                        ),
                    ),
                ));
                let generation = chat.generation;
                ws.chat_event(
                    &first_slug,
                    generation,
                    acp::Event::End(StopReason::EndTurn),
                    w,
                    cx,
                );

                let task = ws
                    .view
                    .library
                    .sessions()
                    .find(|s| s.slug == first_slug)
                    .unwrap();
                assert!(ws.chats.session_status(task) == SessionStatus::Failed);

                let chat = &ws.chats.tasks[&first_slug];
                assert!(chat.active_turn.is_none());
                assert!(chat.unread_completed_at.is_none());
                assert_eq!(
                    chat.error.as_deref(),
                    Some("There was a network issue connecting to the server, please try again.")
                );
                assert_eq!(
                    chat.tools[&tool_id].interrupted,
                    Some("网络中断，结果待核对")
                );
                let completion = chat.message_replies.completion(reply_id, None).unwrap();
                assert_eq!(completion.state, crate::store::TaskState::Failed);

                let queue = ws.chats.queues.as_ref().unwrap().get(&first_slug).unwrap();
                assert_eq!(queue.len(), 1);
                assert_eq!(queue[0].id, queued_id);

                let latest = ws.notices.active_toast().expect("failure notice");
                assert_eq!(latest.level, notices::NoticeLevel::Error);
                assert_eq!(latest.title.as_deref(), Some("回复中断"));
                assert!(ws.notices.has_unread_error());
            });
        });
    }

    #[gpui::test]
    fn chat_search_jumps_into_a_long_reply_and_wraps_between_rows(cx: &mut gpui::TestAppContext) {
        use super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(std::path::Path::to_path_buf);
            let chat = workspace.chats.tasks.entry(slug.clone()).or_default();
            chat.phase = Phase::Idle;
            chat.message(RoleInChat::User, None, "查找测试".into());
            chat.message(
                RoleInChat::Agent,
                None,
                format!("{}\n\n**查找测试**", "这是一段填充内容。\n\n".repeat(350)),
            );
            chat.transcript.sync(&chat.entries, false);
            workspace
        });
        cx.update(|w, cx| {
            workspace.read(cx).chats.input.focus_handle(cx).focus(w, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("查找测试");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.chats.search_matches, [0, 1]);
            assert_eq!(ws.chats.search_match_state(0), Some(true));
            assert_eq!(ws.chats.search_match_state(1), Some(false));
        });

        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.click(Click::Chat(ChatAction::SearchStep(1)), w, cx);
            });
        });
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.chats.search_match_state(1), Some(true));
            let top = ws.chats.tasks[&slug].transcript.list.logical_scroll_top();
            assert_eq!(top.item_ix, 1);
            assert!(top.offset_in_item > px(1000.), "匹配文字应滚入视口");
        });
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.click(Click::Chat(ChatAction::SearchStep(1)), w, cx);
                assert_eq!(ws.chats.search_match_state(0), Some(true));
                ws.click(Click::Chat(ChatAction::SearchStep(-1)), w, cx);
                assert_eq!(ws.chats.search_match_state(1), Some(true));
            });
        });
    }

    #[gpui::test]
    fn composer_popup_and_global_shortcuts_work_end_to_end(cx: &mut gpui::TestAppContext) {
        use super::{Phase, SideTab, Workspace};
        use crate::ui::settings::SendKey;
        use gpui::Focusable;
        use std::path::Path;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(Path::to_path_buf);
            workspace.chats.tasks.entry(slug.clone()).or_default().phase = Phase::Idle;
            workspace
        });

        // 1. Focus composer, trigger `/`, test down/up/escape.
        cx.update(|w, cx| {
            let input = workspace.read(cx).chats.input.clone();
            input.focus_handle(cx).focus(w, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("/");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.popup.is_open(), "popup should open on `/`");
            assert_eq!(ws.chats.popup.selected, 0);
        });

        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.chats.popup.selected, 1, "`down` should select item 1");
        });

        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.chats.popup.selected, 0, "`up` should wrap back to 0");
        });

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(!ws.chats.popup.is_open(), "`escape` should dismiss popup");
        });

        // 2. Re-open `/p`, confirm via `tab`.
        cx.simulate_input("p");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.popup.is_open());
        });
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert!(
                !ws.chats.popup.is_open(),
                "`tab` should apply and close popup"
            );
            let val = ws.chats.input.read(cx).value().to_string();
            assert!(
                !val.is_empty() && val != "/p",
                "`tab` should replace `/p` with selected command template, got: {val:?}"
            );
        });

        // 3. Confirm via `enter` in ControlEnter send mode without inserting newline.
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.settings.general.send_key = SendKey::ControlEnter;
                ws.chats.set_send_key(SendKey::ControlEnter, w, cx);
            });
            let input = workspace.read(cx).chats.input.clone();
            input.update(cx, |s, cx| s.set_value("", w, cx));
        });
        cx.run_until_parked();
        cx.simulate_input("/r");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert!(!ws.chats.popup.is_open(), "`enter` should apply popup item");
            let val = ws.chats.input.read(cx).value().to_string();
            assert!(
                !val.starts_with("/r\n") && val != "/r",
                "`enter` should apply popup item without inserting newline, got: {val:?}"
            );
        });

        // 4. Global shortcuts from inside Input: Ctrl+F -> Esc, Ctrl+B, Ctrl+K -> Ctrl+L, Ctrl+1 -> Ctrl+1.
        cx.simulate_keystrokes("ctrl-f");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(
                ws.chats.search_open,
                "`ctrl-f` should open chat search from Input"
            );
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(!ws.chats.search_open, "`escape` should close chat search");
        });

        let sidebar_before = workspace.read_with(cx, |ws, _| ws.left_sidebar_open);
        cx.simulate_keystrokes("ctrl-b");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert_eq!(
                ws.left_sidebar_open, !sidebar_before,
                "`ctrl-b` should toggle sidebar"
            );
        });

        cx.simulate_keystrokes("ctrl-k");
        cx.run_until_parked();
        cx.update(|w, cx| {
            let search_focus = workspace.read(cx).sidebar_search.focus_handle(cx);
            assert!(
                search_focus.is_focused(w),
                "`ctrl-k` should focus sidebar search"
            );
        });

        cx.simulate_keystrokes("ctrl-l");
        cx.run_until_parked();
        cx.update(|w, cx| {
            let input_focus = workspace.read(cx).chats.input.focus_handle(cx);
            assert!(
                input_focus.is_focused(w),
                "`ctrl-l` should jump back to chat input from sidebar"
            );
        });

        cx.simulate_keystrokes("ctrl-1");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(
                ws.panels.open && ws.active_side_tab() == Some(SideTab::Files),
                "`ctrl-1` should open Files panel"
            );
        });
        cx.simulate_keystrokes("ctrl-1");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(
                !ws.panels.open,
                "second `ctrl-1` should collapse Files panel"
            );
        });
    }

    #[gpui::test]
    fn upward_scroll_across_long_markdown_replies_does_not_skip_middle_content(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let long_reply_1 = format!(
            "{}\n\n```text\nsync_frame_head: offset=0\n```\n\n{}\n\n```text\nsync_frame_tail: offset=1024\n```",
            (0..28)
                .map(|i| format!(
                    "### 第一轮要点 {i}\n\n这是一段用于验证超长 Markdown 回复异步解析与向上滚动连续性的技术说明段落，包含足够长的中文字符以确保总字节数超过 8KB 阈值，从而准确复现长会话从底部向上滚动时跳过中间内容的现象。"
                ))
                .collect::<Vec<_>>()
                .join("\n\n"),
            (28..52)
                .map(|i| format!(
                    "- 同步步骤 {i}：基于多回显流的参考帧锚点对齐时序，并在接收端完成亚帧级漂移补偿与校验输出。"
                ))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let long_reply_2 = format!(
            "{}\n\n| 维度 | 说明 |\n|---|---|\n| 网格 | $32\\times 18$ 宏块 |\n| 扰动 | $\\pm 1\\sim 2$ 像素 |",
            (0..42)
                .map(|i| format!(
                    "### 第二轮方案 {i}\n\n将不可感知水印嵌入到宏块微扰动 $+\\Delta$ 与 $-\\Delta$ 的统计分布中，保证观众肉眼无法感知且多回显流在跨网络抖动场景下依然保持稳定帧同步。"
                ))
                .collect::<Vec<_>>()
                .join("\n\n")
        );
        assert!(long_reply_1.len() > 8 * 1024);
        assert!(long_reply_2.len() > 8 * 1024);

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(std::path::Path::to_path_buf);
            let chat = workspace.chats.tasks.entry(slug.clone()).or_default();
            chat.phase = Phase::Idle;
            chat.message(
                RoleInChat::User,
                None,
                "构思一下第五篇专利，主题是关于多回显流的帧同步".into(),
            );
            chat.message(RoleInChat::Agent, None, long_reply_1);
            chat.message(
                RoleInChat::User,
                None,
                "有没有一种观众无法感知到的水印方法？".into(),
            );
            chat.message(RoleInChat::Agent, None, long_reply_2);
            chat.transcript.sync(&chat.entries, false);
            workspace
        });

        // Initial frames settle at the bottom (FollowMode::Tail) and background parses complete.
        for _ in 0..8 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let viewport = workspace.read_with(cx, |ws, _| {
            ws.chats.tasks[&slug].transcript.list.viewport_bounds()
        });
        let scroll_pos = viewport.center();

        let mut row1_offsets: Vec<f32> = Vec::new();
        let mut saw_row0 = false;
        let mut prev_top = workspace.read_with(cx, |ws, _| {
            ws.chats.tasks[&slug].transcript.list.logical_scroll_top()
        });
        assert_eq!(
            prev_top.item_ix, 3,
            "should start pinned inside the last reply"
        );

        for _ in 0..400 {
            cx.simulate_event(gpui::ScrollEvent {
                position: scroll_pos,
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(80.))),
                touch_phase: gpui::TouchPhase::Moved,
                ..Default::default()
            });
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));

            let top = workspace.read_with(cx, |ws, _| {
                ws.chats.tasks[&slug].transcript.list.logical_scroll_top()
            });
            if top.item_ix == 1 {
                row1_offsets.push(f32::from(top.offset_in_item));
            }
            if top.item_ix == 0 {
                saw_row0 = true;
                if top.offset_in_item <= px(0.) {
                    break;
                }
            }
            prev_top = top;
        }
        let _ = prev_top;

        assert!(
            saw_row0,
            "should reach row 0 when scrolling upward to the top"
        );
        assert!(
            !row1_offsets.is_empty(),
            "scrolling upward skipped row 1 completely!"
        );
        let first_row1 = row1_offsets[0];
        let last_row1 = *row1_offsets.last().unwrap();
        assert!(
            first_row1 > 1000.0,
            "entering row 1 from below jumped straight to near its top (first_offset={first_row1:.1}, offsets={row1_offsets:?})"
        );
        assert!(
            last_row1 < 120.0,
            "scrolling upward through row 1 did not reach its top (last_offset={last_row1:.1})"
        );
        for pair in row1_offsets.windows(2) {
            let step = pair[0] - pair[1];
            assert!(
                (0.0..=160.0).contains(&step),
                "non-monotonic or skipped step inside row 1: {:.1} -> {:.1} (step={step:.1})",
                pair[0],
                pair[1]
            );
        }
    }

    #[gpui::test]
    fn dragging_chat_scrollbar_to_bottom_reveals_entire_last_row(cx: &mut gpui::TestAppContext) {
        use super::{ActiveTurn, Phase, RoleInChat, Workspace};
        use gpui::px;
        use std::{path::Path, time::Instant};

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        store.commit_draft(&slug, None).unwrap();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(Path::to_path_buf);
            let chat = workspace.chats.tasks.entry(slug.clone()).or_default();
            chat.phase = Phase::Prompting;
            for i in 0..8 {
                chat.message(RoleInChat::User, None, format!("第 {i} 轮提问内容"));
                chat.message(
                    RoleInChat::Agent,
                    None,
                    format!(
                        "第 {i} 轮回复：工作站当前等到每个节拍才开始解码和绘制，\
                         两个从控进程收到授权后各自换帧。接下来会持续重复跑几轮对照。\n\n\
                         补充说明第 {i} 段，用于撑开聊天列表高度，确保出现明显的纵向滚动条。"
                    ),
                );
            }
            chat.message(RoleInChat::User, None, "继续观察最新一轮状态".into());
            chat.active_turn = Some(ActiveTurn {
                first_entry: chat.entries.len(),
                started_at: Instant::now(),
                finished: None,
                messages: Vec::new(),
            });
            chat.transcript.sync(&chat.entries, true);
            workspace
        });

        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        // Scroll upward so the chat leaves tail-follow mode and the trailing thinking row scrolls off.
        let viewport = workspace.read_with(cx, |ws, _| {
            ws.chats.tasks[&slug].transcript.list.viewport_bounds()
        });
        for _ in 0..6 {
            cx.simulate_event(gpui::ScrollEvent {
                position: viewport.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(120.))),
                touch_phase: gpui::TouchPhase::Moved,
                ..Default::default()
            });
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let (following_after_up, max_offset, last_ix) = workspace.read_with(cx, |ws, _| {
            let list = &ws.chats.tasks[&slug].transcript.list;
            (
                list.is_following_tail(),
                list.max_offset_for_scrollbar(),
                list.item_count() - 1,
            )
        });
        assert!(!following_after_up, "scrolling up should detach from tail");
        assert!(
            max_offset.y > px(50.),
            "transcript should be tall enough to scroll (max_y={:?})",
            max_offset.y
        );

        // Drag the scrollbar thumb all the way to the bottom, exactly as Scrollbar does.
        workspace.update(cx, |ws, cx| {
            let list = &ws.chats.tasks[&slug].transcript.list;
            list.scrollbar_drag_started();
            list.set_offset_from_scrollbar(gpui::point(px(0.), -list.max_offset_for_scrollbar().y));
            list.scrollbar_drag_ended();
            cx.notify();
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let (following_at_bottom, viewport_after, last_bounds) = workspace.read_with(cx, |ws, _| {
            let list = &ws.chats.tasks[&slug].transcript.list;
            (
                list.is_following_tail(),
                list.viewport_bounds(),
                list.bounds_for_item(last_ix),
            )
        });
        assert!(
            following_at_bottom,
            "dragging scrollbar to max_offset should re-engage tail following"
        );
        let last_bounds = last_bounds.expect("trailing thinking row should be painted in viewport");
        assert!(
            last_bounds.bottom() <= viewport_after.bottom() + px(0.5),
            "last row should be fully visible without needing wheel scroll (last_bottom={:?}, viewport_bottom={:?})",
            last_bounds.bottom(),
            viewport_after.bottom()
        );
    }

    #[gpui::test]
    fn ctrl_enter_steers_from_input_and_queue(cx: &mut gpui::TestAppContext) {
        use super::{ActiveTurn, Entry, Phase, RoleInChat, SteerStatus, Workspace};
        use crate::{acp, ui::settings::SendKey};
        use gpui::Focusable;
        use std::{path::Path, time::Instant};

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        store.commit_draft(&slug, None).unwrap();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (client, inbox) = acp::worker::Client::test_client();
        let queues = store.open_message_queues().unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(Path::to_path_buf);
            workspace.chats.queues = Ok(queues);
            let chat = workspace.chats.tasks.entry(slug.clone()).or_default();
            chat.phase = Phase::Prompting;
            chat.connection = Some(client);
            chat.entries.push(Entry::Message(
                RoleInChat::User,
                None,
                "初始提问".into(),
                None,
            ));
            chat.active_turn = Some(ActiveTurn {
                first_entry: 1,
                started_at: Instant::now(),
                finished: None,
                messages: Vec::new(),
            });
            workspace
        });

        // Focus chat input.
        cx.update(|w, cx| {
            let input = workspace.read(cx).chats.input.clone();
            input.focus_handle(cx).focus(w, cx);
        });
        cx.run_until_parked();

        // 1. SendKey::Enter + non-empty input + Ctrl+Enter -> steer directly.
        cx.simulate_input("直接插话");
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-enter");
        cx.run_until_parked();
        assert!(matches!(
            inbox.try_recv_input(),
            Some(acp::Input::Steer { text, .. }) if text == "直接插话"
        ));
        workspace.read_with(cx, |ws, cx| {
            assert!(ws.chats.input.read(cx).value().is_empty());
            assert!(ws.chats.queues.as_ref().unwrap().get(&slug).is_none());
            assert!(matches!(
                ws.chats.tasks[&slug].entries.last(),
                Some(Entry::Message(RoleInChat::User, _, text, Some(d)))
                    if text == "直接插话" && d.steer == Some(SteerStatus::Pending)
            ));
        });

        // 2. SendKey::Enter + non-empty input + Enter -> enqueue; then Ctrl+Enter on empty input -> steer queued.
        cx.simulate_input("先排队再插话");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(inbox.try_recv_input().is_none());
        workspace.read_with(cx, |ws, cx| {
            assert!(ws.chats.input.read(cx).value().is_empty());
            let q = ws.chats.queues.as_ref().unwrap().get(&slug).unwrap();
            assert_eq!(q.len(), 1);
            assert_eq!(q[0].text.trim(), "先排队再插话");
        });
        cx.simulate_keystrokes("ctrl-enter");
        cx.run_until_parked();
        assert!(matches!(
            inbox.try_recv_input(),
            Some(acp::Input::Steer { text, .. }) if text.trim() == "先排队再插话"
        ));
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.queues.as_ref().unwrap().get(&slug).is_none());
        });

        // 3. SendKey::ControlEnter + non-empty input + Ctrl+Enter -> enqueue (does not steer);
        //    then Ctrl+Enter on empty input -> steer queued.
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.settings.general.send_key = SendKey::ControlEnter;
                ws.chats.set_send_key(SendKey::ControlEnter, w, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_input("控制键模式先排队");
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-enter");
        cx.run_until_parked();
        assert!(inbox.try_recv_input().is_none());
        workspace.read_with(cx, |ws, _| {
            let q = ws.chats.queues.as_ref().unwrap().get(&slug).unwrap();
            assert_eq!(q.len(), 1);
            assert_eq!(q[0].text.trim(), "控制键模式先排队");
        });
        cx.simulate_keystrokes("ctrl-enter");
        cx.run_until_parked();
        assert!(matches!(
            inbox.try_recv_input(),
            Some(acp::Input::Steer { text, .. }) if text.trim() == "控制键模式先排队"
        ));

        // 4. Focus outside input (workspace) + queued message + Ctrl+Enter -> steer queued.
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.settings.general.send_key = SendKey::Enter;
                ws.chats.set_send_key(SendKey::Enter, w, cx);
                ws.chats.input.focus_handle(cx).focus(w, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_input("失焦后插话");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|w, cx| {
            let focus = workspace.read(cx).focus.clone();
            focus.focus(w, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-enter");
        cx.run_until_parked();
        assert!(matches!(
            inbox.try_recv_input(),
            Some(acp::Input::Steer { text, .. }) if text.trim() == "失焦后插话"
        ));
    }

    #[::core::prelude::v1::test]
    fn scheduled_reused_session_config_syncs_changed_model_thought_speed_and_permission() {
        use super::*;
        let mut chat = Chat {
            phase: Phase::Idle,
            models: Some(Arc::new(SelectConfig {
                id: SessionConfigId::new("model"),
                category: SessionConfigOptionCategory::Model,
                current: SessionConfigValueId::new("old-model"),
                choices: vec![
                    SessionConfigSelectOption::new("old-model", "Old Model"),
                    SessionConfigSelectOption::new("new-model", "New Model"),
                ],
            })),
            thoughts: Some(Arc::new(SelectConfig {
                id: SessionConfigId::new("thought"),
                category: SessionConfigOptionCategory::ThoughtLevel,
                current: SessionConfigValueId::new("low"),
                choices: vec![
                    SessionConfigSelectOption::new("low", "Low"),
                    SessionConfigSelectOption::new("high", "High"),
                ],
            })),
            speeds: Some(Arc::new(SelectConfig {
                id: SessionConfigId::new("speed"),
                category: SessionConfigOptionCategory::Speed,
                current: SessionConfigValueId::new("normal"),
                choices: vec![
                    SessionConfigSelectOption::new("normal", "Normal"),
                    SessionConfigSelectOption::new("fast", "Fast"),
                ],
            })),
            modes: Some(Arc::new(SelectConfig {
                id: SessionConfigId::new("mode"),
                category: SessionConfigOptionCategory::Mode,
                current: SessionConfigValueId::new("ask"),
                choices: vec![
                    SessionConfigSelectOption::new("ask", "Ask"),
                    SessionConfigSelectOption::new("full_access", "Full Access"),
                ],
            })),
            ..Chat::default()
        };

        let known = BTreeMap::new();
        chat.enqueue_scheduled_config(
            Agent::CodexChat,
            ScheduledSessionConfig {
                model: Some("new-model".into()),
                effort: settings::DefaultThoughtLevel::High,
                fast: Some(true),
                full_access: true,
            },
            &known,
        );
        assert!(chat.defaults_enqueued);
        assert!(matches!(
            chat.pending_defaults.make_contiguous(),
            [
                DefaultConfigStep::Model(m),
                DefaultConfigStep::ThoughtLevel(settings::DefaultThoughtLevel::High),
                DefaultConfigStep::Fast(true),
                DefaultConfigStep::FullAccess,
            ] if m == "new-model"
        ));

        // When session already matches full access, FullAccess is not needlessly re-enqueued
        chat.modes = Some(Arc::new(SelectConfig {
            id: SessionConfigId::new("mode"),
            category: SessionConfigOptionCategory::Mode,
            current: SessionConfigValueId::new("full_access"),
            choices: vec![
                SessionConfigSelectOption::new("ask", "Ask"),
                SessionConfigSelectOption::new("full_access", "Full Access"),
            ],
        }));
        chat.enqueue_scheduled_config(
            Agent::CodexChat,
            ScheduledSessionConfig {
                model: Some("old-model".into()),
                effort: settings::DefaultThoughtLevel::Low,
                fast: Some(false),
                full_access: true,
            },
            &known,
        );
        assert!(
            !chat
                .pending_defaults
                .iter()
                .any(|s| matches!(s, DefaultConfigStep::FullAccess))
        );
        // All remaining steps match current values -> drive_defaults is a clean no-op
        assert!(!chat.drive_defaults());
        assert!(chat.pending_defaults.is_empty());
        assert_eq!(chat.phase, Phase::Idle);
    }

    #[test]
    fn model_selector_trigger_stays_openable_and_shows_loading_during_provider_switch() {
        let switching = super::model_selector_trigger_state(
            Agent::CodexChat,
            &super::Phase::Idle,
            false,
            true,
            false,
            Some("DeepSeek V4.1 Flash"),
            true,
            false,
        );
        assert!(switching.loading);
        assert!(switching.can_open);
        assert_eq!(switching.label, "切换至 Codex…");

        let connecting = super::model_selector_trigger_state(
            Agent::CodexChat,
            &super::Phase::Connecting,
            false,
            false,
            false,
            None,
            true,
            false,
        );
        assert!(connecting.loading);
        assert!(connecting.can_open);
        assert_eq!(connecting.label, "连接 Codex…");

        let loading_cfg = super::model_selector_trigger_state(
            Agent::PiChat,
            &super::Phase::LoadingConfig,
            false,
            false,
            false,
            None,
            true,
            false,
        );
        assert!(loading_cfg.loading);
        assert!(loading_cfg.can_open);
        assert_eq!(loading_cfg.label, "加载 Pi 模型…");

        let switching_model = super::model_selector_trigger_state(
            Agent::PiChat,
            &super::Phase::SwitchingModel,
            false,
            false,
            true,
            Some("DeepSeek V4.1 Flash"),
            true,
            false,
        );
        assert!(switching_model.loading);
        assert!(switching_model.can_open);
        assert_eq!(switching_model.label, "DeepSeek V4.1 Flash");

        // Active non-draft session without selectable models cannot open
        let locked_offline = super::model_selector_trigger_state(
            Agent::CodexChat,
            &super::Phase::Offline,
            false,
            false,
            false,
            None,
            false,
            false,
        );
        assert!(!locked_offline.loading);
        assert!(!locked_offline.can_open);
        assert_eq!(locked_offline.label, "连接后选择模型");

        // Active non-draft session with ready models can open without loading indicator
        let ready = super::model_selector_trigger_state(
            Agent::AntigravityChat,
            &super::Phase::Idle,
            false,
            false,
            false,
            Some("Gemini 4 Neon"),
            false,
            true,
        );
        assert!(!ready.loading);
        assert!(ready.can_open);
        assert_eq!(ready.label, "Gemini 4 Neon");
    }

    #[gpui::test]
    fn switching_provider_in_model_popover_keeps_popover_open(cx: &mut gpui::TestAppContext) {
        use super::{PendingCommand, Phase, Workspace};
        use crate::workspace::Command;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Command>();

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.tx = Some(cmd_tx);
            ws.view.library = store.library.clone();
            ws.view.work_dir = store.library.directory().map(std::path::Path::to_path_buf);
            ws.chats.tasks.entry(slug.clone()).or_default().phase = Phase::Idle;
            ws
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let trigger_bounds = cx
            .debug_bounds("chat-model-trigger")
            .expect("model selector trigger should be painted");
        cx.simulate_click(trigger_bounds.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("model-popover-content").is_some(),
            "model popover should open after clicking trigger"
        );
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.chats.model_popover_open.as_deref(), Some(slug.as_str()));
        });

        // Clicking Codex pill inside the popover dispatches ConfigureSession without closing popover.
        let codex_pill = cx
            .debug_bounds("model-popover-provider-1")
            .expect("Codex provider pill should be visible inside popover");
        cx.simulate_mouse_move(codex_pill.center(), None, Default::default());
        cx.simulate_click(codex_pill.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Ok(Command::ConfigureSession(ref s, Agent::CodexChat)) if s == &slug
            ),
            "clicking Codex pill should dispatch Command::ConfigureSession"
        );
        workspace.read_with(cx, |ws, _| {
            assert!(matches!(
                ws.pending_command,
                Some(PendingCommand::ConfigureSession(ref s, Agent::CodexChat)) if s == &slug
            ));
            assert_eq!(
                ws.chats.model_popover_open.as_deref(),
                Some(slug.as_str()),
                "clicking provider pill must NOT close the model popover"
            );
        });
        assert!(
            cx.debug_bounds("model-popover-content").is_some(),
            "model popover must remain visible while ConfigureSession is in flight"
        );

        // Simulate backend finishing ConfigureSession -> reset_preserving_drafts -> Connecting -> Idle.
        store.configure_session(&slug, Agent::CodexChat).unwrap();
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.pending_command = None;
                ws.view.library = store.library.clone();
                ws.chats.reset_preserving_drafts(&slug);
                ws.chats.tasks.entry(slug.clone()).or_default().phase = Phase::Connecting;
                cx.notify();
            });
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("model-popover-content").is_some(),
            "model popover must stay open while new provider is connecting"
        );

        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.chats.tasks.entry(slug.clone()).or_default().phase = Phase::Idle;
                cx.notify();
            });
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("model-popover-content").is_some(),
            "model popover must stay open once new provider finishes connecting"
        );

        cx.simulate_keystrokes("escape");
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("model-popover-content").is_none(),
            "Escape should still dismiss the popover"
        );
    }

    #[gpui::test]
    fn side_chat_composer_matches_main_and_empty_state_is_centered(cx: &mut gpui::TestAppContext) {
        use super::{Chat, Phase, RoleInChat, Workspace};
        use crate::ui::side_panels::SideTab;

        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let mut store = Store::open(data).unwrap();
        store
            .create_session(
                "scratch",
                "main-chat".into(),
                "主对话".into(),
                Agent::CodexChat,
                SessionLaunch::Active,
            )
            .unwrap();
        store
            .create_session(
                "scratch",
                "collab-a".into(),
                "协作 A".into(),
                Agent::CodexChat,
                SessionLaunch::Helper {
                    parent: "main-chat".into(),
                    allow_delegation: false,
                    side_chat: true,
                },
            )
            .unwrap();
        let library = store.library.clone();
        let work_dir = library.directory().map(std::path::Path::to_path_buf);
        let unavailable_dir = temp.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.view.library = library;
            ws.view.work_dir = work_dir;

            let mut main_chat = Chat::default();
            main_chat.phase = Phase::Idle;
            main_chat.message(RoleInChat::User, None, "你好".into());
            main_chat.transcript.sync(&main_chat.entries, false);
            ws.chats.tasks.insert("main-chat".into(), main_chat);

            let mut side_chat = Chat::default();
            side_chat.phase = Phase::Idle;
            side_chat.transcript.sync(&side_chat.entries, false);
            ws.chats.tasks.insert("collab-a".into(), side_chat);

            ws.panels.select(SideTab::SideChat);
            ws.set_right_open(true, w, cx);
            ws.open_side_chat_session("collab-a", false, w, cx);
            ws
        });
        let _ = &workspace;

        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let main_composer = cx
            .debug_bounds("chat-composer")
            .expect("main composer bounds");
        let side_composer = cx
            .debug_bounds("chat-composer-side")
            .expect("side composer bounds");
        let empty_state = cx
            .debug_bounds("side-chat-empty-state")
            .expect("side chat empty state bounds");

        assert!(
            (f32::from(main_composer.size.height) - f32::from(side_composer.size.height)).abs()
                <= 1.0,
            "main and side composer heights should match: main={:?}, side={:?}",
            main_composer,
            side_composer
        );
        assert!(
            (f32::from(main_composer.bottom()) - f32::from(side_composer.bottom())).abs() <= 1.0,
            "main and side composers should align at the bottom: main={:?}, side={:?}",
            main_composer,
            side_composer
        );
        let gap_above_composer = f32::from(side_composer.top()) - f32::from(empty_state.bottom());
        assert!(
            gap_above_composer >= 80.0,
            "side chat empty-state hint should be centered well above composer, got gap={gap_above_composer:.1}px (empty={empty_state:?}, composer={side_composer:?})"
        );
    }
}
